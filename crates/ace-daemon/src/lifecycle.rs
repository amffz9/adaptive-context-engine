//! Lifecycle: one daemon's start, singleton, housekeeping and exit.
//!
//! `starting --claimed--> serving --exit cause--> draining --> gone`; `starting --claim taken
//! after 2 s--> gone`. A daemon claims its name (the lock), removes a stale stop file and
//! socket, listens on the carriers it can open (`AF_UNIX` by relative name, loopback TCP with a
//! fresh token in `<name>.port`), writes its status file (with the failed starts before it, from
//! the start marker), removes the start marker and serves.
//! Housekeeping every 500 ms looks for an exit cause: a stop file newer than the claim, the
//! source executable missing or changed (`replaced`), no connection and no job for the idle time,
//! or the core draining after a job that did not stop (`unhealthy`); it also releases the
//! repositories idle for `ACE_DAEMON_REPO_IDLE_MS` ([`Core::release_idle_repos`]).
//! Draining: no more requests; lookups and `embed` are cancelled; bulk builds are let finish unless the stop asked `now`
//! (the rest get 30 s); then the exit record is written, the carriers' files are removed and the
//! lock is released.

use crate::Core;
use crate::endpoint::{
    self, CLAIM_WAIT, Carriers, ExitRecord, FileStamp, Location, PortFile, SpawnMarker,
    StartSettings, StatusFile, StopFile,
};
use crate::serve::{ServeSettings, Server};
use crate::transport::{self, CONNECT_LIMIT, Listener};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// `ACE_DAEMON_IDLE_MS` when unset.
pub const DEFAULT_IDLE: Duration = Duration::from_secs(600);

/// How a daemon runs.
#[derive(Debug, Clone)]
pub struct DaemonSettings {
    /// No connection and no job for this long ends the daemon.
    pub idle: Duration,
    pub housekeeping: Duration,
    pub heartbeat: Duration,
    /// How long jobs other than bulk builds get to end when the daemon drains.
    pub drain_grace: Duration,
    pub carriers: Carriers,
    pub serve: ServeSettings,
    /// The daemon's working directory becomes its daemon directory (a real daemon). Tests that
    /// run a daemon inside their own process leave theirs alone.
    pub own_working_directory: bool,
    /// What the status file reports as the start-time settings.
    pub start: StartSettings,
    pub role: &'static str,
}

impl Default for DaemonSettings {
    fn default() -> Self {
        DaemonSettings {
            idle: DEFAULT_IDLE,
            housekeeping: Duration::from_millis(500),
            heartbeat: Duration::from_secs(1),
            drain_grace: Duration::from_secs(30),
            carriers: Carriers::BOTH,
            serve: ServeSettings::default(),
            own_working_directory: true,
            start: StartSettings {
                idle_ms: 600_000,
                gpu_idle_ms: 180_000,
                repo_idle_ms: 300_000,
                cache_mb: crate::DEFAULT_CACHE_MB,
            },
            role: crate::DAEMON_ROLE,
        }
    }
}

/// Which executable a daemon is: its build id and the source it watches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub build: String,
    /// The executable the daemon was started from; a change to it ends the daemon.
    pub source: PathBuf,
}

/// Why a daemon exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCause {
    /// A stop file (`now`: bulk builds were cancelled too).
    Stop {
        now: bool,
    },
    /// The source executable is missing or changed.
    Replaced,
    Idle,
    /// The core drained after a job that did not stop.
    Unhealthy,
}

impl ExitCause {
    pub fn as_str(self) -> &'static str {
        match self {
            ExitCause::Stop { .. } => "stop",
            ExitCause::Replaced => "replaced",
            ExitCause::Idle => "idle",
            ExitCause::Unhealthy => "unhealthy",
        }
    }
}

/// How [`run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    /// Another daemon held the name for the whole claim wait.
    AlreadyRunning,
    Exited(ExitCause),
}

/// A daemon's log: one line at a time (stderr for `ace daemon run`).
pub type Log = dyn Fn(&str) + Send + Sync;

/// What is listening, for the status file and for waking the accept threads at exit.
struct Listening {
    unix: Option<Listener>,
    tcp: Option<(Listener, PortFile)>,
}

