//! Remote: the client side of a daemon. It sends one command to the daemon of the client's
//! build, follows its job and says how the command ended there, or why it must run one-shot
//! instead (a [`Miss`], recorded in `<name>.misses`).
//!
//! - Connect over the carriers in order (`AF_UNIX`, then loopback TCP). When none connects and
//!   the client may start a daemon ([`Settings::origin`]), start one ([`launcher::start`]) and
//!   wait for it up to `ACE_DAEMON_START_WAIT_MS` (500 ms); a start in its back-off costs
//!   nothing. Then send `run` with the
//!   client's argument vector, working directory and the environment variables a command reads
//!   ([`request_vars`]); the daemon reads none of its own.
//! - Every frame must come within the silence limit (`ACE_DAEMON_SILENCE_MS`, 5 s). `accepted`
//!   is confirmed with `ok`; `stderr` frames reach the caller's sink as they arrive; `outcome`,
//!   `cancelled` and `failed` end the request.
//! - A lookup that meets silence, a broken connection or a `failed` frame is a miss: the caller
//!   runs it one-shot (stderr lines already shown may appear again; stdout never does, since it
//!   comes only at the end). A long command (`embed`, `reindex`) whose daemon went silent or
//!   away after accepting it connects once more and sends it again, which joins the job if the
//!   daemon still runs it; it is a miss only when that fails too.
//! - An interrupt ([`Interrupts::interrupt`], Ctrl-C) ends a lookup's connection at once (the
//!   daemon cancels the job), and sends `cancel` for a long command, which the daemon honours
//!   when this client is the job's only one. The client then waits for the job's end at most the
//!   silence limit.
//!
//! Nothing is printed here but the `[ace] blocked:` lines of a carrier the system refused while a
//! daemon is there, and of daemons that keep dying soon after they start.

use crate::endpoint::{self, Carriers, ConnectFailed, Connection, Location, Misses};
use crate::jobs::JobId;
use crate::launcher::{self, Launch, Origin, Start};
use crate::protocol::{ClientFrame, ClientRequest, DaemonFrame, Opening, Reason, RunRequest};
use crate::transport::{CONNECT_LIMIT, Carrier, ReceiveError, SILENCE, Stream};
use ace_engine::commands::EnvVars;
use ace_engine::discovery::GLOBAL_IGNORE_VARS;
use ace_engine::location::GIT_DISCOVERY_VARS;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Whether commands use the daemon when no switch says so. Off until stage 2 has been verified
/// on all three systems (plan step 2.8).
pub const ON_BY_DEFAULT: bool = false;

/// Whether the daemon is on for one command; the first that applies wins: `--no-daemon`;
/// `ACE_NO_DAEMON=1`; `ACE_DAEMON=0` or `1`; `"daemon": false` or `true` in `<root>/.ace.json`;
/// [`ON_BY_DEFAULT`].
pub fn switched_on(no_daemon_flag: bool, vars: &EnvVars, root: Option<&Path>) -> bool {
    if no_daemon_flag || vars.get("ACE_NO_DAEMON").is_some_and(|value| value == "1") {
        return false;
    }
    match vars.get("ACE_DAEMON").map(String::as_str) {
        Some("0") => return false,
        Some("1") => return true,
        _ => {}
    }
    root.and_then(configured_switch).unwrap_or(ON_BY_DEFAULT)
}

/// `"daemon": true | false` in `<root>/.ace.json`.
fn configured_switch(root: &Path) -> Option<bool> {
    let text = std::fs::read(root.join(".ace.json")).ok()?;
    let config: serde_json::Value = serde_json::from_slice(&text).ok()?;
    config.get("daemon")?.as_bool()
}

