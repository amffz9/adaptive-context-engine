//! `ace daemon run` as a process, driven by a hand-written client over `AF_UNIX` and over
//! loopback TCP and by `ace daemon status|stop|jobs|cancel`: commands answer what one-shot
//! prints, a daemon killed hard leaves files the next one replaces, a second daemon gives up,
//! `stop` waits for a bulk build and `stop --now` discards it, `cancel` ends a job, a replaced
//! executable ends the daemon, and the embedding worker never outlives it.

mod support;

use ace_daemon::endpoint::{self, Carriers, DaemonDirectory, Location};
use ace_daemon::protocol::{ClientFrame, ClientRequest, DaemonFrame, Opening, Report, RunRequest};
use ace_engine::commands::EnvVars;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{Scratch, hold_writer_lock};

const UNIX: Carriers = Carriers {
    unix: true,
    tcp: false,
};
const TCP: Carriers = Carriers {
    unix: false,
    tcp: true,
};

fn scratch(name: &str) -> Scratch {
    Scratch::with_files(
        name,
        &[
            (
                "a.ts",
                "/** Opens the store. */\nexport function alpha(x: number) { return beta(x) + 1; }\n\
                 export class Store {\n  open() { return alpha(1); }\n}\n",
            ),
            (
                "b.ts",
                "import { alpha } from \"./a\";\nexport function beta(y: number) { return y * 2; }\n\
                 // the vector matrix is decoded once\nexport const gamma = alpha(3);\n",
            ),
        ],
    )
}

