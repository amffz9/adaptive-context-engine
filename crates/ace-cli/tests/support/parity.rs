//! The parity suite: every command test of a test binary runs a second time through a daemon,
//! and each command's stdout, stderr and exit code is compared with the one-shot run.
//!
//! Every test runs `ace` through [`run`]. A test binary's `parity_through_the_daemon` test
//! ([`drive`]) runs the binary's other tests twice more, as two child processes: one runs them
//! as written (`--no-daemon` by `ACE_NO_DAEMON=1`), the other with the daemon switched on
//! (`ACE_DAEMON=1`), against a daemon of the binary's own (`ace daemon run`, one daemon directory
//! per test binary), with `GIT_EDITOR=true` set in both as agent shells set it. Each child writes
//! a transcript per test: every command's arguments, exit code, stdout and stderr, with the
//! scratch paths and timings masked. The driver compares the transcripts. In the daemon child a
//! command fails its test when the daemon did not serve it (`ACE_DAEMON_TRACE` says how each was
//! answered; that line is removed before the test sees stderr). Help and usage errors are
//! answered by the client by nature and are not required to be served.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Which run of the tests this process is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A plain `cargo test`.
    Plain,
    /// The child that runs the tests as written and records transcripts.
    OneShot,
    /// The child that runs them through the daemon and records transcripts.
    Daemon,
}

const MODE: &str = "ACE_TEST_PARITY";
const DIR: &str = "ACE_TEST_PARITY_DIR";
const DAEMON_DIR: &str = "ACE_TEST_PARITY_DAEMON_DIR";
/// Set: the driver keeps its directory (transcripts, daemon logs) after a passing run.
const KEEP: &str = "ACE_TEST_PARITY_KEEP";
/// The driver's own name, skipped by its children.
const DRIVER: &str = "parity_through_the_daemon";
/// The children run this many tests at once: a daemon runs at most two bulk builds at once and
/// a third command that builds would print a wait line that one-shot never prints.
const CHILD_THREADS: &str = "--test-threads=2";
/// What a daemon of the daemon child idles for, and how long after its last command a new one
/// replaces it (so no command meets one that is exiting for idleness).
const DAEMON_IDLE: Duration = Duration::from_secs(60);
const DAEMON_REPLACE_AFTER: Duration = Duration::from_secs(30);
const TRACE: &str = "[ace] daemon trace: ";

#[expect(
    clippy::disallowed_methods,
    reason = "the test harness reads its own mode from the environment"
)]
fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn mode() -> Mode {
    match var(MODE).as_deref() {
        Some("one-shot") => Mode::OneShot,
        Some("daemon") => Mode::Daemon,
        _ => Mode::Plain,
    }
}

/// Runs `command` (an `ace` command line a test built) as the current run of the tests wants it,
/// and records it in the transcript of a parity child.
pub fn run(command: &mut Command) -> Output {
    match mode() {
        Mode::Plain => command.output().expect("runs ace"),
        Mode::OneShot => {
            command.env("GIT_EDITOR", "true");
            let output = command.output().expect("runs ace");
            record(command, &output);
            output
        }
        Mode::Daemon => {
            let daemon_dir = PathBuf::from(var(DAEMON_DIR).expect("the daemon directory"));
            command
                .env_remove("ACE_NO_DAEMON")
                .env("ACE_DAEMON", "1")
                .env("ACE_DAEMON_DIR", &daemon_dir)
                .env("ACE_DAEMON_TRACE", "1")
                .env("GIT_EDITOR", "true");
            let in_flight = InFlight::begin(&daemon_dir);
            let mut output = command.output().expect("runs ace");
            drop(in_flight);
            let route = take_trace(&mut output);
            check_served(command, route.as_deref(), &output);
            record(command, &output);
            output
        }
    }
}

/// Removes the trace line from `output`'s stderr; the route it names.
fn take_trace(output: &mut Output) -> Option<String> {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let start = stderr.rfind(TRACE)?;
    let line_end = stderr[start..]
        .find('\n')
        .map_or(stderr.len(), |end| start + end + 1);
    let route = stderr[start + TRACE.len()..line_end].trim_end().to_string();
    output.stderr = format!("{}{}", &stderr[..start], &stderr[line_end..]).into_bytes();
    Some(route)
}