/// Names of variables, besides every `ACE_*` one, that a request carries: what the engine reads
/// (home, cache and git config directories, the discovery variables, the proxies) and `PATH`.
const CARRIED: [&str; 4] = ["HOME", "USERPROFILE", "XDG_CACHE_HOME", "PATH"];
const PROXIES: [&str; 8] = [
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// The client's variables that go with a request: every `ACE_*` one, `HOME`, `USERPROFILE`,
/// `XDG_CACHE_HOME`, `PATH`, the Git discovery variables and the proxy variables.
pub fn request_vars(vars: &EnvVars) -> EnvVars {
    vars.iter()
        .filter(|(name, _)| {
            name.starts_with("ACE_")
                || CARRIED
                    .iter()
                    .any(|carried| name.eq_ignore_ascii_case(carried))
                || GIT_DISCOVERY_VARS.contains(&name.as_str())
                || GLOBAL_IGNORE_VARS.contains(&name.as_str())
                || PROXIES.contains(&name.as_str())
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// How the client waits, and whether it may start a daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The longest gap between frames.
    pub silence: Duration,
    pub connect: Duration,
    pub carriers: Carriers,
    /// How long to wait for a daemon this client (or another) just started.
    pub start_wait: Duration,
    /// Where a daemon this client starts comes from; `None`: it starts none.
    pub origin: Option<Origin>,
}

impl Settings {
    /// From the client's variables: `ACE_DAEMON_SILENCE_MS` (whole milliseconds, at least 1),
    /// `ACE_DAEMON_START_WAIT_MS` (whole milliseconds), `ACE_DAEMON_CARRIER`. It starts no
    /// daemon until given an origin.
    pub fn from_vars(vars: &EnvVars) -> Settings {
        let millis = |name: &str| {
            vars.get(name)
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        Settings {
            silence: millis("ACE_DAEMON_SILENCE_MS")
                .filter(|millis| *millis > 0)
                .map_or(SILENCE, Duration::from_millis),
            connect: CONNECT_LIMIT,
            carriers: Carriers::from_vars(vars),
            start_wait: millis("ACE_DAEMON_START_WAIT_MS")
                .map_or(launcher::START_WAIT, Duration::from_millis),
            origin: None,
        }
    }
}

/// One command for the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub argv: Vec<String>,
    /// The client's working directory.
    pub cwd: PathBuf,
    /// What [`request_vars`] keeps of the client's variables.
    pub env: EnvVars,
    /// `embed` or `reindex`: it blocks until its job has ended, and rejoins the job once when
    /// its daemon goes silent or away.
    pub long: bool,
    /// `--quiet`: the latest line replayed to a client that joins a job is not shown.
    pub quiet: bool,
    /// The sink also gets every line the command does not print (a wait line under `--quiet`,
    /// the latest line replayed on joining), as a core's stderr listener does: `ace mcp` turns
    /// each into a progress notification.
    pub announced: bool,
}

/// Why a command did not get its answer from the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Miss {
    /// The daemon is off for the command, or no daemon directory can be used. Not recorded.
    Disabled,
    /// No carrier connected, or the request could not be sent.
    Unreachable { detail: String },
    /// No frame within the silence limit.
    TimedOut { detail: String },
    /// The daemon answered `failed`, or broke the protocol (`internal`): an unexpected or
    /// malformed frame, or the connection ended before the final frame.
    Failed { reason: Reason, detail: String },
}

impl Miss {
    /// The key it is counted under in `<name>.misses`.
    pub fn kind(&self) -> String {
        match self {
            Miss::Disabled => "disabled".to_string(),
            Miss::Unreachable { .. } => "unreachable".to_string(),
            Miss::TimedOut { .. } => "timed-out".to_string(),
            Miss::Failed { reason, .. } => format!("failed({})", reason.as_str()),
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Miss::Disabled => "",
            Miss::Unreachable { detail }
            | Miss::TimedOut { detail }
            | Miss::Failed { detail, .. } => detail,
        }
    }

    fn internal(detail: impl Into<String>) -> Miss {
        Miss::Failed {
            reason: Reason::Internal,
            detail: detail.into(),
        }
    }
}

/// How a command sent to the daemon ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The daemon ran it (`job`: none for a long command refused because another runs;
    /// `hybrid`: see [`DaemonFrame::Outcome`]).
    Outcome {
        stdout: String,
        code: i32,
        job: Option<JobId>,
        hybrid: bool,
    },
    /// Someone else cancelled the job (`ace daemon cancel`, `ace daemon stop`, the watchdog).
    Cancelled { job: JobId, by: String },
    /// The client was interrupted; the job has ended, or the client stopped waiting for it.
    Interrupted,
    /// Run it one-shot.
    Miss(Miss),
}

impl Answer {
    /// What `ACE_DAEMON_TRACE` says of it.
    pub fn describe(&self) -> String {
        match self {
            Answer::Outcome {
                job: Some(job),
                hybrid: true,
                ..
            } => format!("served (job {job}, hybrid)"),
            Answer::Outcome { job: Some(job), .. } => format!("served (job {job})"),
            Answer::Outcome { job: None, .. } => "served (refused: already running)".to_string(),
            Answer::Cancelled { job, by } => format!("cancelled (job {job}, by {by})"),
            Answer::Interrupted => "interrupted".to_string(),
            Answer::Miss(Miss::Disabled) => "off".to_string(),
            Answer::Miss(miss) => format!(
                "miss {}: {}; ran without the daemon",
                miss.kind(),
                miss.detail()
            ),
        }
    }
}

/// The `ACE_DAEMON_TRACE` line of one command: how it was answered (`route`) and how long it
/// took.
pub fn trace_line(route: &str, elapsed: Duration) -> String {
    format!("[ace] daemon trace: {route} in {} ms", elapsed.as_millis())
}

/// What an interrupt does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interruption {
    /// Exit as an interrupted one-shot would.
    Exit,
    /// `cancel` went to the daemon; the request ends with the job.
    Wait,
}