/// Polls `check` every 20 ms for up to 30 s.
fn eventually(what: &str, check: impl Fn() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The environment every process of a test runs with (and a client sends).
fn test_vars(scratch: &Scratch) -> Vec<(String, String)> {
    vec![
        (
            "ACE_INDEX_DIR".into(),
            scratch.index.to_string_lossy().into_owned(),
        ),
        (
            "ACE_DAEMON_DIR".into(),
            scratch.base.join("daemon").to_string_lossy().into_owned(),
        ),
        ("ACE_EMBEDDER".into(), "fake".into()),
        ("GIT_EDITOR".into(), "true".into()),
    ]
}

/// `ace <args>` from the scratch base with the test's environment and `extra`.
fn ace(scratch: &Scratch, args: &[&str], extra: &[(&str, &str)]) -> support::Out {
    ace_with(env!("CARGO_BIN_EXE_ace"), scratch, args, extra)
}

fn ace_with(exe: &str, scratch: &Scratch, args: &[&str], extra: &[(&str, &str)]) -> support::Out {
    let mut command = Command::new(exe);
    command
        .args(args)
        .current_dir(&scratch.base)
        .env_remove("ACE_ROOT")
        .env_remove("ACE_NO_DAEMON")
        .env_remove("ACE_DAEMON_CARRIER")
        .env_remove("ACE_PROGRESS_INTERVAL_MS");
    for (key, value) in test_vars(scratch) {
        command.env(key, value);
    }
    for (key, value) in extra {
        command.env(key, value);
    }
    let output = command.output().expect("runs ace");
    support::Out {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// A running `ace daemon run` and its stderr lines.
struct Daemon {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
    location: Location,
}

impl Daemon {
    fn start(scratch: &Scratch, extra: &[(&str, &str)]) -> Daemon {
        Daemon::start_from(env!("CARGO_BIN_EXE_ace"), scratch, extra)
    }

    /// Starts `<exe> daemon run` and waits until it serves.
    fn start_from(exe: &str, scratch: &Scratch, extra: &[(&str, &str)]) -> Daemon {
        let daemon = Daemon::spawn(exe, scratch, extra);
        let started = Instant::now();
        while !daemon.said("serving in") {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "never served: {:?}",
                daemon.lines()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        daemon
    }

    fn spawn(exe: &str, scratch: &Scratch, extra: &[(&str, &str)]) -> Daemon {
        let mut command = Command::new(exe);
        command
            .args(["daemon", "run"])
            .current_dir(&scratch.base)
            .env_remove("ACE_ROOT")
            .env_remove("ACE_NO_DAEMON")
            .env_remove("ACE_DAEMON_CARRIER")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (key, value) in test_vars(scratch) {
            command.env(key, value);
        }
        for (key, value) in extra {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("runs ace daemon run");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let pipe = child.stderr.take().expect("stderr");
        {
            let lines = Arc::clone(&lines);
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines() {
                    let Ok(line) = line else { break };
                    lines.lock().expect("lines").push(line);
                }
            });
        }
        Daemon {
            child,
            lines,
            location: location_for(exe, scratch),
        }
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("lines").clone()
    }

    fn said(&self, text: &str) -> bool {
        self.lines().iter().any(|line| line.contains(text))
    }

    /// Waits for the process to end; its exit code.
    fn wait(&mut self) -> Option<i32> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status.code();
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "the daemon never exited: {:?}",
                self.lines()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Where the daemon of the executable `exe` lives for this test.
fn location_for(exe: &str, scratch: &Scratch) -> Location {
    let vars = ace_engine::commands::process_vars();
    endpoint::locate(
        &DaemonDirectory {
            dir: scratch.base.join("daemon"),
            repo_local: false,
        },
        &endpoint::host_name(&vars),
        &endpoint::build_id(Path::new(exe)).expect("build id"),
    )
    .expect("daemon directory")
}

/// A hand-written client: one connection, one request.
struct Client {
    stream: ace_daemon::transport::Stream,
}

impl Client {
    fn open(location: &Location, carriers: Carriers, request: ClientRequest) -> Client {
        let connection =
            endpoint::connect(location, carriers, Duration::from_secs(2)).expect("connects");
        connection
            .stream
            .send(&Opening {
                token: connection.token,
                request,
            })
            .expect("sends");
        Client {
            stream: connection.stream,
        }
    }

    /// `ace <argv>` run by the daemon as if from the scratch base with the test's environment.
    fn run(scratch: &Scratch, location: &Location, carriers: Carriers, argv: &[&str]) -> Client {
        let mut env: EnvVars = ace_engine::commands::process_vars();
        env.remove("ACE_ROOT");
        env.remove("ACE_PROGRESS_INTERVAL_MS");
        env.extend(test_vars(scratch));
        Client::open(
            location,
            carriers,
            ClientRequest::Run(RunRequest {
                argv: argv.iter().map(|word| word.to_string()).collect(),
                cwd: scratch.base.clone(),
                env,
            }),
        )
    }

    fn frame(&self) -> DaemonFrame {
        self.stream
            .receive::<DaemonFrame>(Some(Duration::from_secs(60)))
            .expect("a frame")
            .expect("not closed")
    }

    fn accept(&self) -> u64 {
        match self.frame() {
            DaemonFrame::Accepted { job, .. } => {
                self.stream.send(&ClientFrame::Ok).expect("ok");
                job
            }
            other => panic!("not accepted: {other:?}"),
        }
    }

    /// stdout, stderr and exit code from the frames up to the final one (which must be an
    /// outcome).
    fn outcome(&self) -> (String, String, i32) {
        let (mut stdout, mut stderr) = (String::new(), String::new());
        loop {
            match self.frame() {
                DaemonFrame::Stderr { text } => stderr.push_str(&text),
                DaemonFrame::Stdout { text, .. } => stdout.push_str(&text),
                DaemonFrame::Outcome {
                    stdout: last, code, ..
                } => {
                    stdout.push_str(&last);
                    return (stdout, stderr, code);
                }
                frame if frame.is_final() => panic!("not an outcome: {frame:?}"),
                _ => {}
            }
        }
    }

    fn last(&self) -> DaemonFrame {
        loop {
            let frame = self.frame();
            if frame.is_final() {
                return frame;
            }
        }
    }
}

/// The index file of the scratch root (indexed once, one-shot).
fn indexed_db(scratch: &Scratch) -> PathBuf {
    indexed_db_of(scratch, &scratch.root.to_string_lossy())
}

/// The index file of `root` (indexed once, one-shot): the index directory it added.
fn indexed_db_of(scratch: &Scratch, root: &str) -> PathBuf {
    let entries = || -> Vec<PathBuf> {
        std::fs::read_dir(&scratch.index)
            .map(|dir| dir.map(|entry| entry.expect("entry").path()).collect())
            .unwrap_or_default()
    };
    let before = entries();
    let out = ace(
        scratch,
        &["stats", "--quiet", "--root", root],
        &[("ACE_NO_DAEMON", "1")],
    );
    assert_eq!(out.code, Some(0), "{}", out.both());
    let added = entries()
        .into_iter()
        .find(|path| !before.contains(path))
        .expect("a new index");
    added.join("ace.db")
}

/// Every lookup through the daemon, over each carrier, prints what one-shot prints.
#[test]
fn lookups_through_the_daemon_print_what_one_shot_prints() {
    let scratch = scratch("daemon-parity");
    let root = scratch.root.to_string_lossy().into_owned();
    let daemon = Daemon::start(&scratch, &[]);
    for carriers in [UNIX, TCP] {
        for args in [
            &["search", "alpha"][..],
            &["refs", "alpha"],
            &["grep", "matrix"],
            &["locate", "b.ts"],
            &["inspect", "a.ts", "--level", "L2", "--symbol", "alpha"],
            &["inspect", "b.ts", "a.ts", "missing.ts", "--level", "L0"],
            &["inspect", "b.ts", "a.ts", "--json"],
            &["grep", "alpha", "--count"],
            &["grep", "alpha", "--compact", "-C", "1"],
            &["query", "open the store", "--no-embed"],
            &["search", "alpha", "--json"],
            &["search", "nothing-like-this"],
        ] {
            let mut argv = args.to_vec();
            argv.extend(["--quiet", "--root", &root]);
            let one_shot = ace(&scratch, &argv, &[("ACE_NO_DAEMON", "1")]);
            let client = Client::run(&scratch, &daemon.location, carriers, &argv);
            client.accept();
            let (stdout, stderr, code) = client.outcome();
            assert_eq!(stdout, one_shot.stdout, "{args:?}");
            assert_eq!(stderr, one_shot.stderr, "{args:?}");
            assert_eq!(Some(code), one_shot.code, "{args:?}");
        }
    }
    let status = ace(&scratch, &["daemon", "status"], &[]);
    assert_eq!(status.code, Some(0));
    assert!(
        status.stdout.contains("served: lookup done 24"),
        "{}",
        status.stdout
    );
}

/// Endpoint and Lifecycle: a daemon killed hard is not live though its socket file stays; the
/// next daemon replaces its socket, status and stop files and serves.
#[test]
fn a_daemon_killed_hard_leaves_files_the_next_one_replaces() {
    let scratch = scratch("daemon-killed");
    let mut first = Daemon::start(&scratch, &[]);
    let location = first.location.clone();
    first.child.kill().expect("kills");
    first.wait();
    assert!(location.file("sock").exists(), "the socket file survives");
    assert!(!endpoint::is_live(&location, Carriers::BOTH));
    let old_pid = endpoint::StatusFile::read(&location)
        .expect("stale status")
        .pid;
    endpoint::request_stop(&location, false).expect("stop file");
    std::thread::sleep(Duration::from_millis(50));
    let second = Daemon::start(&scratch, &[]);
    assert!(
        !location.file("stop").exists(),
        "the old stop file is removed"
    );
    let status = endpoint::StatusFile::read(&location).expect("status");
    assert_eq!(status.pid, second.child.id());
    assert_ne!(status.pid, old_pid);
    std::thread::sleep(Duration::from_millis(1200));
    for carriers in [UNIX, TCP] {
        let client = Client::open(&location, carriers, ClientRequest::Status);
        assert!(matches!(
            client.frame(),
            DaemonFrame::Report(Report::Status(_))
        ));
    }
}

/// Lifecycle: a second `ace daemon run` for the name exits 0 after 2 s; the first serves on.
#[test]
fn a_second_daemon_run_exits_0_after_two_seconds() {
    let scratch = scratch("daemon-second");
    let first = Daemon::start(&scratch, &[]);
    let started = Instant::now();
    let mut second = Daemon::spawn(env!("CARGO_BIN_EXE_ace"), &scratch, &[]);
    assert_eq!(second.wait(), Some(0));
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
    assert!(second.said("already running"), "{:?}", second.lines());
    assert!(endpoint::is_live(&first.location, Carriers::BOTH));
}

/// `ace daemon stop` waits for a bulk build and names it; the build completes and answers.
#[test]
fn stop_waits_for_a_bulk_build() {
    let scratch = scratch("daemon-stop");
    let root = scratch.root.to_string_lossy().into_owned();
    let db = indexed_db(&scratch);
    let mut daemon = Daemon::start(&scratch, &[]);
    let held = hold_writer_lock(&db);
    let client = Client::run(
        &scratch,
        &daemon.location,
        UNIX,
        &["reindex", "--root", &root],
    );
    let job = client.accept();
    let stopping = {
        let exe = env!("CARGO_BIN_EXE_ace");
        let mut command = Command::new(exe);
        command
            .args(["daemon", "stop"])
            .current_dir(&scratch.base)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in test_vars(&scratch) {
            command.env(key, value);
        }
        command.spawn().expect("runs ace daemon stop")
    };
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        endpoint::lock_held(&daemon.location),
        "the daemon waits for the build"
    );
    drop(held);
    let (stdout, _, code) = client.outcome();
    assert_eq!(code, 0, "{stdout}");
    let stopped = stopping.wait_with_output().expect("stop ends");
    let said = String::from_utf8_lossy(&stopped.stderr).into_owned();
    assert_eq!(
        String::from_utf8_lossy(&stopped.stdout),
        "stopped 1 daemon\n"
    );
    assert!(
        said.contains(&format!(
            "to finish its bulk build: ace reindex --root {root} (job {job}"
        )) && said.contains("\"ace daemon stop --now\" discards it"),
        "{said}"
    );
    assert_eq!(daemon.wait(), Some(0));
    assert!(daemon.said("exiting (stop)"), "{:?}", daemon.lines());
}

/// `ace daemon stop --now` discards a bulk build; `jobs` lists the waiting job and `cancel` ends
/// another.
#[test]
fn jobs_cancel_and_stop_now_from_the_command_line() {
    let scratch = scratch("daemon-now");
    let root = scratch.root.to_string_lossy().into_owned();
    let db = indexed_db(&scratch);
    let mut daemon = Daemon::start(&scratch, &[]);
    let _held = hold_writer_lock(&db);
    let build = Client::run(
        &scratch,
        &daemon.location,
        TCP,
        &["reindex", "--root", &root],
    );
    let job = build.accept();
    eventually("the rebuild waits for the lock", || {
        ace(&scratch, &["daemon", "jobs"], &[])
            .stdout
            .contains("waiting")
    });
    let jobs = ace(&scratch, &["daemon", "jobs"], &[]);
    let row = jobs.stdout.lines().nth(1).unwrap_or_default().to_string();
    assert!(
        row.starts_with(&job.to_string())
            && row.contains("waiting  for another process (pid 4242, ace reindex)  1")
            && row.ends_with(&format!("ace reindex --root {root}")),
        "{}",
        jobs.stdout
    );
    let json = ace(&scratch, &["daemon", "jobs", "--json"], &[]).json();
    assert_eq!(json[0]["id"], job);
    assert_eq!(json[0]["bulk"], true);

    // A second repository's rebuild, also waiting for its lock, cancelled from the command line.
    let other = scratch_root_beside(&scratch);
    let _other_held = hold_writer_lock(&indexed_db_of(&scratch, &other));
    let rebuild = Client::run(
        &scratch,
        &daemon.location,
        UNIX,
        &["reindex", "--root", &other],
    );
    let other_job = rebuild.accept();
    let all = ace(&scratch, &["daemon", "jobs", "--all"], &[]);
    assert_eq!(all.stdout.lines().count(), 3, "{}", all.stdout);
    let cancelled = ace(&scratch, &["daemon", "cancel", &other_job.to_string()], &[]);
    assert_eq!(cancelled.stdout, format!("cancelled job {other_job}\n"));
    assert_eq!(cancelled.code, Some(0));
    assert_eq!(
        rebuild.last(),
        DaemonFrame::Cancelled {
            job: other_job,
            by: "ace daemon cancel".into()
        }
    );
    let missing = ace(&scratch, &["daemon", "cancel", "999"], &[]);
    assert_eq!(
        (missing.stdout.as_str(), missing.code),
        ("no running job 999\n", Some(1))
    );

    let started = Instant::now();
    let stopped = ace(&scratch, &["daemon", "stop", "--now"], &[]);
    assert_eq!(stopped.stdout, "stopped 1 daemon\n", "{}", stopped.both());
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        build.last(),
        DaemonFrame::Cancelled {
            job,
            by: "ace daemon stop".into()
        }
    );
    assert_eq!(daemon.wait(), Some(0));
    let status = ace(&scratch, &["daemon", "status"], &[]);
    assert!(
        status.stdout.starts_with("no daemon running\n"),
        "{}",
        status.stdout
    );
}

/// A second project root beside the scratch root, with a few files.
fn scratch_root_beside(scratch: &Scratch) -> String {
    let other = scratch.base.join("other");
    std::fs::create_dir_all(&other).expect("mkdir");
    for index in 0..200 {
        std::fs::write(
            other.join(format!("f{index}.ts")),
            format!("export function f{index}() {{ return {index}; }}\n"),
        )
        .expect("write");
    }
    other.to_string_lossy().into_owned()
}

/// While the daemon holds an index, a one-shot `cache clear` deletes nothing and names it.
#[test]
fn a_one_shot_cache_clear_refuses_while_the_daemon_holds_the_index() {
    let scratch = scratch("daemon-in-use");
    let root = scratch.root.to_string_lossy().into_owned();
    let daemon = Daemon::start(&scratch, &[]);
    let client = Client::run(
        &scratch,
        &daemon.location,
        UNIX,
        &["search", "alpha", "--quiet", "--root", &root],
    );
    client.accept();
    assert_eq!(client.outcome().2, 0);
    let out = ace(
        &scratch,
        &["cache", "clear", "--root", &root],
        &[("ACE_NO_DAEMON", "1")],
    );
    assert_eq!(out.code, Some(1), "{}", out.both());
    assert!(
        out.both()
            .contains(&format!("(ace daemon, pid {})", daemon.child.id())),
        "{}",
        out.both()
    );
}

/// Lifecycle: the source executable renamed away (the way a rebuild replaces it on Windows) ends
/// the daemon, which records why.
#[test]
fn a_replaced_executable_ends_the_daemon() {
    let scratch = scratch("daemon-replaced");
    let bin = scratch.base.join("bin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    let copy = bin.join(format!("ace{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_ace"), &copy).expect("copies ace");
    let copy_text = copy.to_string_lossy().into_owned();
    let mut daemon = Daemon::start_from(&copy_text, &scratch, &[]);
    let started = Instant::now();
    std::fs::rename(&copy, bin.join("ace-old")).expect("a running executable can be renamed");
    assert_eq!(daemon.wait(), Some(0));
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(
        endpoint::ExitRecord::read(&daemon.location)
            .expect("exit record")
            .cause,
        "replaced"
    );
}

/// The embedding worker a daemon started exits once the daemon is killed hard.
#[test]
fn the_worker_exits_when_its_daemon_is_killed() {
    let scratch = scratch("daemon-worker");
    let root = scratch.root.to_string_lossy().into_owned();
    let embedded = ace(
        &scratch,
        &["embed", "--quiet", "--root", &root],
        &[("ACE_NO_DAEMON", "1")],
    );
    assert_eq!(embedded.code, Some(0), "{}", embedded.both());
    let mut daemon = Daemon::start(&scratch, &[("ACE_DAEMON_TRACE", "1")]);
    let argv = ["query", "open the store", "--quiet", "--root", &root];
    let one_shot = ace(&scratch, &argv, &[("ACE_NO_DAEMON", "1")]);
    let client = Client::run(&scratch, &daemon.location, UNIX, &argv);
    client.accept();
    assert_eq!(client.outcome().0, one_shot.stdout);
    let worker: u32 = daemon
        .lines()
        .iter()
        .find_map(|line| {
            line.strip_prefix("[ace] worker: started (pid ")
                .and_then(|rest| rest.trim_end_matches(')').parse().ok())
        })
        .expect("the worker's start line");
    assert!(alive(worker));
    daemon.child.kill().expect("kills");
    daemon.wait();
    eventually("the worker exits", || !alive(worker));
}

/// Whether process `pid` runs.
fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(Stdio::null())
            .status()
            .expect("kill runs")
            .success()
    }
}

/// A daemon that offers only loopback TCP (`ACE_DAEMON_CARRIER=tcp`): clients that try
/// `AF_UNIX` first fall back to it; `status` shows it.
#[test]
fn a_tcp_only_daemon_is_reached_by_falling_back() {
    let scratch = scratch("daemon-tcp");
    let root = scratch.root.to_string_lossy().into_owned();
    let daemon = Daemon::start(&scratch, &[("ACE_DAEMON_CARRIER", "tcp")]);
    assert!(!daemon.location.file("sock").exists());
    let argv = ["search", "beta", "--quiet", "--root", &root];
    let client = Client::run(&scratch, &daemon.location, Carriers::BOTH, &argv);
    client.accept();
    let one_shot = ace(&scratch, &argv, &[("ACE_NO_DAEMON", "1")]);
    assert_eq!(client.outcome().0, one_shot.stdout);
    let status = ace(&scratch, &["daemon", "status"], &[]);
    assert!(
        status.stdout.contains("carriers: tcp 127.0.0.1:"),
        "{}",
        status.stdout
    );
}

#[test]
fn the_daemon_commands_without_a_daemon_and_their_usage() {
    let scratch = scratch("daemon-none");
    let status = ace(&scratch, &["daemon", "status"], &[]);
    assert_eq!(
        (status.stdout.as_str(), status.code),
        ("no daemon running\n", Some(0))
    );
    let json = ace(&scratch, &["daemon", "status", "--json"], &[]).json();
    assert_eq!(json["daemons"], serde_json::json!([]));
    for args in [&["daemon", "jobs"][..], &["daemon", "stop"]] {
        let out = ace(&scratch, args, &[]);
        assert_eq!(
            (out.stdout.as_str(), out.code),
            ("no daemon running\n", Some(0)),
            "{args:?}"
        );
    }
    assert!(!scratch.base.join("daemon").exists(), "nothing was created");
    let help = ace(&scratch, &["daemon", "--help"], &[]);
    assert_eq!(help.code, Some(0));
    assert!(
        help.stdout
            .starts_with("ace daemon\n\nace daemon status [--json]\n"),
        "{}",
        help.stdout
    );
    let bogus = ace(&scratch, &["daemon", "bogus"], &[]);
    assert_eq!(bogus.code, Some(2));
    assert!(
        bogus.stdout.starts_with("Unknown daemon command: bogus\n"),
        "{}",
        bogus.stdout
    );
}

/// Watcher (stage 3): `inspect` of a C-family file brings the whole index up to date first (the
/// macro pass); through the daemon that refresh asks the watch too, so it does not walk, and an
/// edit to the file is still seen.
#[test]
fn inspect_of_a_c_file_asks_the_watch() {
    let scratch = Scratch::new("daemon-watch-inspect");
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&scratch.root)
        .status()
        .expect("runs git");
    assert!(git.success());
    for index in 0..1000 {
        scratch.write(
            &format!("src/f{index}.ts"),
            &format!(
                "export function f{index}() {{ return {index}; }}
"
            ),
        );
    }
    scratch.write(
        "src/audio.cpp",
        "int play_sound(void) { return 1; }
",
    );
    let root = scratch.root.to_string_lossy().into_owned();
    let _daemon = Daemon::start(&scratch, &[]);
    let through_daemon = [("ACE_DAEMON", "1"), ("ACE_TRACE_STAGES", "1")];
    // The cold walk starts the watch; the next refresh is the watch's first walk.
    for _ in 0..2 {
        let walked = ace(
            &scratch,
            &["search", "f1", "--root", &root],
            &through_daemon,
        );
        assert_eq!(walked.code, Some(0), "{}{}", walked.stdout, walked.stderr);
    }
    let vouched = cfg!(any(windows, target_os = "linux"));
    let inspect = ["inspect", "src/audio.cpp", "--root", &root];
    let unchanged = ace(&scratch, &inspect, &through_daemon);
    assert_eq!(
        unchanged.code,
        Some(0),
        "{}{}",
        unchanged.stdout,
        unchanged.stderr
    );
    assert!(
        unchanged.stdout.contains("play_sound"),
        "{}",
        unchanged.stdout
    );
    assert_eq!(
        unchanged.stderr.contains("\"walked\":false"),
        vouched,
        "{}",
        unchanged.stderr
    );
    scratch.write(
        "src/audio.cpp",
        "int stop_sound(void) { return 0; }
",
    );
    let edited = ace(&scratch, &inspect, &through_daemon);
    assert!(edited.stdout.contains("stop_sound"), "{}", edited.stdout);
    assert_eq!(
        edited.stderr.contains("\"walked\":false"),
        vouched,
        "{}",
        edited.stderr
    );
}

/// Watcher (stage 3, section 12): an edit made immediately before a command through the daemon
/// is always seen, and the command lists the tree from the index's rows instead of walking it
/// (the trace says `"walked":false`). `ACE_TEST_WATCH_RUNS` runs (30 by default; 1,000 by hand).
#[test]
fn an_edit_made_just_before_a_command_is_always_seen() {
    let scratch = Scratch::new("daemon-watch");
    // A Git work tree (the marker's place on Windows) of 1,000 files (the least the watcher
    // vouches for).
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&scratch.root)
        .status()
        .expect("runs git");
    assert!(git.success());
    for index in 0..1000 {
        scratch.write(
            &format!("src/f{index}.ts"),
            &format!("export function f{index}() {{ return {index}; }}\n"),
        );
    }
    let root = scratch.root.to_string_lossy().into_owned();
    let _daemon = Daemon::start(&scratch, &[]);
    let through_daemon = [("ACE_DAEMON", "1"), ("ACE_TRACE_STAGES", "1")];
    let cold = ace(
        &scratch,
        &["search", "f1", "--root", &root],
        &through_daemon,
    );
    assert_eq!(cold.code, Some(0), "{}", cold.stderr);
    assert!(cold.stderr.contains("\"walked\":true"), "{}", cold.stderr);
    // The cold walk found 1,000 files and started the watch; the next refresh walks once more,
    // as the watch's first walk.
    let first = ace(
        &scratch,
        &["search", "f1", "--root", &root],
        &through_daemon,
    );
    assert!(first.stderr.contains("\"walked\":true"), "{}", first.stderr);
    let unchanged = ace(
        &scratch,
        &["search", "f1", "--root", &root],
        &through_daemon,
    );
    let vouched = cfg!(any(windows, target_os = "linux"));
    assert_eq!(
        unchanged.stderr.contains("\"walked\":false"),
        vouched,
        "{}",
        unchanged.stderr
    );
    let runs: usize = ace_engine::commands::process_vars()
        .get("ACE_TEST_WATCH_RUNS")
        .and_then(|value| value.parse().ok())
        .unwrap_or(30);
    for run in 0..runs {
        scratch.write(
            "src/f0.ts",
            &format!("export function edited{run}() {{ return {run}; }}\n"),
        );
        let name = format!("edited{run}");
        let out = ace(
            &scratch,
            &["search", &name, "--root", &root],
            &through_daemon,
        );
        assert!(out.stdout.contains(&name), "run {run}: {}", out.stdout);
        assert!(
            out.stderr.contains("indexed 1 files"),
            "run {run}: {}",
            out.stderr
        );
        assert_eq!(
            out.stderr.contains("\"walked\":false"),
            vouched,
            "run {run}: {}",
            out.stderr
        );
    }
}
