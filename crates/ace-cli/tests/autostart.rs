//! Auto-start (the Launcher), on Unix and on Windows built with Rust 1.101 or newer
//! (`launcher::SUPPORTED`): a client that finds no daemon starts one through the trampoline, from
//! a copy of its executable, and the daemon shares nothing with it.
//!
//! - The pipe test: the client's stdout and stderr are pipes read to end-of-file; the reads end
//!   with the client although the daemon lives on. The daemon has null standard input and
//!   output, `daemon.log` as standard error, a session of its own and its directory as working
//!   directory (checked on Linux); its parent, the trampoline, has exited (checked on Windows).
//! - The tree-kill tests: SIGKILL to the client's process group, to every process in its
//!   session, and the close of its terminal leave the daemon serving; on Windows, so does
//!   `taskkill /T /F` on the task that ran the client.
//! - Replacing the source executable by `cp` (which succeeds: the daemon runs the image) and by
//!   rename ends the daemon within 6 s.
//! - 16 first commands at once: one daemon, one image copy, the same output.
//! - Failed starts back off (30 s, 2 min, 8 min) and `ace daemon status` shows them; daemons
//!   killed with the command that started them stop being started; daemons killed at seeded
//!   moments during a workload never change an output and leave the index intact.
//!
//! The back-off is driven by moving the start marker's attempt time back, not by waiting.
//!
//! Where clients start no daemon (Windows built with an older compiler) these tests are skipped,
//! and one checks instead that a command runs one-shot and starts nothing.

mod support;

use ace_daemon::endpoint::{self, DaemonDirectory, ExitRecord, Location, SpawnMarker, StatusFile};
use ace_daemon::launcher;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use support::Scratch;

/// What the daemons here idle for: longer than any test, so one that exits did so for a reason
/// the test gave it.
const IDLE_MS: &str = "60000";
const TRACE: &str = "[ace] daemon trace: ";

/// Whether clients start daemons here; says so when they do not.
fn startable() -> bool {
    if !launcher::SUPPORTED {
        eprintln!("skipped: clients start no daemon on this system (Windows before Rust 1.101)");
    }
    launcher::SUPPORTED
}