#[derive(Debug, Default)]
enum Following {
    #[default]
    Nothing,
    /// Cancelled ([`Interrupts::cancel`]) before a job was followed: the request is not sent, or
    /// its job is interrupted as soon as it is accepted.
    Pending,
    Lookup(Arc<Stream>),
    Long(Arc<Stream>),
    /// A lookup's connection was closed by an interrupt.
    Closed,
    /// `cancel` was sent at this moment.
    Cancelling(Instant),
}

/// Where an interrupt (Ctrl-C, or an MCP cancellation) finds the client: between requests,
/// following a lookup or a long command, or waiting for a cancelled long command to end. Shared
/// with the thread that watches for interrupts.
#[derive(Debug, Default)]
pub struct Interrupts {
    state: Mutex<Following>,
}

impl Interrupts {
    fn state(&self) -> MutexGuard<'_, Following> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The client was interrupted: a lookup's connection is closed (the daemon cancels its job)
    /// and the client exits; a long command's daemon is sent `cancel` and the client waits for
    /// the job to end. A second interrupt, or one between requests, exits.
    pub fn interrupt(&self) -> Interruption {
        let mut state = self.state();
        Self::interrupt_following(&mut state)
    }

    /// For a client that stays after cancelling one request (`ace mcp`): as [`Self::interrupt`],
    /// and a cancellation that comes before the request's job is followed is kept, so the request
    /// is not sent, or its job is interrupted as soon as the daemon accepts it. The request then
    /// ends [`Answer::Interrupted`].
    pub fn cancel(&self) {
        let mut state = self.state();
        if matches!(*state, Following::Nothing) {
            *state = Following::Pending;
        } else {
            Self::interrupt_following(&mut state);
        }
    }

    fn interrupt_following(state: &mut Following) -> Interruption {
        match std::mem::take(state) {
            Following::Lookup(stream) => {
                stream.close();
                *state = Following::Closed;
                Interruption::Exit
            }
            Following::Long(stream) => {
                if stream.send(&ClientFrame::Cancel).is_ok() {
                    *state = Following::Cancelling(Instant::now());
                    Interruption::Wait
                } else {
                    stream.close();
                    *state = Following::Closed;
                    Interruption::Exit
                }
            }
            kept @ (Following::Pending | Following::Closed | Following::Cancelling(_)) => {
                *state = kept;
                Interruption::Exit
            }
            Following::Nothing => Interruption::Exit,
        }
    }

    /// Whether the request was cancelled before it was sent.
    fn pending(&self) -> bool {
        matches!(*self.state(), Following::Pending)
    }

    fn follow(&self, stream: &Arc<Stream>, long: bool) {
        let mut state = self.state();
        let pending = matches!(*state, Following::Pending);
        if matches!(*state, Following::Nothing) || pending {
            *state = if long {
                Following::Long(Arc::clone(stream))
            } else {
                Following::Lookup(Arc::clone(stream))
            };
        }
        if pending {
            Self::interrupt_following(&mut state);
        }
    }

    fn cancelled_at(&self) -> Option<Instant> {
        match *self.state() {
            Following::Cancelling(at) => Some(at),
            _ => None,
        }
    }

    /// The request is over: whether the client had been interrupted.
    fn finish(&self) -> bool {
        matches!(
            std::mem::take(&mut *self.state()),
            Following::Pending | Following::Closed | Following::Cancelling(_)
        )
    }
}

/// How one connection's request ended.
enum Attempt {
    Done(Answer),
    /// A long command's daemon went silent or away after accepting it.
    Lost(Miss),
}

