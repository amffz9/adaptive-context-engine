//! The fall-back suite: a fake daemon written here takes the real binary's endpoint (it holds the
//! lock and binds the socket with the crate's transport) and plays each failure a client can
//! meet. For each, the command's stdout, stderr and exit code equal the one-shot run's, it ends
//! within the documented bound (the silence limit, here shortened by `ACE_DAEMON_SILENCE_MS`,
//! plus the one-shot run), the miss is recorded in `<name>.misses` under its kind, and nothing
//! started a daemon.

#![expect(
    clippy::disallowed_methods,
    reason = "the test names the machine the way the client does, from its environment"
)]

mod support;

use ace_daemon::endpoint::{self, Claim, DaemonDirectory, Location, Misses};
use ace_daemon::protocol::{ClientFrame, DaemonFrame, Opening, Reason};
use ace_daemon::transport::{self, Listener, Stream};
use ace_engine::commands::EnvVars;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use support::Scratch;

/// The silence limit the clients here run with.
const SILENCE: Duration = Duration::from_millis(400);
/// What a run may take beyond the silence it waits out and the one-shot run it falls back to:
/// process start-up and a loaded test machine.
const SLACK: Duration = Duration::from_millis(2500);

/// One fake daemon: the endpoint of this build for `dir`, its lock and its socket.
struct Fake {
    location: Location,
    _claim: Claim,
}

impl Fake {
    /// Holds the lock of the endpoint the binary's clients use in `dir`.
    fn claim(dir: &Path) -> Fake {
        let build = endpoint::build_id(Path::new(env!("CARGO_BIN_EXE_ace"))).expect("build id");
        let mut vars = EnvVars::new();
        if let Ok(computer) = std::env::var("COMPUTERNAME") {
            vars.insert("COMPUTERNAME".to_string(), computer);
        }
        let host = endpoint::host_name(&vars);
        let directory = DaemonDirectory {
            dir: dir.to_path_buf(),
            repo_local: false,
        };
        let location = endpoint::locate(&directory, &host, &build).expect("daemon directory");
        let claim = endpoint::claim(&location, Duration::ZERO)
            .expect("lock")
            .expect("nobody else holds it");
        Fake {
            location,
            _claim: claim,
        }
    }

    fn listen(&self) -> Listener {
        transport::listen_unix(&self.location.dir, &self.location.file_name("sock"))
            .expect("binds the socket")
    }

    /// Plays `play` on each of `connections` connections, in turn, on another thread.
    fn serve(
        &self,
        connections: usize,
        play: impl Fn(&Stream) + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let listener = self.listen();
        std::thread::spawn(move || {
            for _ in 0..connections {
                let stream = listener.accept().expect("accepts");
                play(&stream);
            }
        })
    }

    fn misses(&self) -> Option<Misses> {
        Misses::read(&self.location)
    }

    /// No daemon wrote a status file: nothing was started.
    fn assert_nothing_started(&self) {
        assert!(
            !self.location.file("json").exists(),
            "a daemon was started in {}",
            self.location.dir.display()
        );
        let statuses: Vec<_> = std::fs::read_dir(&self.location.dir)
            .expect("daemon directory")
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .collect();
        assert!(statuses.is_empty(), "status files: {statuses:?}");
    }
}

/// Reads the opening.
fn opening(stream: &Stream) -> Opening {
    stream
        .receive(Some(Duration::from_secs(5)))
        .expect("an opening")
        .expect("not closed")
}

/// Reads the opening, accepts it as job `job` and reads the client's `ok`.
fn accept(stream: &Stream, job: u64) {
    let _ = opening(stream);
    stream
        .send(&DaemonFrame::Accepted { job, joined: false })
        .expect("accepted");
    let ok: Option<ClientFrame> = stream.receive(Some(Duration::from_secs(5))).expect("ok");
    assert_eq!(ok, Some(ClientFrame::Ok));
}

/// Waits until the client leaves.
fn until_closed(stream: &Stream) {
    let _ = stream.receive::<ClientFrame>(Some(Duration::from_secs(30)));
}

/// What one run printed, and how long it took.
#[derive(Debug)]
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    took: Duration,
}

impl Run {
    /// The output with the build time masked.
    fn printed(&self) -> (Option<i32>, String, String) {
        (self.code, mask_ms(&self.stdout), mask_ms(&self.stderr))
    }
}

/// `in 12ms` becomes `in <t>ms`.
fn mask_ms(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(" in ") {
        out.push_str(&rest[..at + 4]);
        rest = &rest[at + 4..];
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 && rest[digits..].starts_with("ms") {
            out.push_str("<t>");
            rest = &rest[digits..];
        }
    }
    out.push_str(rest);
    out
}

