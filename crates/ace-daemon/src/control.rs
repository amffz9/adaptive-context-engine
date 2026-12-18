//! Control: `ace daemon status`, `stop`, `jobs` and `cancel`. `status` and `stop` work through
//! the daemon directory's files for daemons of any build; `jobs` and `cancel` address the
//! caller's build. Each returns what to print and the exit code; `stop` also says what it waits
//! for as it waits.

use crate::endpoint::{
    self, Carriers, ConnectFailed, DaemonDirectory, ExitRecord, Listed, Location, Misses,
    SpawnMarker, StatusFile,
};
use crate::launcher;
use crate::protocol::{
    CancelRequest, ClientRequest, DaemonFrame, DaemonStatus, JobRow, Opening, Report,
};
use crate::transport::{ReceiveError, SILENCE};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// How long a control command's connect may take.
pub const CONTROL_CONNECT: Duration = Duration::from_secs(1);
/// How often `stop` looks whether a daemon is gone.
const STOP_STEP: Duration = Duration::from_millis(50);
/// How long `stop` waits for a daemon without a bulk build before it says it is waiting.
const STOP_QUIET: Duration = Duration::from_millis(200);

/// Where a control command looks.
#[derive(Debug, Clone)]
pub struct Target {
    pub directory: DaemonDirectory,
    /// This machine's name and the caller's build id, which give the caller's daemon its name.
    pub host: String,
    pub build: String,
    pub carriers: Carriers,
}

/// What a command prints on stdout and its exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Printed {
    pub stdout: String,
    pub code: i32,
}

impl Printed {
    fn line(text: impl Into<String>, code: i32) -> Printed {
        let mut stdout = text.into();
        stdout.push('\n');
        Printed { stdout, code }
    }
}

const NO_DAEMON: &str = "no daemon running";

/// Why a request got no answer.
#[derive(Debug)]
pub enum RequestError {
    Unreachable(ConnectFailed),
    Io(std::io::Error),
    Receive(ReceiveError),
    /// The connection ended before a final frame.
    Ended,
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestError::Unreachable(error) => write!(f, "{error}"),
            RequestError::Io(error) => write!(f, "{error}"),
            RequestError::Receive(error) => write!(f, "{error}"),
            RequestError::Ended => write!(f, "the daemon closed the connection"),
        }
    }
}

/// Sends `request` to the daemon at `location` and returns its final frame.
pub fn request(
    location: &Location,
    carriers: Carriers,
    request: ClientRequest,
) -> Result<DaemonFrame, RequestError> {
    let connection = endpoint::connect(location, carriers, CONTROL_CONNECT)
        .map_err(RequestError::Unreachable)?;
    connection
        .stream
        .send(&Opening {
            token: connection.token,
            request,
        })
        .map_err(RequestError::Io)?;
    loop {
        match connection.stream.receive::<DaemonFrame>(Some(SILENCE)) {
            Ok(Some(frame)) if frame.is_final() => return Ok(frame),
            Ok(Some(_)) => {}
            Ok(None) => return Err(RequestError::Ended),
            Err(error) => return Err(RequestError::Receive(error)),
        }
    }
}

/// The daemon directory, canonical, when it exists and is usable.
fn existing(target: &Target) -> Option<Result<Location, endpoint::Unusable>> {
    target
        .directory
        .dir
        .is_dir()
        .then(|| endpoint::locate(&target.directory, &target.host, &target.build))
}

/// `ace daemon status [--json]`.
pub fn status(target: &Target, json: bool) -> Printed {
    let own = match existing(target) {
        None => return no_daemon_status(target, json),
        Some(Err(error)) => return Printed::line(format!("[ace] {error}"), 1),
        Some(Ok(own)) => own,
    };
    let listed: Vec<Listed> = endpoint::list(&own.dir, target.carriers)
        .into_iter()
        .filter(|daemon| daemon.live || has_files(&daemon.location, &REMAINS))
        .collect();
    let mut entries = Vec::new();
    let mut text = String::new();
    for daemon in &listed {
        let mine = daemon.location.name == own.name;
        let report = if daemon.live && mine {
            match request(&daemon.location, target.carriers, ClientRequest::Status) {
                Ok(DaemonFrame::Report(Report::Status(status))) => Some(status),
                _ => None,
            }
        } else {
            None
        };
        let cleared = !daemon.live && has_files(&daemon.location, &STALE);
        if !daemon.live {
            // Before its status file goes: a daemon killed soon after its start is a failed start.
            let _ = launcher::account_for_dead(&daemon.location);
        }
        if cleared {
            endpoint::clear(&daemon.location);
        }
        let start = SpawnMarker::read(&daemon.location).filter(|_| !daemon.live);
        describe(&mut text, daemon, mine, cleared, report.as_ref());
        describe_start(&mut text, start.as_ref());
        entries.push(json!({
            "name": daemon.location.name,
            "live": daemon.live,
            "thisBuild": mine,
            "status": daemon.status,
            "report": report,
            "lastExit": daemon.exit,
            "misses": daemon.misses,
            "start": start.as_ref().map(|start| json!({
                "failures": start.failures,
                "attemptMs": start.attempt_ms,
                "error": start.error,
                "underWay": launcher::under_way(start, endpoint::now_ms()),
                "nextAttemptMs": launcher::next_attempt_ms(start),
            })),
            "cleared": cleared,
        }));
    }
    let blocked = endpoint::blocked_entries(&own.dir);
    if json {
        let value = json!({
            "directory": own.dir,
            "daemons": entries,
            "blocked": blocked,
        });
        return Printed::line(pretty(&value), 0);
    }
    if listed.iter().all(|daemon| !daemon.live) {
        text.insert_str(0, &format!("{NO_DAEMON}\n"));
    }
    if !blocked.is_empty() {
        let _ = writeln!(text, "blocked (latest last):");
        for entry in &blocked {
            let _ = writeln!(text, "  {} ago: {}", ago(entry.time_ms), entry.text);
        }
    }
    Printed {
        stdout: text,
        code: 0,
    }
}

