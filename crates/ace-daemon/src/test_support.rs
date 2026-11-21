//! What the daemon's tests share: scratch directories, a front end that plays commands, a daemon
//! run inside the test process, and a hand-written client.

use crate::endpoint::{self, Carriers, DaemonDirectory, Location};
use crate::lifecycle::{self, DaemonSettings, Identity, RunEnd};
use crate::protocol::{ClientFrame, ClientRequest, DaemonFrame, Opening, RunRequest};
use crate::runner::{FrontEnd, JobParts, LongCommand, Outcome};
use crate::transport::{CONNECT_LIMIT, Stream};
use crate::{Core, CoreSettings};
use ace_engine::commands::EnvVars;
use ace_engine::indexer::IndexHooks;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A directory removed on drop.
pub struct Scratch {
    pub path: PathBuf,
}

impl Scratch {
    pub fn new(name: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ace-d-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let path = ace_engine::platform::canonicalize(&path).unwrap();
        Scratch { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Polls `check` every 10 ms for up to 30 s.
pub fn eventually(what: &str, check: impl Fn() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A front end that plays commands, so tests control how long a job takes and what it prints:
///
/// - `echo <text>`: prints `<text>` on stdout, `said <text>` on stderr, and announces
///   `quiet <text>` (a line the command does not print).
/// - `big <bytes>`: that many bytes of stdout.
/// - `embed`, `reindex`, `search` with `--steps N` (default 1), `--step-ms M` (default 10),
///   `--total T` (default N) and `--hold`: reports progress `i/T` at each step, sleeping `M` ms
///   between; with `--hold` waits after its last step until cancelled. Cancelled: exit 130.
///   `--root <dir>` names the repository (long commands with equal arguments join).
#[derive(Debug, Clone, Copy)]
pub struct Playback;

fn flag(argv: &[String], name: &str) -> Option<String> {
    argv.iter()
        .position(|word| word == name)
        .and_then(|at| argv.get(at + 1).cloned())
}

fn number(argv: &[String], name: &str, default: usize) -> usize {
    flag(argv, name)
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

impl FrontEnd for Playback {
    fn execute(&self, argv: &[String], _cwd: &Path, _vars: &EnvVars, parts: &JobParts) -> Outcome {
        let mut hooks = parts.hooks(false, Duration::ZERO, Duration::ZERO);
        match argv.first().map(String::as_str) {
            Some("echo") => {
                let text = argv[1..].join(" ");
                hooks.notice(&format!("said {text}"));
                parts.job().announce(&format!("quiet {text}"));
                Outcome {
                    stdout: format!("{text}\n"),
                    stderr: String::new(),
                    code: 0,
                }
            }
            Some("big") => Outcome {
                stdout: "x".repeat(argv.get(1).and_then(|n| n.parse().ok()).unwrap_or(0)),
                stderr: String::new(),
                code: 0,
            },
            _ => {
                let steps = number(argv, "--steps", 1);
                let total = number(argv, "--total", steps);
                let pause = Duration::from_millis(number(argv, "--step-ms", 10) as u64);
                let cancelled = || Outcome {
                    stdout: String::new(),
                    stderr: "[ace] error: cancelled\n".to_string(),
                    code: 130,
                };
                for step in 1..=steps {
                    if hooks.cancelled() {
                        return cancelled();
                    }
                    hooks.embed_progress(step, total);
                    hooks.tick(ace_engine::indexer::Step::Embedding);
                    std::thread::sleep(pause);
                }
                while argv.iter().any(|word| word == "--hold") {
                    if hooks.cancelled() {
                        return cancelled();
                    }
                    hooks.tick(ace_engine::indexer::Step::Embedding);
                    std::thread::sleep(Duration::from_millis(10));
                }
                Outcome {
                    stdout: format!("{} done\n", argv[0]),
                    stderr: String::new(),
                    code: 0,
                }
            }
        }
    }

    fn long_command(&self, argv: &[String]) -> Option<LongCommand> {
        if !matches!(argv.first().map(String::as_str), Some("embed" | "reindex")) {
            return None;
        }
        let root_arg = flag(argv, "--root");
        let mut args = Vec::new();
        let mut words = argv.iter();
        while let Some(word) = words.next() {
            if word == "--root" {
                words.next();
            } else {
                args.push(word.clone());
            }
        }
        Some(LongCommand {
            args: args.join(" "),
            root_arg,
            force: argv.iter().any(|word| word == "--force"),
        })
    }
}

/// A daemon running inside the test process, on a thread.
pub struct TestDaemon {
    pub location: Location,
    pub core: Arc<Core>,
    pub source: PathBuf,
    pub host: String,
    pub build: String,
    pub handle: Option<JoinHandle<std::io::Result<RunEnd>>>,
}

/// Fast housekeeping, carriers from the test.
pub fn quick_settings(carriers: Carriers) -> DaemonSettings {
    DaemonSettings {
        housekeeping: Duration::from_millis(20),
        heartbeat: Duration::from_millis(100),
        carriers,
        own_working_directory: false,
        ..DaemonSettings::default()
    }
}

pub const BUILD: &str = "test-build";
pub const HOST: &str = "test-host";

/// The daemon location for `dir`.
pub fn location_in(dir: &Path) -> Location {
    endpoint::locate(
        &DaemonDirectory {
            dir: dir.to_path_buf(),
            repo_local: false,
        },
        HOST,
        BUILD,
    )
    .unwrap()
}

impl TestDaemon {
    /// Starts a daemon in `scratch/daemon` and waits until it serves.
    pub fn start(scratch: &Scratch, settings: DaemonSettings, core: CoreSettings) -> TestDaemon {
        let daemon = TestDaemon::spawn(scratch, settings, core);
        let location = daemon.location.clone();
        eventually("the daemon serves", || {
            endpoint::StatusFile::read(&location).is_some()
                && endpoint::is_live(&location, Carriers::BOTH)
        });
        daemon
    }

    /// Starts a daemon in `scratch/daemon` without waiting.
    pub fn spawn(scratch: &Scratch, settings: DaemonSettings, core: CoreSettings) -> TestDaemon {
        let dir = scratch.path.join("daemon");
        let location = location_in(&dir);
        let source = scratch.path.join("source.exe");
        if !source.exists() {
            std::fs::write(&source, b"the source executable").unwrap();
        }
        let core = Arc::new(Core::new(core, Arc::new(Playback)));
        let handle = {
            let (location, core, source) = (location.clone(), Arc::clone(&core), source.clone());
            std::thread::spawn(move || {
                let identity = Identity {
                    build: BUILD.to_string(),
                    source,
                };
                lifecycle::run(&location, &identity, core, &settings, &|_| {})
            })
        };
        TestDaemon {
            location,
            core,
            source,
            host: HOST.to_string(),
            build: BUILD.to_string(),
            handle: Some(handle),
        }
    }

    /// Waits for the daemon's thread to end.
    pub fn join(&mut self) -> RunEnd {
        self.handle.take().unwrap().join().unwrap().unwrap()
    }

    /// The control commands' view of this daemon.
    pub fn target(&self, carriers: Carriers) -> crate::control::Target {
        crate::control::Target {
            directory: DaemonDirectory {
                dir: self.location.dir.clone(),
                repo_local: false,
            },
            host: self.host.clone(),
            build: self.build.clone(),
            carriers,
        }
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = endpoint::request_stop(&self.location, true);
            let _ = handle.join();
        }
    }
}

/// A hand-written client: one connection, one request.
pub struct Client {
    pub stream: Stream,
}

/// Only `AF_UNIX`, only TCP.
pub const UNIX: Carriers = Carriers {
    unix: true,
    tcp: false,
};
pub const TCP: Carriers = Carriers {
    unix: false,
    tcp: true,
};

impl Client {
    /// Connects to `location` over `carriers` and sends `request` (with the token over TCP).
    pub fn open(location: &Location, carriers: Carriers, request: ClientRequest) -> Client {
        let connection = endpoint::connect(location, carriers, CONNECT_LIMIT * 20).unwrap();
        connection
            .stream
            .send(&Opening {
                token: connection.token,
                request,
            })
            .unwrap();
        Client {
            stream: connection.stream,
        }
    }

    /// A `run` of `argv` from `cwd`.
    pub fn run(location: &Location, carriers: Carriers, argv: &[&str], cwd: &Path) -> Client {
        Client::open(
            location,
            carriers,
            ClientRequest::Run(RunRequest {
                argv: argv.iter().map(|word| word.to_string()).collect(),
                cwd: cwd.to_path_buf(),
                env: EnvVars::new(),
            }),
        )
    }

    /// The next frame (within 30 s).
    pub fn frame(&self) -> DaemonFrame {
        self.stream
            .receive::<DaemonFrame>(Some(Duration::from_secs(30)))
            .unwrap()
            .expect("a frame")
    }

    /// Reads `accepted`, confirms it, and returns the job id and whether it was joined.
    pub fn accept(&self) -> (u64, bool) {
        match self.frame() {
            DaemonFrame::Accepted { job, joined } => {
                self.stream.send(&ClientFrame::Ok).unwrap();
                (job, joined)
            }
            other => panic!("not accepted: {other:?}"),
        }
    }

    /// Frames up to and including the final one; then the daemon closes the connection.
    pub fn rest(&self) -> Vec<DaemonFrame> {
        let mut frames = Vec::new();
        loop {
            let frame = self.frame();
            let last = frame.is_final();
            frames.push(frame);
            if last {
                break;
            }
        }
        frames
    }

    /// The final frame.
    pub fn last(&self) -> DaemonFrame {
        self.rest().pop().unwrap()
    }

    pub fn send(&self, frame: ClientFrame) {
        self.stream.send(&frame).unwrap();
    }
}

/// The text of every `stderr` frame, in order.
pub fn stderr_of(frames: &[DaemonFrame]) -> String {
    frames
        .iter()
        .filter_map(|frame| match frame {
            DaemonFrame::Stderr { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}