/// A scratch project with an index already built, and a daemon directory beside it.
struct Project {
    scratch: Scratch,
    daemon_dir: std::path::PathBuf,
}

impl Project {
    fn new(name: &str) -> Project {
        let scratch = Scratch::with_files(
            name,
            &[
                ("a.ts", "export function alpha() {}\n"),
                ("b.ts", "export const beta = alpha();\n"),
            ],
        );
        let daemon_dir = scratch.base.join("daemon");
        std::fs::create_dir_all(&daemon_dir).expect("daemon directory");
        let project = Project {
            scratch,
            daemon_dir,
        };
        let warm = project.one_shot(&["search", "alpha"]);
        assert_eq!(warm.code, Some(0), "{warm:?}");
        project
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .args(args)
            .current_dir(&self.scratch.root)
            .env("ACE_INDEX_DIR", &self.scratch.index)
            .env("ACE_DAEMON_DIR", &self.daemon_dir)
            .env("ACE_DAEMON_SILENCE_MS", SILENCE.as_millis().to_string())
            .env_remove("ACE_ROOT")
            .env_remove("ACE_DAEMON")
            .env_remove("ACE_DAEMON_TRACE")
            .env_remove("ACE_DAEMON_CARRIER")
            .env_remove("ACE_PROGRESS_INTERVAL_MS")
            .env_remove("ACE_TRACE_STAGES");
        command
    }

    fn run(mut command: Command) -> Run {
        let started = Instant::now();
        let output = command.output().expect("runs ace");
        Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            took: started.elapsed(),
        }
    }

    fn one_shot(&self, args: &[&str]) -> Run {
        let mut command = self.command(args);
        command.env("ACE_NO_DAEMON", "1");
        Project::run(command)
    }

    fn through_daemon(&self, args: &[&str]) -> Run {
        let mut command = self.command(args);
        command.env_remove("ACE_NO_DAEMON").env("ACE_DAEMON", "1");
        Project::run(command)
    }

    /// Runs `args` one-shot and then with the daemon on (`silences`: the silence limits the
    /// client may wait out): the same output, within the bound, and one miss of `kind`.
    fn falls_back(&self, fake: &Fake, args: &[&str], silences: u32, kind: &str) -> Run {
        let reference = self.one_shot(args);
        let run = self.through_daemon(args);
        assert_eq!(
            run.printed(),
            reference.printed(),
            "{args:?} with the daemon on, against one-shot"
        );
        let bound = SILENCE * silences + reference.took * 2 + SLACK;
        assert!(
            run.took < bound,
            "{args:?} took {:?}, over {bound:?}",
            run.took
        );
        let misses = fake.misses().expect("the miss is recorded");
        assert_eq!(
            misses.counts.values().sum::<u64>(),
            1,
            "one miss: {misses:?}"
        );
        assert_eq!(misses.counts.get(kind), Some(&1), "{misses:?}");
        assert_eq!(
            misses.last.as_ref().map(|last| last.kind.as_str()),
            Some(kind)
        );
        fake.assert_nothing_started();
        run
    }
}

#[test]
fn a_held_lock_with_no_socket_is_unreachable() {
    let project = Project::new("fb-nosocket");
    let fake = Fake::claim(&project.daemon_dir);
    let run = project.falls_back(&fake, &["search", "alpha"], 0, "unreachable");
    assert!(run.stdout.contains("a.ts"), "{run:?}");
}

#[test]
fn a_daemon_that_never_accepts_times_out() {
    let project = Project::new("fb-backlog");
    let fake = Fake::claim(&project.daemon_dir);
    // Bound and listening, never accepting: the connection waits in the backlog.
    let _listener = fake.listen();
    project.falls_back(&fake, &["search", "alpha"], 1, "timed-out");
}

#[test]
fn a_daemon_that_accepts_and_then_is_silent_times_out() {
    let project = Project::new("fb-silent");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(1, |stream| {
        accept(stream, 1);
        until_closed(stream);
    });
    project.falls_back(&fake, &["refs", "alpha"], 1, "timed-out");
    daemon.join().expect("fake daemon");
}

#[test]
fn a_daemon_that_reads_the_request_and_says_nothing_times_out() {
    let project = Project::new("fb-mute");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(1, |stream| {
        let _ = opening(stream);
        until_closed(stream);
    });
    project.falls_back(&fake, &["grep", "alpha"], 1, "timed-out");
    daemon.join().expect("fake daemon");
}

#[test]
fn a_connection_closed_mid_frame_is_a_failure() {
    let project = Project::new("fb-midframe");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(1, |stream| {
        accept(stream, 1);
        // A length of 100 bytes, then 10 of them, then the end.
        let mut bytes = 100u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(b"{\"v\":1,\"ms");
        stream.send_bytes(&bytes).expect("half a frame");
        stream.close();
    });
    project.falls_back(&fake, &["search", "alpha"], 0, "failed(internal)");
    daemon.join().expect("fake daemon");
}