/// Polls `check` every 20 ms for up to 30 s.
fn eventually(what: &str, check: impl Fn() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The images the tests here share (one copy per build), as `XDG_CACHE_HOME`.
fn shared_cache() -> PathBuf {
    std::env::temp_dir().join("ace-test-autostart-cache")
}

/// What one client run printed, how it was answered and how long it took.
#[derive(Debug)]
struct Run {
    code: Option<i32>,
    stdout: String,
    /// Without the trace line.
    stderr: String,
    /// What the trace line says (`served (job 3)`, `miss unreachable: …`).
    route: String,
    took: Duration,
    pid: u32,
}

impl Run {
    fn printed(&self) -> (Option<i32>, String, String) {
        (
            self.code,
            support::mask_ms(&self.stdout),
            support::mask_ms(&self.stderr),
        )
    }

    fn served(&self) -> bool {
        self.route.starts_with("served")
    }
}

/// A project, a daemon directory and the executable its clients run.
struct Place {
    scratch: Scratch,
    daemon_dir: PathBuf,
    cache: PathBuf,
    exe: PathBuf,
}

impl Place {
    fn new(name: &str) -> Place {
        let scratch = Scratch::with_files(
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
                     export const gamma = alpha(3);\n",
                ),
            ],
        );
        let daemon_dir = scratch.base.join("daemon");
        let place = Place {
            daemon_dir,
            cache: shared_cache(),
            exe: PathBuf::from(env!("CARGO_BIN_EXE_ace")),
            scratch,
        };
        // The index is built once, so every later run prints the same.
        let warm = place.one_shot(&["search", "alpha"]);
        assert_eq!(warm.code, Some(0), "{warm:?}");
        place
    }

    /// The variables every process of the test runs with.
    fn vars(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("ACE_INDEX_DIR", self.scratch.index.clone()),
            ("ACE_DAEMON_DIR", self.daemon_dir.clone()),
            ("XDG_CACHE_HOME", self.cache.clone()),
            ("ACE_DAEMON_IDLE_MS", PathBuf::from(IDLE_MS)),
            ("ACE_EMBEDDER", PathBuf::from("fake")),
            ("GIT_EDITOR", PathBuf::from("true")),
        ]
    }

    /// `ace <args>` from the root, the daemon on, with the trace line.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.exe);
        command
            .args(args)
            .current_dir(&self.scratch.root)
            .env_remove("ACE_ROOT")
            .env_remove("ACE_NO_DAEMON")
            .env_remove("ACE_DAEMON_CARRIER")
            .env_remove("ACE_DAEMON_START_WAIT_MS")
            .env_remove("ACE_PROGRESS_INTERVAL_MS")
            .env_remove("ACE_TRACE_STAGES")
            .env("ACE_DAEMON", "1")
            .env("ACE_DAEMON_TRACE", "1");
        for (name, value) in self.vars() {
            command.env(name, value);
        }
        command
    }

    fn finish(mut command: Command) -> Run {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let child = spawn(&mut command);
        let pid = child.id();
        // Reads both pipes to end-of-file.
        let output = child.wait_with_output().expect("ace output");
        let took = started.elapsed();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let (stderr, route) = match stderr.rfind(TRACE) {
            Some(at) => {
                let line = &stderr[at..];
                let end = line.find('\n').map_or(line.len(), |end| end + 1);
                let route = line[TRACE.len()..end].trim_end().to_string();
                (format!("{}{}", &stderr[..at], &line[end..]), route)
            }
            None => (stderr, String::new()),
        };
        Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr,
            route,
            took,
            pid,
        }
    }

    /// Through the daemon (starting one when none runs).
    fn run(&self, args: &[&str]) -> Run {
        Place::finish(self.command(args))
    }

    fn one_shot(&self, args: &[&str]) -> Run {
        let mut command = self.command(args);
        command.env("ACE_NO_DAEMON", "1");
        Place::finish(command)
    }

    /// The daemon location of this place's executable.
    fn location(&self) -> Location {
        let vars = ace_engine::commands::process_vars();
        endpoint::locate(
            &DaemonDirectory {
                dir: self.daemon_dir.clone(),
                repo_local: false,
            },
            &endpoint::host_name(&vars),
            &endpoint::build_id(&self.exe).expect("build id"),
        )
        .expect("daemon directory")
    }

    fn status(&self) -> Option<StatusFile> {
        StatusFile::read(&self.location())
    }

    /// The pid of the live daemon of this place's executable.
    fn daemon(&self) -> Option<u32> {
        let location = self.location();
        let status = StatusFile::read(&location)?;
        (endpoint::lock_held(&location) && alive(status.pid)).then_some(status.pid)
    }

    fn wait_for_daemon(&self) -> u32 {
        eventually("a daemon serves", || self.daemon().is_some());
        self.daemon().expect("the daemon")
    }

    fn marker(&self) -> Option<SpawnMarker> {
        SpawnMarker::read(&self.location())
    }

    /// Moves the latest start attempt `by` into the past, as if that time had passed.
    fn age_marker(&self, by: Duration) {
        let location = self.location();
        let mut marker = SpawnMarker::read(&location).expect("a start marker");
        marker.attempt_ms -= u64::try_from(by.as_millis()).expect("ms");
        let text = serde_json::to_vec(&marker).expect("json");
        std::fs::write(location.file("spawn"), text).expect("rewrites the marker");
    }

    /// What `ace daemon status --json` says of this place's start marker: how long after the
    /// latest attempt the next may be made.
    fn next_attempt_after(&self) -> Duration {
        let json: serde_json::Value =
            serde_json::from_str(&self.ace_daemon(&["status", "--json"])).expect("status json");
        let name = self.location().name;
        let daemon = json["daemons"]
            .as_array()
            .expect("daemons")
            .iter()
            .find(|daemon| daemon["name"] == name.as_str())
            .unwrap_or_else(|| panic!("{name} in {json}"));
        let start = &daemon["start"];
        assert_eq!(start["underWay"], false, "{json}");
        let after = start["nextAttemptMs"].as_u64().expect("next")
            - start["attemptMs"].as_u64().expect("attempt");
        Duration::from_millis(after)
    }

    /// `ace daemon <args>` (`status` and `stop` cover every build in the directory).
    fn ace_daemon(&self, args: &[&str]) -> String {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .arg("daemon")
            .args(args)
            .current_dir(&self.scratch.base)
            .env_remove("ACE_DAEMON_CARRIER");
        for (name, value) in self.vars() {
            command.env(name, value);
        }
        let output = command.output().expect("runs ace daemon");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.daemon_dir.join("daemon.log")).unwrap_or_default()
    }

    /// Stops every daemon in the directory.
    fn stop(&self) {
        let _ = self.ace_daemon(&["stop", "--now"]);
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.stop();
        // Whatever did not stop (any build's daemon in the directory).
        for entry in std::fs::read_dir(&self.daemon_dir)
            .into_iter()
            .flatten()
            .flatten()
        {
            let status: Option<StatusFile> = std::fs::read(entry.path())
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok());
            if let Some(status) = status
                && alive(status.pid)
            {
                kill(&status.pid.to_string());
            }
        }
    }
}