/// Opens the carriers in `carriers` that can be opened; removes the files of those not opened.
fn listen(location: &Location, carriers: Carriers, log: &Log) -> Listening {
    let unix = if carriers.unix {
        match transport::listen_unix(&location.dir, &location.file_name("sock")) {
            Ok(listener) => Some(listener),
            Err(error) => {
                log(&format!(
                    "[ace] daemon: cannot listen on {}: {error}",
                    location.file("sock").display()
                ));
                None
            }
        }
    } else {
        None
    };
    if unix.is_none() {
        let _ = std::fs::remove_file(location.file("sock"));
    }
    let tcp = if carriers.tcp {
        let opened = transport::listen_tcp().and_then(|listener| {
            let port = PortFile {
                port: listener.port().unwrap_or(0),
                token: endpoint::new_token(),
            };
            port.write(location)?;
            Ok((listener, port))
        });
        match opened {
            Ok(opened) => Some(opened),
            Err(error) => {
                log(&format!(
                    "[ace] daemon: cannot listen on loopback TCP: {error}"
                ));
                None
            }
        }
    } else {
        None
    };
    if tcp.is_none() {
        let _ = std::fs::remove_file(location.file("port"));
    }
    Listening { unix, tcp }
}

/// Accepts on `listener` until the server stops accepting; each connection gets a thread.
fn spawn_acceptor(listener: Listener, server: Arc<Server>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        loop {
            match listener.accept() {
                Ok(stream) => {
                    if server.is_stopping() {
                        stream.close();
                        return;
                    }
                    let server = Arc::clone(&server);
                    std::thread::spawn(move || server.handle(stream));
                }
                Err(_) if server.is_stopping() => return,
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    })
}

/// A stop file asks this daemon to exit when it was written after the claim.
fn stop_requested(location: &Location, claimed: SystemTime) -> Option<StopFile> {
    let stop = StopFile::read(location)?;
    let written = StopFile::written(location)?;
    (written >= claimed).then_some(stop)
}