fn no_daemon_status(target: &Target, json: bool) -> Printed {
    if json {
        Printed::line(
            pretty(&json!({"directory": target.directory.dir, "daemons": []})),
            0,
        )
    } else {
        Printed::line(NO_DAEMON, 0)
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// What `status` removes of a daemon that is not running.
const STALE: [&str; 5] = ["sock", "port", "json", "stop", "exit"];
/// What makes `status` list a daemon that is not running: its stale files, its misses or its
/// start marker.
const REMAINS: [&str; 7] = ["sock", "port", "json", "stop", "exit", "misses", "spawn"];

/// Whether any of the files `extensions` is left of a daemon.
fn has_files(location: &Location, extensions: &[&str]) -> bool {
    extensions
        .iter()
        .any(|extension| location.file(extension).exists())
}

fn ago(ms: u64) -> String {
    span(endpoint::now_ms().saturating_sub(ms) / 1000)
}

/// `42s`, `3m 5s`, `2h 10m`.
fn span(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// The requests clients ran without the daemon:
/// `  misses: <kind> <n>, ...; last: <kind> <ago> ago (<detail>)`.
fn describe_misses(text: &mut String, misses: Option<&Misses>) {
    let Some(misses) = misses.filter(|misses| !misses.counts.is_empty()) else {
        return;
    };
    let counts: Vec<String> = misses
        .counts
        .iter()
        .map(|(kind, count)| format!("{kind} {count}"))
        .collect();
    let _ = write!(text, "  misses: {}", counts.join(", "));
    if let Some(last) = &misses.last {
        let _ = write!(
            text,
            "; last: {} {} ago ({})",
            last.kind,
            ago(last.time_ms),
            last.detail
        );
    }
    text.push('\n');
}

/// A start under way or failed: `  starting (attempt N)` or
/// `  N start failures, last: <error>, next attempt in <time>`.
fn describe_start(text: &mut String, start: Option<&SpawnMarker>) {
    let Some(start) = start else {
        return;
    };
    let now = endpoint::now_ms();
    if launcher::under_way(start, now) {
        let _ = writeln!(text, "  starting (attempt {})", start.failures);
        return;
    }
    let next = launcher::next_attempt_ms(start);
    let when = if next > now {
        format!("in {}", span(next.saturating_sub(now).div_ceil(1000)))
    } else {
        "with the next command".to_string()
    };
    let _ = writeln!(
        text,
        "  {} start failure{}, last: {}, next attempt {when}",
        start.failures,
        if start.failures == 1 { "" } else { "s" },
        start
            .error
            .as_deref()
            .unwrap_or("the daemon never listened")
    );
}

fn describe(
    text: &mut String,
    daemon: &Listed,
    mine: bool,
    cleared: bool,
    report: Option<&DaemonStatus>,
) {
    describe_daemon(text, daemon, mine, cleared, report);
    describe_misses(text, daemon.misses.as_ref());
}

fn describe_daemon(
    text: &mut String,
    daemon: &Listed,
    mine: bool,
    cleared: bool,
    report: Option<&DaemonStatus>,
) {
    let name = &daemon.location.name;
    let build = if mine { "this build" } else { "another build" };
    if !daemon.live {
        let _ = write!(text, "daemon {name}: not running ({build})");
        if let Some(ExitRecord { cause, time_ms, .. }) = &daemon.exit {
            let _ = write!(text, ", exited ({cause}) {} ago", ago(*time_ms));
        } else if let Some(status) = &daemon.status {
            let _ = write!(text, ", pid {} gone without an exit record", status.pid);
        }
        if cleared {
            text.push_str("; its files were removed");
        }
        text.push('\n');
        return;
    }
    let _ = write!(text, "daemon {name}: live ({build})");
    let Some(status) = &daemon.status else {
        text.push_str(", starting\n");
        return;
    };
    let StatusFile {
        pid,
        role,
        build,
        source,
        socket,
        port,
        started_ms,
        settings,
        ..
    } = status;
    let _ = writeln!(text, ", {role}, pid {pid}, up {}", ago(*started_ms));
    let _ = writeln!(text, "  build {build}, source {}", source.display());
    let carriers = crate::lifecycle::carriers_text(socket.as_deref(), *port);
    let _ = writeln!(text, "  carriers: {carriers}");
    let _ = writeln!(
        text,
        "  start settings: idle {} ms, GPU idle {} ms, repository idle {} ms, cache {} MiB",
        settings.idle_ms, settings.gpu_idle_ms, settings.repo_idle_ms, settings.cache_mb
    );
    let Some(report) = report else {
        return;
    };
    let served: Vec<String> = report
        .served
        .iter()
        .map(|served| format!("{} {} {}", served.kind, served.state, served.count))
        .collect();
    let _ = writeln!(
        text,
        "  jobs running: {}; served: {}; hybrid queries: {}",
        report.jobs_running,
        if served.is_empty() {
            "none".to_string()
        } else {
            served.join(", ")
        },
        report.hybrid_served
    );
    let _ = writeln!(
        text,
        "  model loads: {}; repositories open: {} (opened {}, released idle {}, connections opened {}); memory: {} of {} MiB allotted",
        report.model_loads,
        report.repos.len(),
        report.repos_opened,
        report.repos_released_idle,
        report.connections_opened,
        report.memory_allotted.div_ceil(1024 * 1024),
        report.memory_total / (1024 * 1024),
    );
    for repo in &report.repos {
        let _ = writeln!(text, "    {}", repo.index.display());
    }
    if !report.failed.is_empty() {
        let failed: Vec<String> = report
            .failed
            .iter()
            .map(|failed| format!("{} {}", failed.reason, failed.count))
            .collect();
        let _ = writeln!(text, "  failed: {}", failed.join(", "));
    }
}

/// `ace daemon stop [--now]`: asks every live daemon in the directory to exit and waits for each
/// to release its lock, saying which bulk builds it waits for (`--now` cancels them).
pub fn stop(target: &Target, now: bool, say: &mut dyn FnMut(&str)) -> Printed {
    let own = match existing(target) {
        None => return Printed::line(NO_DAEMON, 0),
        Some(Err(error)) => return Printed::line(format!("[ace] {error}"), 1),
        Some(Ok(own)) => own,
    };
    let live: Vec<Listed> = endpoint::list(&own.dir, target.carriers)
        .into_iter()
        .filter(|daemon| daemon.live)
        .collect();
    if live.is_empty() {
        return Printed::line(NO_DAEMON, 0);
    }
    // Asked before the stop: a draining daemon no longer listens.
    let building: Vec<Vec<String>> = live
        .iter()
        .map(|daemon| {
            if daemon.location.name == own.name && !now {
                bulk_builds(&daemon.location, target.carriers)
            } else {
                Vec::new()
            }
        })
        .collect();
    for daemon in &live {
        if let Err(error) = endpoint::request_stop(&daemon.location, now) {
            say(&format!(
                "[ace] cannot ask daemon {} to stop: {error}",
                daemon.location.name
            ));
        }
    }
    let mut stopped = 0;
    for (daemon, bulk) in live.iter().zip(&building) {
        // Said once: a draining daemon no longer answers, so its progress cannot be refreshed.
        let say_at = Instant::now()
            + if bulk.is_empty() {
                STOP_QUIET
            } else {
                Duration::ZERO
            };
        let mut said = false;
        while endpoint::lock_held(&daemon.location) {
            if !said && Instant::now() >= say_at {
                said = true;
                say(&waiting_line(daemon, bulk));
            }
            std::thread::sleep(STOP_STEP);
        }
        stopped += 1;
    }
    Printed::line(
        format!(
            "stopped {stopped} daemon{}",
            if stopped == 1 { "" } else { "s" }
        ),
        0,
    )
}

/// The bulk builds a daemon of this build runs, as `stop` names them.
fn bulk_builds(location: &Location, carriers: Carriers) -> Vec<String> {
    match request(location, carriers, ClientRequest::Jobs { all: false }) {
        Ok(DaemonFrame::Report(Report::Jobs { jobs })) => jobs
            .iter()
            .filter(|job| job.bulk)
            .map(|job| match &job.progress {
                Some(progress) => format!("{} (job {}, {progress})", command_text(job), job.id),
                None => format!("{} (job {})", command_text(job), job.id),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// What `stop` says while a daemon has not exited yet, naming the bulk builds it found.
fn waiting_line(daemon: &Listed, bulk: &[String]) -> String {
    let name = &daemon.location.name;
    let pid = daemon
        .status
        .as_ref()
        .map_or(String::new(), |status| format!(" (pid {})", status.pid));
    if bulk.is_empty() {
        format!("[ace] waiting for daemon {name}{pid} to exit")
    } else {
        format!(
            "[ace] waiting for daemon {name}{pid} to finish its bulk build: {}; \"ace daemon stop --now\" discards it",
            bulk.join(", ")
        )
    }
}

/// `ace <argv>`.
fn command_text(job: &JobRow) -> String {
    format!("ace {}", job.argv.join(" "))
}

/// The caller's live daemon, or what to print instead.
fn own_daemon(target: &Target, code_without: i32) -> Result<Location, Printed> {
    match existing(target) {
        None => Err(Printed::line(NO_DAEMON, code_without)),
        Some(Err(error)) => Err(Printed::line(format!("[ace] {error}"), 1)),
        Some(Ok(own)) if endpoint::is_live(&own, target.carriers) => Ok(own),
        Some(Ok(_)) => Err(Printed::line(NO_DAEMON, code_without)),
    }
}

fn unexpected(frame: &Result<DaemonFrame, RequestError>) -> Printed {
    match frame {
        Ok(DaemonFrame::Failed { reason, detail }) => Printed::line(
            format!("[ace] the daemon refused: {} ({detail})", reason.as_str()),
            1,
        ),
        Ok(other) => Printed::line(
            format!("[ace] unexpected answer from the daemon: {other:?}"),
            1,
        ),
        Err(error) => Printed::line(format!("[ace] the daemon did not answer: {error}"), 1),
    }
}

/// `ace daemon jobs [--all] [--json]`.
pub fn jobs(target: &Target, all: bool, json: bool) -> Printed {
    let own = match own_daemon(target, 0) {
        Ok(own) => own,
        Err(printed) => {
            return if json {
                Printed::line("[]", 0)
            } else {
                printed
            };
        }
    };
    let answer = request(&own, target.carriers, ClientRequest::Jobs { all });
    let Ok(DaemonFrame::Report(Report::Jobs { jobs })) = &answer else {
        return unexpected(&answer);
    };
    if json {
        return Printed::line(pretty(&json!(jobs)), 0);
    }
    if jobs.is_empty() {
        return Printed::line("no jobs", 0);
    }
    Printed {
        stdout: job_table(jobs),
        code: 0,
    }
}

/// The rows of `ace daemon jobs`, columns aligned.
pub fn job_table(jobs: &[JobRow]) -> String {
    let mut rows = vec![[
        "JOB".to_string(),
        "STATE".to_string(),
        "PROGRESS".to_string(),
        "CLIENTS".to_string(),
        "COMMAND".to_string(),
    ]];
    for job in jobs {
        let progress = match (&job.progress, &job.waits_for) {
            (_, Some(waits)) if job.state == "waiting" => format!("for {waits}"),
            (Some(progress), _) => progress.clone(),
            _ => "-".to_string(),
        };
        let clients = if job.detached {
            "detached".to_string()
        } else {
            job.clients.to_string()
        };
        rows.push([
            job.id.to_string(),
            job.state.clone(),
            progress,
            clients,
            command_text(job),
        ]);
    }
    let mut widths = [0usize; 5];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in &rows {
        let mut line = String::new();
        for (index, (cell, width)) in row.iter().zip(widths).enumerate() {
            if index + 1 == row.len() {
                line.push_str(cell);
            } else {
                let _ = write!(line, "{cell:<width$}  ");
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// `ace daemon cancel <id> | --all`.
pub fn cancel(target: &Target, which: CancelRequest) -> Printed {
    let all = which == CancelRequest::All;
    let own = match own_daemon(target, if all { 0 } else { 1 }) {
        Ok(own) => own,
        Err(printed) => return printed,
    };
    let answer = request(&own, target.carriers, ClientRequest::Cancel(which));
    let Ok(DaemonFrame::Report(Report::Cancel { cancelled, missing })) = &answer else {
        return unexpected(&answer);
    };
    let mut stdout = String::new();
    for id in cancelled {
        let _ = writeln!(stdout, "cancelled job {id}");
    }
    for id in missing {
        let _ = writeln!(stdout, "no running job {id}");
    }
    if stdout.is_empty() {
        stdout.push_str("no jobs\n");
    }
    Printed {
        stdout,
        code: i32::from(!missing.is_empty()),
    }
}