/// Starts `command`. An executable this test process just copied can be busy for a moment
/// (ETXTBSY): another thread's child, between its fork and its exec, still holds the copy's
/// write descriptor.
fn spawn(command: &mut Command) -> Child {
    let mut tries = 0;
    loop {
        match command.spawn() {
            Ok(child) => return child,
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 50 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("runs ace: {error}"),
        }
    }
}

/// Whether process `pid` runs.
#[cfg(unix)]
fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .expect("kill runs")
        .success()
}

/// Whether process `pid` runs.
#[cfg(windows)]
fn alive(pid: u32) -> bool {
    let out = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("tasklist runs");
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

/// SIGKILL to `target` (a pid, or `-<pgid>` for a process group).
#[cfg(unix)]
fn kill(target: &str) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", target])
        .stderr(Stdio::null())
        .status();
}

/// Ends process `target` (a pid) at once.
#[cfg(windows)]
fn kill(target: &str) {
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", target])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Whether `program` can be run.
#[cfg(unix)]
fn have(program: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {program} >/dev/null")])
        .status()
        .is_ok_and(|status| status.success())
}

/// The parent and process group of `pid`.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ids {
    ppid: u32,
    pgid: u32,
}

#[cfg(unix)]
fn ids(pid: u32) -> Ids {
    let out = Command::new("ps")
        .args(["-o", "ppid=", "-o", "pgid=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let numbers: Vec<u32> = text
        .split_whitespace()
        .map(|word| word.parse().expect("a number"))
        .collect();
    Ids {
        ppid: numbers[0],
        pgid: numbers[1],
    }
}

/// The parent of process `pid`, and whether that parent still runs.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Parent {
    pid: u32,
    /// A process with the parent's pid that was created before `pid` runs (not a later one that
    /// reused the number).
    alive: bool,
}

#[cfg(windows)]
fn parent(pid: u32) -> Parent {
    let script = format!(
        "$c = Get-CimInstance Win32_Process -Filter 'ProcessId={pid}'; \
         $p = Get-CimInstance Win32_Process -Filter \"ProcessId=$($c.ParentProcessId)\"; \
         \"$($c.ParentProcessId) $([int]($null -ne $p -and $p.CreationDate -le $c.CreationDate))\""
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("powershell runs");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let words: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(words.len(), 2, "{text}");
    Parent {
        pid: words[0].parse().expect("a pid"),
        alive: words[1] == "1",
    }
}

/// `sh -c` text that runs `ace search alpha` with the place's variables and then sleeps, as a
/// harness's task would.
#[cfg(unix)]
fn task_script(place: &Place) -> String {
    format!(
        "'{}' search alpha >/dev/null 2>&1; sleep 60",
        place.exe.display()
    )
}

fn with_vars(command: &mut Command, place: &Place) {
    command
        .current_dir(&place.scratch.root)
        .env_remove("ACE_ROOT")
        .env_remove("ACE_NO_DAEMON")
        .env("ACE_DAEMON", "1");
    for (name, value) in place.vars() {
        command.env(name, value);
    }
}

/// After the harness killed the task: the daemon `pid` is still there and answers.
fn still_serving(place: &Place, pid: u32) {
    std::thread::sleep(Duration::from_millis(300));
    assert!(alive(pid), "the daemon {pid} died with the task");
    let next = place.run(&["search", "alpha"]);
    assert!(next.served(), "{next:?}");
    assert_eq!(place.daemon(), Some(pid), "the same daemon serves");
}

/// The first command starts a daemon and is answered by it as one-shot answers; its pipes reach
/// end-of-file when it exits; the daemon has nothing of the client. The daemon directory is too
/// deep for an absolute socket path.
#[test]
fn a_first_command_starts_a_daemon_that_has_nothing_of_the_client() {
    if !startable() {
        return;
    }
    let mut place = Place::new("as-first");
    place.daemon_dir = place.scratch.base.join("d".repeat(60)).join("e".repeat(60));
    let reference = place.one_shot(&["search", "alpha"]);
    assert_eq!(reference.code, Some(0), "{reference:?}");
    let first = place.run(&["search", "alpha"]);
    assert_eq!(first.printed(), reference.printed());
    assert!(first.served(), "{first:?}");
    // The daemon idles for a minute: a pipe it held would keep the reads open that long.
    assert!(first.took < Duration::from_secs(10), "{first:?}");
    let status = place.status().expect("a status file");
    let pid = status.pid;
    assert!(alive(pid));
    assert_eq!(
        ace_engine::platform::canonicalize(&status.source).expect("source"),
        ace_engine::platform::canonicalize(&place.exe).expect("exe")
    );
    assert_eq!(status.start_failures, 0);
    #[cfg(unix)]
    {
        let ids = ids(pid);
        assert_eq!(
            ids.pgid, pid,
            "a process group (and session) of its own: {ids:?}"
        );
        assert_ne!(ids.ppid, first.pid, "{ids:?}");
    }
    #[cfg(windows)]
    {
        // Started by the trampoline, which has exited: a tree kill of the client cannot reach it.
        let parent = parent(pid);
        assert_ne!(parent.pid, first.pid, "{parent:?}");
        assert!(!parent.alive, "the trampoline still runs: {parent:?}");
    }
    assert!(
        place.marker().is_none(),
        "the daemon removed the start marker"
    );
    #[cfg(target_os = "linux")]
    {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let stat = std::fs::read_to_string(proc.join("stat")).expect("stat");
        let fields: Vec<&str> = stat[stat.rfind(')').expect("comm") + 2..]
            .split(' ')
            .collect();
        assert_eq!(fields[3], pid.to_string(), "its own session: {stat}");
        let link = |name: &str| std::fs::read_link(proc.join(name)).expect("readlink");
        assert_eq!(link("fd/0"), Path::new("/dev/null"));
        assert_eq!(link("fd/1"), Path::new("/dev/null"));
        assert_eq!(
            link("fd/2"),
            ace_engine::platform::canonicalize(&place.daemon_dir)
                .expect("dir")
                .join("daemon.log")
        );
        assert_eq!(
            link("cwd"),
            ace_engine::platform::canonicalize(&place.daemon_dir).expect("dir")
        );
    }
    let second = place.run(&["search", "alpha"]);
    assert!(second.served(), "{second:?}");
    assert_eq!(place.daemon(), Some(pid));
    assert!(place.log().contains("serving in"), "{}", place.log());
    let status_text = place.ace_daemon(&["status"]);
    assert!(status_text.contains("live (this build)"), "{status_text}");
    assert!(!status_text.contains("start failure"), "{status_text}");
}

/// SIGKILL to the process group of the task that started the daemon leaves the daemon serving.
#[cfg(unix)]
#[test]
fn the_daemon_outlives_its_starters_process_group() {
    let place = Place::new("as-group");
    let mut task = Command::new("sh");
    task.args(["-c", &task_script(&place)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    with_vars(&mut task, &place);
    let mut task = task.spawn().expect("starts the task");
    let pid = place.wait_for_daemon();
    kill(&format!("-{}", task.id()));
    task.wait().expect("the task ends");
    still_serving(&place, pid);
}

/// SIGKILL to every process in the session of the task that started the daemon leaves the
/// daemon serving.
#[cfg(unix)]
#[test]
fn the_daemon_outlives_its_starters_session() {
    if !have("setsid") || !have("pkill") {
        eprintln!("skipped: needs setsid and pkill");
        return;
    }
    let place = Place::new("as-session");
    // Not a group leader, so `setsid` makes the task a session leader in place: sid = its pid.
    let mut task = Command::new("setsid");
    task.args(["sh", "-c", &task_script(&place)])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    with_vars(&mut task, &place);
    let mut task = task.spawn().expect("starts the task");
    let pid = place.wait_for_daemon();
    let _ = Command::new("pkill")
        .args(["-KILL", "-s", &task.id().to_string()])
        .status();
    task.wait().expect("the task ends");
    still_serving(&place, pid);
}

/// The terminal of the task that started the daemon closes (the `script` holding the pty master
/// is killed): the daemon keeps serving.
#[cfg(target_os = "linux")]
#[test]
fn the_daemon_outlives_its_starters_terminal() {
    if !have("script") {
        eprintln!("skipped: needs script");
        return;
    }
    let place = Place::new("as-terminal");
    let mut terminal = Command::new("script");
    terminal
        .args(["-qfec", &task_script(&place), "/dev/null"])
        // An input that stays open, so `script` does not end the session on end-of-file.
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    with_vars(&mut terminal, &place);
    let mut terminal: Child = terminal.spawn().expect("starts script");
    let pid = place.wait_for_daemon();
    kill(&terminal.id().to_string());
    terminal.wait().expect("script ends");
    still_serving(&place, pid);
}

/// `taskkill /T /F` on the task that started the daemon (what a harness does to a background
/// task's tree) leaves the daemon serving: the daemon's parent, the trampoline, had exited.
#[cfg(windows)]
#[test]
fn the_daemon_outlives_a_tree_kill_of_its_starter() {
    if !startable() {
        return;
    }
    let place = Place::new("as-tree");
    // `ping` waits a minute (`timeout` refuses an input that is not a console).
    let script = format!(
        "\"{}\" search alpha >NUL 2>&1 & ping -n 60 127.0.0.1 >NUL",
        place.exe.display()
    );
    let mut task = Command::new("cmd");
    // `/s`: cmd takes the text between the outer quotes as written (std's quoting is not cmd's).
    task.args(["/d", "/s", "/c"])
        .raw_arg(format!("\"{script}\""))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    with_vars(&mut task, &place);
    let mut task = task.spawn().expect("starts the task");
    let pid = place.wait_for_daemon();
    let killed = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &task.id().to_string()])
        .stdout(Stdio::null())
        .status()
        .expect("taskkill runs");
    assert!(killed.success(), "taskkill /T /F");
    task.wait().expect("the task ends");
    still_serving(&place, pid);
}

/// Writes `from` over `to`, as `cp` does: `to` gets the new contents and a new modification time.
/// That fails while `to` runs (ETXTBSY on Linux, a sharing violation on Windows).
fn overwrite(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let copied = Command::new("cp").arg(from).arg(to).status()?;
        if copied.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("cp exited with {copied}")))
        }
    }
    #[cfg(windows)]
    {
        // Not `std::fs::copy`, which keeps the modification time on Windows.
        let mut source = std::fs::File::open(from)?;
        let mut target = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(to)?;
        std::io::copy(&mut source, &mut target).map(|_| ())
    }
}