/// Sends `call` to the daemon at `location` and follows it to its end; `sink` gets the job's
/// stderr as it comes. A miss other than [`Miss::Disabled`] is recorded in `<name>.misses`.
pub fn run(
    location: &Location,
    settings: &Settings,
    call: &Call,
    interrupts: &Interrupts,
    sink: &mut dyn FnMut(&str),
) -> Answer {
    let answer = match attempt(location, settings, call, interrupts, sink, true) {
        Attempt::Done(answer) => answer,
        // Rejoining only connects: a daemon started now could not have the job.
        Attempt::Lost(lost) => match attempt(location, settings, call, interrupts, sink, false) {
            Attempt::Done(Answer::Miss(again)) => Answer::Miss(rejoin_failed(lost, &again)),
            Attempt::Done(answer) => answer,
            Attempt::Lost(again) => Answer::Miss(rejoin_failed(lost, &again)),
        },
    };
    if let Answer::Miss(miss) = &answer
        && *miss != Miss::Disabled
    {
        let _ = Misses::record(location, &miss.kind(), miss.detail());
    }
    answer
}

/// The miss of a long command that could not rejoin its job: the first loss, with why the
/// second connection did not help.
fn rejoin_failed(lost: Miss, again: &Miss) -> Miss {
    let detail = format!("{}; rejoining: {}", lost.detail(), again.detail());
    match lost {
        Miss::Disabled => Miss::Disabled,
        Miss::Unreachable { .. } => Miss::Unreachable { detail },
        Miss::TimedOut { .. } => Miss::TimedOut { detail },
        Miss::Failed { reason, .. } => Miss::Failed { reason, detail },
    }
}

/// One connection: connect (or start a daemon, when `may_start`), send, follow.
fn attempt(
    location: &Location,
    settings: &Settings,
    call: &Call,
    interrupts: &Interrupts,
    sink: &mut dyn FnMut(&str),
    may_start: bool,
) -> Attempt {
    if interrupts.pending() {
        interrupts.finish();
        return Attempt::Done(Answer::Interrupted);
    }
    let connection = match open(location, settings, sink, may_start) {
        Ok(connection) => connection,
        Err(miss) => return Attempt::Done(Answer::Miss(miss)),
    };
    let stream = Arc::new(connection.stream);
    let opening = Opening {
        token: connection.token,
        request: ClientRequest::Run(RunRequest {
            argv: call.argv.clone(),
            cwd: call.cwd.clone(),
            env: call.env.clone(),
        }),
    };
    if let Err(error) = stream.send(&opening) {
        stream.close();
        return Attempt::Done(Answer::Miss(Miss::Unreachable {
            detail: format!("sending the request: {error}"),
        }));
    }
    let ended = follow(&stream, settings, call, interrupts, sink);
    stream.close();
    let interrupted = interrupts.finish();
    match ended {
        _ if interrupted => Attempt::Done(Answer::Interrupted),
        Followed::Answer(answer) => Attempt::Done(answer),
        Followed::Broke { miss, accepted } if accepted && call.long => Attempt::Lost(miss),
        Followed::Broke { miss, .. } => Attempt::Done(Answer::Miss(miss)),
    }
}

/// How following a request ended.
enum Followed {
    Answer(Answer),
    /// Silence, a broken connection or a protocol error, before or after `accepted`.
    Broke {
        miss: Miss,
        accepted: bool,
    },
}

/// The job this client follows.
#[derive(Debug, Clone, Copy)]
struct Accepted {
    job: JobId,
    joined: bool,
}