fn args_of(command: &Command) -> Vec<String> {
    command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// A command of the daemon child must have been served by the daemon, unless the client
/// answers it by nature (help, usage errors, `--no-daemon`, repo-local `uninit`) or it is not a
/// client command at all (`ace daemon`, `ace mcp`).
fn check_served(command: &Command, route: Option<&str>, output: &Output) {
    let args = args_of(command);
    let served = match route {
        Some(route) => {
            route.starts_with("served")
                || route.starts_with("local")
                || (route.starts_with("off") && args.iter().any(|arg| arg == "--no-daemon"))
        }
        None => matches!(args.first().map(String::as_str), Some("daemon" | "mcp")),
    };
    assert!(
        served,
        "not served by the daemon: ace {}\nroute: {route:?}\nstdout: {}\nstderr: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // A hybrid answer counts only when the daemon's embedding worker made the query vector.
    let answer: Option<serde_json::Value> = serde_json::from_slice(&output.stdout).ok();
    let hybrid = answer.is_some_and(|answer| {
        answer["command"] == "query" && answer["ok"] == true && answer["data"]["mode"] == "hybrid"
    });
    assert!(
        !hybrid || route.is_some_and(|route| route.contains("hybrid")),
        "a hybrid answer the daemon did not count as hybrid: ace {}\nroute: {route:?}",
        args.join(" ")
    );
}

// ── the daemon of the daemon child ───────────────────────────────

#[derive(Debug, Default)]
struct DaemonState {
    child: Option<Child>,
    started: usize,
    last_used: Option<Instant>,
    in_flight: usize,
}

static DAEMON: Mutex<DaemonState> = Mutex::new(DaemonState {
    child: None,
    started: 0,
    last_used: None,
    in_flight: 0,
});

fn daemon() -> MutexGuard<'static, DaemonState> {
    DAEMON.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A command on its way to the daemon: the daemon is live while it runs.
struct InFlight;

impl InFlight {
    fn begin(dir: &Path) -> InFlight {
        let mut state = daemon();
        let exited = state
            .child
            .as_mut()
            .is_none_or(|child| !matches!(child.try_wait(), Ok(None)));
        let stale = state
            .last_used
            .is_some_and(|last| last.elapsed() >= DAEMON_REPLACE_AFTER);
        if exited || (stale && state.in_flight == 0) {
            if let Some(mut child) = state.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            state.started += 1;
            let child = start_daemon(dir, state.started);
            state.child = Some(child);
        }
        state.in_flight += 1;
        state.last_used = Some(Instant::now());
        InFlight
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut state = daemon();
        state.in_flight -= 1;
        state.last_used = Some(Instant::now());
    }
}

/// `ace daemon run` in `dir`, its log beside the directory; returns once it serves.
fn start_daemon(dir: &Path, number: usize) -> Child {
    std::fs::create_dir_all(dir).expect("daemon directory");
    let log = dir.with_extension(format!("{number}.log"));
    let log = std::fs::File::create(&log).expect("daemon log");
    let child = Command::new(env!("CARGO_BIN_EXE_ace"))
        .args(["daemon", "run"])
        .current_dir(dir)
        .env("ACE_DAEMON_DIR", dir)
        .env("ACE_DAEMON_IDLE_MS", DAEMON_IDLE.as_millis().to_string())
        .env_remove("ACE_NO_DAEMON")
        .stdin(Stdio::null())
        .stdout(log.try_clone().expect("log"))
        .stderr(log)
        .spawn()
        .expect("starts ace daemon run");
    let pid = child.id();
    let started = Instant::now();
    while !serves(dir, pid) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the daemon (pid {pid}) never served in {}",
            dir.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    child
}

/// Whether the daemon `pid` has written its status file in `dir` (it does once it listens).
fn serves(dir: &Path, pid: u32) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        entry.path().extension().is_some_and(|ext| ext == "json")
            && std::fs::read(entry.path())
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|status| status["pid"] == pid)
    })
}

// ── transcripts ──────────────────────────────────────────────────

/// Where this child writes its transcripts.
fn transcripts() -> PathBuf {
    PathBuf::from(var(DIR).expect("the transcript directory")).join("transcripts")
}