/// The daemon runs a copy of the executable: `cp` over the source succeeds (over a running
/// executable it would fail) and ends the daemon within 6 s, as renaming it away does.
#[test]
fn replacing_the_source_executable_ends_the_daemon() {
    if !startable() {
        return;
    }
    let mut place = Place::new("as-replace");
    let bin = place.scratch.base.join("bin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    let suffix = std::env::consts::EXE_SUFFIX;
    let source = bin.join(format!("ace{suffix}"));
    std::fs::copy(env!("CARGO_BIN_EXE_ace"), &source).expect("copies ace");
    place.exe = source.clone();

    let first = place.run(&["search", "alpha"]);
    assert!(first.served(), "{first:?}");
    let location = place.location();
    let pid = place.daemon().expect("a daemon");
    let started = Instant::now();
    let copied = overwrite(Path::new(env!("CARGO_BIN_EXE_ace")), &source);
    assert!(
        copied.is_ok(),
        "copying over the source fails while it runs: {copied:?}"
    );
    eventually("the daemon exits", || !alive(pid));
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(
        ExitRecord::read(&location).expect("exit record").cause,
        "replaced"
    );

    // The replaced executable is another build: its first command starts its own daemon.
    let next = place.run(&["search", "alpha"]);
    assert!(next.served(), "{next:?}");
    let location = place.location();
    let pid = place.daemon().expect("a daemon of the new build");
    let started = Instant::now();
    std::fs::rename(&source, bin.join(format!("ace-old{suffix}"))).expect("renames the source");
    eventually("the daemon exits", || !alive(pid));
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(
        ExitRecord::read(&location).expect("exit record").cause,
        "replaced"
    );
}

/// 16 first commands at once, repeated (`ACE_TEST_REPEAT`, default 3): one marker winner, one
/// daemon, one image copy, the same output from every client.
#[test]
fn sixteen_first_commands_start_one_daemon() {
    if !startable() {
        return;
    }
    let mut place = Place::new("as-sixteen");
    // A cache of its own, so the image is copied here exactly once.
    place.cache = place.scratch.base.join("cache");
    let repeat: usize = ace_engine::commands::process_vars()
        .get("ACE_TEST_REPEAT")
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);
    let reference = place.one_shot(&["search", "alpha"]);
    let mut served = 0;
    for round in 1..=repeat {
        let runs: Vec<Run> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| scope.spawn(|| place.run(&["search", "alpha"])))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("client thread"))
                .collect()
        });
        for run in &runs {
            assert_eq!(run.printed(), reference.printed(), "round {round}: {run:?}");
        }
        served += runs.iter().filter(|run| run.served()).count();
        let pid = place.wait_for_daemon();
        let log = place.log();
        assert_eq!(
            log.matches("serving in").count(),
            round,
            "one daemon per round:\n{log}"
        );
        assert!(!log.contains("already running"), "a second daemon:\n{log}");
        assert_eq!(log.matches("daemon image copied").count(), 1, "{log}");
        place.stop();
        eventually("the daemon exits", || !alive(pid));
    }
    assert!(served >= repeat, "served {served} of {}", repeat * 16);
    let images = place.cache.join("ace").join("daemon-bin");
    let leftovers: Vec<String> = walk(&images)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "tmp"))
        .map(|path| path.display().to_string())
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