/// Reads the daemon's frames to the final one.
fn follow(
    stream: &Arc<Stream>,
    settings: &Settings,
    call: &Call,
    interrupts: &Interrupts,
    sink: &mut dyn FnMut(&str),
) -> Followed {
    let mut accepted: Option<Accepted> = None;
    let mut stdout = String::new();
    loop {
        let limit = match interrupts.cancelled_at() {
            Some(at) => match settings.silence.checked_sub(at.elapsed()) {
                Some(left) if !left.is_zero() => left,
                _ => return Followed::Answer(Answer::Interrupted),
            },
            None => settings.silence,
        };
        let broke = |miss| Followed::Broke {
            miss,
            accepted: accepted.is_some(),
        };
        let frame = match stream.receive::<DaemonFrame>(Some(limit)) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                return broke(Miss::internal(
                    "the daemon closed the connection before the outcome",
                ));
            }
            Err(ReceiveError::TimedOut) => {
                return broke(Miss::TimedOut {
                    detail: format!("no frame for {} ms", limit.as_millis()),
                });
            }
            Err(ReceiveError::Malformed(detail)) => {
                return broke(Miss::internal(format!("malformed frame: {detail}")));
            }
            Err(ReceiveError::Io(error)) => {
                return broke(Miss::internal(format!("the connection broke: {error}")));
            }
        };
        match frame {
            DaemonFrame::Accepted { job, joined } if accepted.is_none() => {
                if let Err(error) = stream.send(&ClientFrame::Ok) {
                    return broke(Miss::internal(format!("confirming job {job}: {error}")));
                }
                accepted = Some(Accepted { job, joined });
                interrupts.follow(stream, call.long);
            }
            DaemonFrame::Alive | DaemonFrame::Progress { done: Some(_), .. } => {}
            DaemonFrame::Stderr { text } => sink(&text),
            DaemonFrame::Progress { text, .. } => {
                // A line the command does not print: shown only as the replayed latest line of
                // a job this client joined, or to a call that wants every line.
                let joined = accepted.is_some_and(|accepted| accepted.joined);
                if call.announced || (joined && !call.quiet) {
                    sink(&format!("{text}\n"));
                }
            }
            DaemonFrame::Stdout { text, .. } => stdout.push_str(&text),
            DaemonFrame::Outcome {
                stdout: last,
                code,
                hybrid,
                ..
            } => {
                stdout.push_str(&last);
                return Followed::Answer(Answer::Outcome {
                    stdout,
                    code,
                    job: accepted.map(|accepted| accepted.job),
                    hybrid,
                });
            }
            DaemonFrame::Cancelled { job, by } => {
                return Followed::Answer(Answer::Cancelled { job, by });
            }
            DaemonFrame::Failed { reason, detail } => {
                return Followed::Answer(Answer::Miss(Miss::Failed { reason, detail }));
            }
            other @ (DaemonFrame::Accepted { .. } | DaemonFrame::Report(_)) => {
                return broke(Miss::internal(format!("unexpected frame: {other:?}")));
            }
        }
    }
}

/// A connection to the daemon at `location`. When none answers and `may_start` with an origin,
/// a daemon is started (unless one is starting or the back-off forbids it) and waited for up to
/// the start wait.
fn open(
    location: &Location,
    settings: &Settings,
    sink: &mut dyn FnMut(&str),
    may_start: bool,
) -> Result<Connection, Miss> {
    let failed = match endpoint::connect(location, settings.carriers, settings.connect) {
        Ok(connection) => return Ok(connection),
        Err(failed) => failed,
    };
    report_blocked(location, &failed, sink);
    let origin = settings
        .origin
        .as_ref()
        .filter(|_| may_start && launcher::SUPPORTED);
    let Some(origin) = origin else {
        return Err(Miss::Unreachable {
            detail: failed.to_string(),
        });
    };
    let launch = Launch {
        location: location.clone(),
        origin: origin.clone(),
    };
    let started = match launcher::start(&launch, sink) {
        Start::NotStarted(why) => {
            return Err(Miss::Unreachable {
                detail: format!("{failed}; {why}"),
            });
        }
        Start::Started => "started a daemon",
        Start::UnderWay => "a daemon is starting",
    };
    launcher::wait_for(
        location,
        settings.carriers,
        settings.connect,
        settings.start_wait,
    )
    .map_err(|again| Miss::Unreachable {
        detail: format!(
            "{started}, which did not answer within {} ms: {again}",
            settings.start_wait.as_millis()
        ),
    })
}

/// When a carrier was refused by the system while a daemon holds its lock (so one is there but
/// this client cannot reach it), says so on the sink and records it in the directory's
/// `blocked` file.
fn report_blocked(location: &Location, failed: &ConnectFailed, sink: &mut dyn FnMut(&str)) {
    let Some(refused) = failed.refused() else {
        return;
    };
    if !endpoint::lock_held(location) {
        return;
    }
    let target = match refused.carrier {
        Carrier::Unix => location.file("sock").display().to_string(),
        Carrier::Tcp => format!("loopback TCP ({})", location.file("port").display()),
    };
    let line = format!(
        "[ace] blocked: connect {target} ({}). Running without the daemon. Allow local sockets for ace here, or run \"ace daemon stop\" so a daemon this command can reach replaces it.",
        refused.error
    );
    sink(&format!("{line}\n"));
    if let Err(error) = ace_engine::blocked::record(&location.dir, &line) {
        sink(&format!(
            "[ace] blocked: writing {} ({error}). The entry above was not recorded. ace needs to write under {}.\n",
            location.dir.join(ace_engine::blocked::FILE_NAME).display(),
            location.dir.display()
        ));
    }
}

#[cfg(test)]
mod tests;