thread_local! {
    /// The transcript this thread's commands go to instead of its test's ([`shared`]).
    static SHARED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Runs `setup`, whose commands go to the transcript `name` instead of the running test's:
/// for work done once per test process by whichever test gets there first (a fixture built
/// behind a `OnceLock`). Which test that is depends on timing, so in a test's own transcript
/// the setup's commands would appear in one child's run and not the other's.
pub fn shared<T>(name: &str, setup: impl FnOnce() -> T) -> T {
    let before = SHARED.with(|shared| shared.replace(Some(name.to_string())));
    let value = setup();
    SHARED.with(|shared| *shared.borrow_mut() = before);
    value
}

/// The running test's name (the test harness names each test's thread after it), or the shared
/// transcript the thread writes to.
fn test_name() -> String {
    if let Some(name) = SHARED.with(|shared| shared.borrow().clone()) {
        return name;
    }
    std::thread::current()
        .name()
        .map_or_else(|| "unnamed".to_string(), |name| name.replace("::", "__"))
}

/// Marks the running test's transcript as not comparable (`why`: its commands race each
/// other or the clock). It still runs through the daemon and its commands must be served.
pub fn not_comparable(why: &str) {
    if mode() == Mode::Plain {
        return;
    }
    append(&serde_json::json!({ "notComparable": why }));
}

fn append(entry: &serde_json::Value) {
    let dir = transcripts();
    std::fs::create_dir_all(&dir).expect("transcript directory");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{}.jsonl", test_name())))
        .expect("transcript");
    writeln!(file, "{entry}").expect("write transcript");
}

fn record(command: &Command, output: &Output) {
    let masks = Masks::new();
    let cwd = command
        .get_current_dir()
        .map(|dir| masks.apply(&dir.to_string_lossy()));
    append(&serde_json::json!({
        "args": args_of(command).iter().map(|arg| masks.apply(arg)).collect::<Vec<_>>(),
        "cwd": cwd,
        "code": output.status.code(),
        "stdout": masks.apply(&String::from_utf8_lossy(&output.stdout)),
        "stderr": masks.apply(&String::from_utf8_lossy(&output.stderr)),
    }));
}

/// What differs between two runs of the same test and is not output: where the scratch
/// directories are (each child has its own temporary directory, and each test's scratch
/// directory and index keys are named after the process), how long things took and when.
struct Masks {
    /// The temporary directory as it may be spelled in output, longest first.
    tmp: Vec<String>,
}

impl Masks {
    fn new() -> Masks {
        let raw = std::env::temp_dir();
        let mut bases = vec![raw.to_string_lossy().into_owned()];
        if let Ok(canonical) = ace_engine::platform::canonicalize(&raw) {
            bases.push(canonical.to_string_lossy().into_owned());
        }
        let mut tmp = Vec::new();
        for base in bases {
            let base = base.trim_end_matches(['/', '\\']).to_string();
            tmp.push(base.replace('\\', "\\\\"));
            tmp.push(base.replace('\\', "/"));
            tmp.push(base);
        }
        tmp.sort_by_key(|spelling| std::cmp::Reverse(spelling.len()));
        tmp.dedup();
        Masks { tmp }
    }

    fn apply(&self, text: &str) -> String {
        let mut text = text.to_string();
        for spelling in &self.tmp {
            text = text.replace(spelling.as_str(), "\u{0}TMP");
        }
        mask_instants(&mask_timings(&mask_scratch(&text)))
    }
}

/// Instants (`2026-11-21T11:01:04.388Z`): each child creates its indexes at its own moment.
fn mask_instants(text: &str) -> String {
    const SHAPE: &[u8] = b"dddd-dd-ddTdd:dd:dd.dddZ";
    let fits = |window: &[u8]| {
        window.iter().zip(SHAPE).all(|(byte, shape)| match shape {
            b'd' => byte.is_ascii_digit(),
            other => byte == other,
        })
    };
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while at + SHAPE.len() <= bytes.len() {
        if fits(&bytes[at..at + SHAPE.len()]) {
            out.push_str(&text[copied..at]);
            out.push_str("<instant>");
            at += SHAPE.len();
            copied = at;
        } else {
            at += 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// After each temporary directory: its next component (a test's scratch directory) becomes
/// `<scratch>`, and 16 hex digits further along the same path (an index key) become `<key>`.
fn mask_scratch(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("\u{0}TMP") {
        out.push_str(&rest[..at]);
        out.push_str("<tmp>");
        rest = &rest[at + 4..];
        let separators = rest.len() - rest.trim_start_matches(['/', '\\']).len();
        out.push_str(&rest[..separators]);
        rest = &rest[separators..];
        let component = rest
            .find(|c: char| matches!(c, '/' | '\\') || is_path_end(c))
            .unwrap_or(rest.len());
        if component > 0 {
            out.push_str("<scratch>");
        }
        rest = &rest[component..];
        let path = rest.find(is_path_end).unwrap_or(rest.len());
        out.push_str(&mask_keys(&rest[..path]));
        rest = &rest[path..];
    }
    out.push_str(rest);
    out
}

fn is_path_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')' | '\u{0}')
}

/// Runs of exactly 16 hex digits between separators.
fn mask_keys(path: &str) -> String {
    path.split_inclusive(['/', '\\'])
        .map(|part| {
            let name = part.trim_end_matches(['/', '\\']);
            if name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                format!("<key>{}", &part[name.len()..])
            } else {
                part.to_string()
            }
        })
        .collect()
}

/// `498ms`, `0.5s` after ` in `, and the numbers of JSON keys ending in `Ms`.
fn mask_timings(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let next_in = rest.find(" in ");
        let next_key = rest.find("Ms\": ");
        let (at, skip) = match (next_in, next_key) {
            (Some(a), Some(b)) if b < a => (b, 5),
            (Some(a), _) => (a, 4),
            (None, Some(b)) => (b, 5),
            (None, None) => break,
        };
        out.push_str(&rest[..at + skip]);
        rest = &rest[at + skip..];
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let unit = &rest[digits..];
        if digits > 0 && (skip == 5 || unit.starts_with("ms") || unit.starts_with('s')) {
            out.push_str("<t>");
            rest = unit;
        }
    }
    out.push_str(rest);
    out
}