/// A daemon that cannot start (no image can be placed): one attempt, then none until the back-off
/// has passed (30 s, then 2 min, then 8 min), each command answered one-shot at once; `status`
/// shows the failures, the error, the next attempt and the misses. Once it can start, the
/// daemon carries the count.
#[test]
fn failed_starts_back_off_and_status_shows_them() {
    if !startable() {
        return;
    }
    let mut place = Place::new("as-backoff");
    place.cache = place.scratch.base.join("cache");
    let blocked_images = place.cache.join("ace").join("daemon-bin");
    std::fs::create_dir_all(blocked_images.parent().expect("parent")).expect("mkdir");
    std::fs::write(&blocked_images, b"not a directory").expect("blocks the images");
    std::fs::create_dir_all(&place.daemon_dir).expect("mkdir");
    let blocked_local = place.daemon_dir.join("bin");
    std::fs::write(&blocked_local, b"not a directory").expect("blocks the local images");

    let reference = place.one_shot(&["search", "alpha"]);
    let first = place.run(&["search", "alpha"]);
    assert_eq!(first.printed(), reference.printed());
    assert!(
        first.route.contains("placing the daemon image"),
        "{first:?}"
    );
    let marker = place.marker().expect("a start marker");
    assert_eq!(marker.failures, 1);
    assert!(
        marker
            .error
            .as_deref()
            .is_some_and(|error| error.contains("placing the daemon image")),
        "{marker:?}"
    );

    // In the back-off: nothing is attempted, and the command costs nothing for it.
    let second = place.run(&["search", "alpha"]);
    assert_eq!(second.printed(), reference.printed());
    assert!(second.route.contains("next attempt in"), "{second:?}");
    assert_eq!(place.marker(), Some(marker.clone()), "no second attempt");
    assert!(
        second.took < reference.took + Duration::from_secs(1),
        "{second:?} against {reference:?}"
    );
    let status = place.ace_daemon(&["status"]);
    assert!(status.starts_with("no daemon running"), "{status}");
    assert!(
        status.contains("1 start failure, last: placing the daemon image"),
        "{status}"
    );
    assert!(status.contains("next attempt in "), "{status}");
    assert!(status.contains("misses: unreachable 2"), "{status}");
    assert_eq!(place.next_attempt_after(), Duration::from_secs(30));

    // After 30 s the second attempt; then 2 min; then 8 min.
    for (failures, after, wait) in [(2, 31, 120), (3, 121, 480)] {
        place.age_marker(Duration::from_secs(after));
        let run = place.run(&["search", "alpha"]);
        assert_eq!(run.printed(), reference.printed());
        let marker = place.marker().expect("a start marker");
        assert_eq!(marker.failures, failures, "{marker:?}");
        let status = place.ace_daemon(&["status"]);
        assert!(
            status.contains(&format!(
                "{failures} start failures, last: placing the daemon image"
            )),
            "{status}"
        );
        assert_eq!(place.next_attempt_after(), Duration::from_secs(wait));
        let early = place.run(&["search", "alpha"]);
        assert_eq!(place.marker(), Some(marker), "{early:?}");
    }

    // Startable again: the next attempt starts a daemon, which carries the count.
    std::fs::remove_file(&blocked_images).expect("unblocks");
    std::fs::remove_file(&blocked_local).expect("unblocks");
    place.age_marker(Duration::from_secs(481));
    let started = place.run(&["search", "alpha"]);
    assert!(started.served(), "{started:?}");
    assert!(place.marker().is_none());
    assert_eq!(place.status().expect("status").start_failures, 3);
}