/// Runs a daemon at `location` with `core` until an exit cause, then drains and exits. Returns
/// [`RunEnd::AlreadyRunning`] when another daemon kept the name for the whole claim wait.
#[expect(
    clippy::too_many_lines,
    reason = "the daemon's life in order: claim, listen, serve, drain, exit"
)]
pub fn run(
    location: &Location,
    identity: &Identity,
    core: Arc<Core>,
    settings: &DaemonSettings,
    log: &Log,
) -> std::io::Result<RunEnd> {
    if settings.own_working_directory
        && let Err(error) = std::env::set_current_dir(&location.dir)
    {
        // The socket is still bound by a relative name, from an ancestor (see `transport`).
        log(&format!(
            "[ace] daemon: cannot make {} the working directory: {error}",
            location.dir.display()
        ));
    }
    let Some(claim) = endpoint::claim(location, CLAIM_WAIT)? else {
        return Ok(RunEnd::AlreadyRunning);
    };
    // A stop file and an exit record from an earlier daemon belong to its life, not ours.
    if StopFile::written(location).is_some_and(|written| written <= claim.at) {
        let _ = std::fs::remove_file(location.file("stop"));
    }
    let _ = std::fs::remove_file(location.file("exit"));
    let listening = listen(location, settings.carriers, log);
    if listening.unix.is_none() && listening.tcp.is_none() {
        return Err(std::io::Error::other("no carrier could be opened"));
    }
    let source_stamp = FileStamp::of(&identity.source).ok();
    // The attempts before this start that failed; this one did not.
    let start_failures =
        SpawnMarker::read(location).map_or(0, |marker| marker.failures.saturating_sub(1));
    let token = listening
        .tcp
        .as_ref()
        .map(|(_, port)| port.token.clone())
        .unwrap_or_default();
    let server = Server::new(
        Arc::clone(&core),
        token,
        settings.serve,
        identity.build.clone(),
    );
    let status = StatusFile {
        pid: std::process::id(),
        role: settings.role.to_string(),
        build: identity.build.clone(),
        source: identity.source.clone(),
        socket: listening.unix.as_ref().map(|_| location.file_name("sock")),
        port: listening.tcp.as_ref().map(|(_, port)| port.port),
        started_ms: endpoint::now_ms(),
        settings: settings.start.clone(),
        start_failures,
    };
    status.write(location)?;
    SpawnMarker::remove(location);
    let tcp_port = listening.tcp.as_ref().map(|(_, port)| port.port);
    let has_unix = listening.unix.is_some();
    let mut acceptors = Vec::new();
    if let Some(listener) = listening.unix {
        acceptors.push(spawn_acceptor(listener, Arc::clone(&server)));
    }
    if let Some((listener, _)) = listening.tcp {
        acceptors.push(spawn_acceptor(listener, Arc::clone(&server)));
    }
    log(&format!(
        "[ace] daemon {} serving in {} (pid {}; {})",
        location.name,
        location.dir.display(),
        status.pid,
        carriers_text(status.socket.as_deref(), tcp_port),
    ));

    let tick = settings.housekeeping.min(settings.heartbeat);
    let mut last_heartbeat = Instant::now();
    let cause = loop {
        std::thread::sleep(tick);
        if last_heartbeat.elapsed() >= settings.heartbeat {
            last_heartbeat = Instant::now();
            server.heartbeat();
        }
        if let Some(stop) = stop_requested(location, claim.at) {
            break ExitCause::Stop { now: stop.now };
        }
        // A start marker made while this daemon serves (a client that raced its claim, or a
        // daemon that gave up its claim to this one) is moot.
        if location.file("spawn").exists() {
            SpawnMarker::remove(location);
        }
        if let Some(stamp) = source_stamp
            && FileStamp::of(&identity.source).ok() != Some(stamp)
        {
            break ExitCause::Replaced;
        }
        if core.draining().is_some() {
            break ExitCause::Unhealthy;
        }
        core.release_idle_repos(Instant::now());
        if server
            .idle_since()
            .is_some_and(|since| since.elapsed() >= settings.idle)
        {
            break ExitCause::Idle;
        }
    };
    log(&format!(
        "[ace] daemon {}: exiting ({})",
        location.name,
        cause.as_str()
    ));

    // Draining: no new requests, the carriers closed.
    server.stop_accepting();
    if has_unix {
        let _ = transport::connect_unix(&location.dir, &location.file_name("sock"), CONNECT_LIMIT);
    }
    if let Some(port) = tcp_port {
        let _ = transport::connect_tcp(port, CONNECT_LIMIT);
    }
    for acceptor in acceptors {
        let _ = acceptor.join();
    }
    let _ = std::fs::remove_file(location.file("sock"));
    let _ = std::fs::remove_file(location.file("port"));
    server.note_stop_cancels();
    core.close();
    let mut now = matches!(cause, ExitCause::Stop { now: true });
    if now {
        server.cancel_all_for_stop();
    }
    let draining = Instant::now();
    let mut said_waiting = false;
    loop {
        // The clients of the jobs let finish keep hearing from the daemon: without a frame for
        // the silence limit they would give a build up and run it again one-shot.
        if last_heartbeat.elapsed() >= settings.heartbeat {
            last_heartbeat = Instant::now();
            server.heartbeat();
        }
        if !now && stop_requested(location, claim.at).is_some_and(|stop| stop.now) {
            now = true;
            server.cancel_all_for_stop();
        }
        let running = core.jobs(false);
        if running.is_empty() && server.connections() == 0 {
            break;
        }
        let bulk = running
            .iter()
            .any(|job| core.job(job.id).is_some_and(|job| job.is_bulk_build()));
        if core.settled() && (server.connections() == 0 || !bulk) {
            break;
        }
        if !bulk && draining.elapsed() >= settings.drain_grace {
            break;
        }
        if bulk && !said_waiting {
            said_waiting = true;
            log(&format!(
                "[ace] daemon {}: {}",
                location.name,
                if now {
                    "waiting for the cancelled jobs to end"
                } else {
                    "waiting for a bulk build to finish"
                }
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = ExitRecord {
        pid: std::process::id(),
        cause: cause.as_str().to_string(),
        time_ms: endpoint::now_ms(),
    }
    .write(location);
    let _ = std::fs::remove_file(location.file("json"));
    let _ = std::fs::remove_file(location.file("stop"));
    drop(claim);
    log(&format!("[ace] daemon {}: gone", location.name));
    Ok(RunEnd::Exited(cause))
}

#[cfg(test)]
mod tests;

/// The carriers a daemon serves on, as its start line and `ace daemon status` show them.
pub(crate) fn carriers_text(socket: Option<&str>, port: Option<u16>) -> String {
    match (socket, port) {
        (Some(socket), Some(port)) => format!("socket {socket}, tcp 127.0.0.1:{port}"),
        (Some(socket), None) => format!("socket {socket}"),
        (None, Some(port)) => format!("tcp 127.0.0.1:{port}"),
        (None, None) => "no carrier".to_string(),
    }
}