// ── the driver ───────────────────────────────────────────────────

/// The parity test of the binary `binary`: runs its other tests one-shot and through a daemon,
/// as two children, and compares their transcripts.
pub fn drive(binary: &str) {
    if mode() != Mode::Plain {
        return;
    }
    let base = std::env::temp_dir().join(format!("ace-parity-{binary}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let daemon_dir = base.join("daemon");
    let mut one_shot = spawn_child(&base, "one-shot", "o", &daemon_dir);
    let mut through = spawn_child(&base, "daemon", "d", &daemon_dir);
    let one_shot_status = one_shot.wait().expect("one-shot child");
    let through_status = through.wait().expect("daemon child");
    let _ = Command::new(env!("CARGO_BIN_EXE_ace"))
        .args(["daemon", "stop", "--now"])
        .env("ACE_DAEMON_DIR", &daemon_dir)
        .output();
    for (name, letter, status) in [
        ("one-shot", "o", one_shot_status),
        ("daemon", "d", through_status),
    ] {
        assert!(
            status.success(),
            "the {name} run of the tests failed:\n{}",
            tail(&base.join(letter).join("output.txt"))
        );
    }
    let compared = compare(&base.join("o/transcripts"), &base.join("d/transcripts"));
    assert!(
        compared.differences.is_empty(),
        "{} test(s) answer differently through the daemon (transcripts in {}):\n{}",
        compared.differences.len(),
        base.display(),
        compared.differences.join("\n")
    );
    assert!(compared.commands > 0, "no command was compared");
    println!(
        "parity: {} commands of {} tests answered alike one-shot and through the daemon",
        compared.commands, compared.tests
    );
    if var(KEEP).is_none() {
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// The last lines of a child's output file.
fn tail(path: &Path) -> String {
    let text = String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(60)..].join("\n")
}

/// A child that runs this binary's tests in `mode`. Its output goes to a file, not a pipe: on
/// Windows a daemon the child starts would inherit the pipe and hold it open.
fn spawn_child(base: &Path, mode: &str, letter: &str, daemon_dir: &Path) -> Child {
    let dir = base.join(letter);
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).expect("child directory");
    let output = std::fs::File::create(dir.join("output.txt")).expect("child output");
    Command::new(std::env::current_exe().expect("the test binary"))
        .args([CHILD_THREADS, "--skip", DRIVER])
        .env(MODE, mode)
        .env(DIR, &dir)
        .env(DAEMON_DIR, daemon_dir)
        .env("TMP", &tmp)
        .env("TEMP", &tmp)
        .env("TMPDIR", &tmp)
        .env_remove("RUST_TEST_THREADS")
        .stdin(Stdio::null())
        .stdout(output.try_clone().expect("child output"))
        .stderr(output)
        .spawn()
        .expect("runs the tests again")
}

fn read_transcript(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a transcript line"))
        .collect()
}

/// What the comparison of two runs' transcripts found.
struct Compared {
    tests: usize,
    commands: usize,
    /// One line per test whose transcripts differ: the first command that differs and how.
    differences: Vec<String>,
}

fn compare(one_shot: &Path, through: &Path) -> Compared {
    let mut names: Vec<String> = [one_shot, through]
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.dedup();
    let mut compared = Compared {
        tests: 0,
        commands: 0,
        differences: Vec::new(),
    };
    let differences = &mut compared.differences;
    for name in names {
        let expected = read_transcript(&one_shot.join(&name));
        let actual = read_transcript(&through.join(&name));
        let skip = |entries: &[serde_json::Value]| {
            entries
                .iter()
                .any(|entry| entry.get("notComparable").is_some())
        };
        if skip(&expected) || skip(&actual) {
            continue;
        }
        compared.tests += 1;
        compared.commands += expected.len();
        if expected.len() != actual.len() {
            differences.push(format!(
                "{name}: {} commands one-shot, {} through the daemon",
                expected.len(),
                actual.len()
            ));
            continue;
        }
        if let Some((index, (want, got))) = expected
            .iter()
            .zip(&actual)
            .enumerate()
            .find(|(_, (want, got))| want != got)
        {
            differences.push(format!(
                "{name}: command {index} differs\n  one-shot: {want}\n  daemon:   {got}"
            ));
        }
    }
    compared
}