/// A daemon killed soon after it started (as a sandbox kills it with the command) counts as a
/// failed start: the next command starts none; after the back-off one more is started, and when
/// that one dies too the client says daemons cannot outlive a command here.
#[test]
fn daemons_killed_with_their_command_stop_being_started() {
    if !startable() {
        return;
    }
    let place = Place::new("as-sandbox");
    let reference = place.one_shot(&["search", "alpha"]);
    let first = place.run(&["search", "alpha"]);
    assert!(first.served(), "{first:?}");
    let pid = place.daemon().expect("a daemon");
    kill(&pid.to_string());
    eventually("the daemon is gone", || !alive(pid));

    let second = place.run(&["search", "alpha"]);
    assert_eq!(second.printed(), reference.printed(), "nothing said yet");
    assert!(second.route.contains("next attempt in"), "{second:?}");
    assert!(place.daemon().is_none(), "no daemon started");
    let marker = place.marker().expect("the death counted");
    assert_eq!(marker.failures, 1);
    assert!(
        marker
            .error
            .as_deref()
            .is_some_and(|error| error.contains(&format!("pid {pid}")))
    );

    place.age_marker(Duration::from_secs(31));
    let third = place.run(&["search", "alpha"]);
    assert!(third.served(), "{third:?}");
    assert_eq!(place.status().expect("status").start_failures, 1);
    let pid = place.daemon().expect("a daemon");
    kill(&pid.to_string());
    eventually("the daemon is gone", || !alive(pid));

    let fourth = place.run(&["search", "alpha"]);
    assert_eq!(fourth.stdout, reference.stdout);
    assert!(
        fourth
            .stderr
            .contains("[ace] blocked: keeping a daemon alive")
            && fourth
                .stderr
                .contains("Daemons cannot outlive a command here"),
        "{fourth:?}"
    );
    assert_eq!(place.marker().expect("marker").failures, 2);
    let fifth = place.run(&["search", "alpha"]);
    assert_eq!(
        fifth.printed(),
        reference.printed(),
        "said once per back-off"
    );
    assert!(place.daemon().is_none());
    let status = place.ace_daemon(&["status"]);
    assert!(status.contains("2 start failures"), "{status}");
    assert!(
        status.contains("Daemons cannot outlive a command here"),
        "{status}"
    );
}