#[test]
fn a_connection_closed_before_the_outcome_is_a_failure() {
    let project = Project::new("fb-closed");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(1, |stream| {
        accept(stream, 1);
        stream
            .send(&DaemonFrame::Stdout {
                part: 0,
                text: "half of the answer".to_string(),
            })
            .expect("a part");
        stream.close();
    });
    project.falls_back(&fake, &["search", "alpha"], 0, "failed(internal)");
    daemon.join().expect("fake daemon");
}

#[test]
fn garbage_from_the_daemon_is_a_failure() {
    let project = Project::new("fb-garbage");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(1, |stream| {
        let _ = opening(stream);
        let body = b"this is not a frame at all";
        let mut bytes = u32::try_from(body.len()).unwrap().to_le_bytes().to_vec();
        bytes.extend_from_slice(body);
        stream.send_bytes(&bytes).expect("garbage");
        until_closed(stream);
    });
    project.falls_back(&fake, &["search", "alpha"], 0, "failed(internal)");
    daemon.join().expect("fake daemon");
}

#[test]
fn an_oversized_length_is_a_failure_and_is_not_read() {
    let project = Project::new("fb-oversized");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(1, |stream| {
        let _ = opening(stream);
        // A 4 GB frame is announced; the client must not wait for it.
        stream.send_bytes(&u32::MAX.to_le_bytes()).expect("length");
        until_closed(stream);
    });
    project.falls_back(&fake, &["search", "alpha"], 0, "failed(internal)");
    daemon.join().expect("fake daemon");
}

#[test]
fn each_failed_reason_runs_the_command_one_shot() {
    for reason in [
        Reason::Busy,
        Reason::Draining,
        Reason::BadRequest,
        Reason::ModelError,
        Reason::Stalled,
        Reason::Internal,
    ] {
        let project = Project::new("fb-failed");
        let fake = Fake::claim(&project.daemon_dir);
        let daemon = fake.serve(1, move |stream| {
            let _ = opening(stream);
            stream
                .send(&DaemonFrame::Failed {
                    reason,
                    detail: format!("the fake says {}", reason.as_str()),
                })
                .expect("failed");
        });
        let kind = format!("failed({})", reason.as_str());
        project.falls_back(&fake, &["search", "alpha"], 0, &kind);
        daemon.join().expect("fake daemon");
    }
}

#[test]
fn a_failure_after_acceptance_runs_the_command_one_shot() {
    let project = Project::new("fb-failed-late");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(1, |stream| {
        accept(stream, 4);
        stream
            .send(&DaemonFrame::Failed {
                reason: Reason::Stalled,
                detail: "job 4 stalled".to_string(),
            })
            .expect("failed");
    });
    project.falls_back(&fake, &["inspect", "a.ts"], 0, "failed(stalled)");
    daemon.join().expect("fake daemon");
}

/// A long command whose daemon goes silent after accepting it reconnects once to join its job;
/// with no daemon left to answer, it runs one-shot.
#[test]
fn a_long_command_whose_daemon_goes_silent_and_away_rejoins_once_then_runs_one_shot() {
    let project = Project::new("fb-long");
    let fake = Fake::claim(&project.daemon_dir);
    let listener = fake.listen();
    let daemon = std::thread::spawn(move || {
        let stream = listener.accept().expect("accepts");
        // The daemon goes away once it has the job: no second connection is accepted.
        drop(listener);
        accept(&stream, 9);
        until_closed(&stream);
    });
    // Counted as the silence it met, with the failed rejoin in the detail.
    project.falls_back(&fake, &["reindex"], 2, "timed-out");
    let last = fake
        .misses()
        .and_then(|misses| misses.last)
        .expect("last miss");
    assert!(last.detail.contains("; rejoining: "), "{last:?}");
    daemon.join().expect("fake daemon");
}

/// With the daemon off, nothing is offered to it and nothing is recorded.
#[test]
fn a_switched_off_client_never_connects() {
    let project = Project::new("fb-off");
    let fake = Fake::claim(&project.daemon_dir);
    let daemon = fake.serve(0, |_| {});
    let reference = project.one_shot(&["search", "alpha"]);
    let mut command = project.command(&["search", "alpha", "--no-daemon"]);
    command.env("ACE_DAEMON", "1");
    let flag = Project::run(command);
    assert_eq!(flag.printed(), reference.printed());
    assert!(fake.misses().is_none(), "Disabled is not recorded");
    daemon.join().expect("fake daemon");
}