/// A small seeded generator (the seed is printed, `ACE_TEST_SEED` repeats it).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

/// Daemons killed hard at seeded moments of a workload of lookups (some refreshing an edited
/// file): every output equals one-shot's and the index passes `PRAGMA integrity_check`.
#[test]
fn daemons_killed_at_seeded_moments_change_no_output() {
    if !startable() {
        return;
    }
    let place = Place::new("as-kills");
    let seed = ace_engine::commands::process_vars()
        .get("ACE_TEST_SEED")
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| u64::from(std::process::id()) * 7919 + endpoint::now_ms() % 1000);
    println!("seed {seed}");
    let mut rng = Lcg(seed);
    // Quiet: a lookup whose daemon dies under it runs again one-shot, and lines the daemon had
    // already relayed would be printed twice.
    let lookups: [&[&str]; 6] = [
        &["search", "alpha", "--quiet"],
        &["refs", "alpha", "--quiet"],
        &["grep", "beta", "--quiet"],
        &["inspect", "a.ts", "--quiet"],
        &["query", "open the store", "--no-embed", "--quiet"],
        &["locate", "b.ts", "--quiet"],
    ];
    let references: Vec<Run> = lookups.iter().map(|args| place.one_shot(args)).collect();
    let a_ts = place.scratch.root.join("a.ts");
    let text = std::fs::read(&a_ts).expect("a.ts");
    for round in 0..6 {
        let delay = Duration::from_millis(rng.next(400));
        let location = place.location();
        let killer = {
            let location = location.clone();
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                if let Some(status) = StatusFile::read(&location) {
                    kill(&status.pid.to_string());
                    eventually("the daemon is gone", || !alive(status.pid));
                }
                // As if the back-off had passed: the next command may start a daemon again.
                if !endpoint::lock_held(&location) {
                    let _ = std::fs::remove_file(location.file("json"));
                    SpawnMarker::remove(&location);
                }
            })
        };
        for step in 0..12 {
            if step % 4 == 0 {
                // The same text with a new modification time: the next lookup re-indexes it.
                std::fs::write(&a_ts, &text).expect("rewrites a.ts");
            }
            let index = usize::try_from(rng.next(lookups.len() as u64)).expect("index");
            let run = place.run(lookups[index]);
            assert_eq!(
                run.printed(),
                references[index].printed(),
                "seed {seed}, round {round}, step {step}: {run:?}"
            );
        }
        killer.join().expect("killer");
    }
    place.stop();
    let index = walk(&place.scratch.index)
        .into_iter()
        .find(|path| path.file_name().is_some_and(|name| name == "ace.db"))
        .expect("the index");
    let raw = rusqlite::Connection::open(&index).expect("opens the index");
    let integrity: String = raw
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("integrity_check");
    assert_eq!(integrity, "ok", "seed {seed}");
}

/// Where clients start no daemon (Windows built with a compiler older than Rust 1.101), a command
/// with the daemon on runs one-shot (a miss), prints what one-shot prints, and starts nothing: no
/// marker, no daemon, no image.
#[test]
fn without_auto_start_a_command_runs_one_shot_and_starts_nothing() {
    if launcher::SUPPORTED {
        eprintln!("skipped: clients start daemons on this system");
        return;
    }
    let mut place = Place::new("as-off");
    place.cache = place.scratch.base.join("cache");
    let reference = place.one_shot(&["search", "alpha"]);
    let run = place.run(&["search", "alpha"]);
    assert_eq!(run.printed(), reference.printed());
    assert!(run.route.starts_with("miss unreachable"), "{run:?}");
    assert!(place.marker().is_none(), "{:?}", place.marker());
    assert!(place.daemon().is_none());
    assert!(!place.cache.join("ace").join("daemon-bin").exists());
}
