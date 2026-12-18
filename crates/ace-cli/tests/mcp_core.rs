//! `ace mcp` driven like an MCP client: every tool answers what the CLI prints one-shot, the host
//! keeps one model load (in its embedding worker) and one repository open across calls, an edit
//! is seen at once, a matrix rebuilt by another process is decoded again, and the worker never
//! outlives its host.
//!
//! The tests run three ways (`ACE_TEST_MCP_ROUTE`). A plain run sends the tool calls to the
//! server's own core (the daemon is off by default). [`through_the_daemon_and_its_fall_back`]
//! runs the others again in two child processes with the daemon switched on (`ACE_DAEMON=1`, a
//! daemon directory of each test's own): in one, a daemon answers every call (started by `ace mcp`
//! where clients start daemons, by `ace daemon run` elsewhere) and is the host the tests look
//! at; in the other the test holds the daemon's lock so none can be reached, and every call falls
//! back to the server's own core with the miss recorded. Each server checks at its end that every
//! call went the way its run wants. The end-to-end test of one daemon shared by `ace mcp`
//! processes and a shell runs only in the plain run.

mod support;

use ace_daemon::endpoint::{self, Claim, Location, Misses, StatusFile};
use ace_daemon::launcher;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use support::Scratch;

/// Where the tool calls of this run of the tests go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// The server's own core (a plain `cargo test`).
    Core,
    /// A daemon.
    Daemon,
    /// A daemon that cannot be reached, so the server's own core after a miss.
    Fallback,
}

const ROUTE: &str = "ACE_TEST_MCP_ROUTE";
/// The driver's own name, skipped by its children.
const DRIVER: &str = "through_the_daemon_and_its_fall_back";

#[expect(
    clippy::disallowed_methods,
    reason = "the test harness reads its own mode from the environment"
)]
fn route() -> Route {
    match std::env::var(ROUTE).as_deref() {
        Ok("daemon") => Route::Daemon,
        Ok("fallback") => Route::Fallback,
        _ => Route::Core,
    }
}

/// A daemon directory of a test's own, for a run with the daemon on.
struct DaemonSide {
    dir: PathBuf,
    location: Location,
    /// A daemon started by hand (`ace daemon run`) where clients start none.
    started: Mutex<Option<Child>>,
    /// The daemon's lock, held so that no daemon can be reached.
    _claim: Option<Claim>,
}

impl DaemonSide {
    /// `<base>/daemon`: with a daemon started by hand when `route` wants one and clients start
    /// none, or with its lock held when `route` is the fall-back.
    fn new(scratch: &Scratch, route: Route) -> Arc<DaemonSide> {
        let dir = scratch.base.join("daemon");
        std::fs::create_dir_all(&dir).expect("daemon directory");
        let location = support::daemon_location(&dir);
        let claim = (route == Route::Fallback).then(|| {
            endpoint::claim(&location, Duration::ZERO)
                .expect("lock")
                .expect("nobody else holds it")
        });
        let side = DaemonSide {
            dir,
            location,
            started: Mutex::new(None),
            _claim: claim,
        };
        if route == Route::Daemon && !launcher::SUPPORTED {
            side.start_by_hand();
        }
        Arc::new(side)
    }

    /// `ace daemon run`, its stderr appended to the log a started daemon writes.
    fn start_by_hand(&self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())
            .expect("daemon log");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        self.switch_on(&mut command);
        let child = command
            .args(["daemon", "run"])
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("starts ace daemon run");
        let pid = child.id();
        *self.started() = Some(child);
        eventually("the daemon serves", || {
            StatusFile::read(&self.location).is_some_and(|status| status.pid == pid)
        });
    }

    fn started(&self) -> MutexGuard<'_, Option<Child>> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The variables of a client with the daemon on, and of a daemon it starts.
    fn switch_on(&self, command: &mut Command) {
        command
            .env_remove("ACE_NO_DAEMON")
            .env("ACE_DAEMON", "1")
            .env("ACE_DAEMON_DIR", &self.dir)
            .env("ACE_DAEMON_TRACE", "1")
            .env("ACE_DAEMON_IDLE_MS", "60000")
            // A first start copies the image: give it time, so no call misses for it.
            .env("ACE_DAEMON_START_WAIT_MS", "20000")
            .env(
                "XDG_CACHE_HOME",
                std::env::temp_dir().join("ace-test-mcp-cache"),
            );
    }

    fn log_path(&self) -> PathBuf {
        self.location.dir.join(launcher::LOG_FILE)
    }

    fn log_lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The live daemon's pid.
    fn pid(&self) -> u32 {
        let mut pid = None;
        eventually("a daemon runs", || {
            pid = StatusFile::read(&self.location).map(|status| status.pid);
            pid.is_some()
        });
        pid.expect("a daemon's pid")
    }

    /// `ace daemon stop`, then the daemon's core report from its log.
    fn stop(&self, now: bool) -> Option<String> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        self.switch_on(&mut command);
        command.args(["daemon", "stop"]);
        if now {
            command.arg("--now");
        }
        let _ = command.output();
        if let Some(mut child) = self.started().take() {
            let _ = child.wait();
        }
        let mut report = None;
        let begun = Instant::now();
        while report.is_none() && begun.elapsed() < Duration::from_secs(30) {
            report = self
                .log_lines()
                .into_iter()
                .rev()
                .find(|line| line.starts_with("[ace] core:"));
            if report.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        report
    }

    /// Kills the daemon hard.
    fn kill(&self) {
        if let Some(mut child) = self.started().take() {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        kill(self.pid());
    }

    fn misses(&self) -> Option<Misses> {
        Misses::read(&self.location)
    }
}

impl Drop for DaemonSide {
    fn drop(&mut self) {
        if StatusFile::read(&self.location).is_some() || self.started().is_some() {
            let _ = self.stop(true);
        }
    }
}

/// Polls `check` for up to 30 s.
fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !check() {
        assert!(begun.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The process holding the server's indexes: its role in the in-use message, and its pid.
struct Host {
    role: &'static str,
    pid: u32,
}

/// A running `ace mcp`, the replies it has written and its stderr lines.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<Vec<String>>>,
    stderr_reader: Option<JoinHandle<()>>,
    route: Route,
    daemon: Option<Arc<DaemonSide>>,
}

impl Server {
    /// `ace mcp` for `scratch`, its calls going where this run of the tests sends them.
    fn start(scratch: &Scratch) -> Server {
        let route = route();
        let daemon = (route != Route::Core).then(|| DaemonSide::new(scratch, route));
        Server::start_with(scratch, route, daemon, &[])
    }

    /// `ace mcp` for `scratch`, its calls going by `route` to `daemon`, with `vars` set last.
    fn start_with(
        scratch: &Scratch,
        route: Route,
        daemon: Option<Arc<DaemonSide>>,
        vars: &[(&str, &Path)],
    ) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .args(["mcp", "--root", &scratch.root.to_string_lossy()])
            .current_dir(&scratch.base)
            .env("ACE_INDEX_DIR", &scratch.index)
            .env("ACE_EMBEDDER", "fake")
            .env("ACE_DAEMON_TRACE", "1")
            .env("GIT_EDITOR", "true")
            .env_remove("ACE_NO_DAEMON")
            .env_remove("ACE_DAEMON")
            .env_remove("ACE_ROOT");
        if let Some(daemon) = &daemon {
            daemon.switch_on(&mut command);
        }
        for (name, value) in vars {
            command.env(name, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("runs ace mcp");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_reader = {
            let pipe = child.stderr.take().expect("stderr");
            let stderr = Arc::clone(&stderr);
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines() {
                    let Ok(line) = line else { break };
                    stderr.lock().expect("stderr lines").push(line);
                }
            })
        };
        let stdin = child.stdin.take();
        Server {
            child,
            stdin,
            lines,
            stderr,
            stderr_reader: Some(stderr_reader),
            route,
            daemon,
        }
    }

    /// The host's stderr lines: the server's, or the daemon's log.
    fn host_lines(&self) -> Vec<String> {
        match (&self.daemon, self.route) {
            (Some(daemon), Route::Daemon) => daemon.log_lines(),
            _ => self.stderr.lock().expect("stderr lines").clone(),
        }
    }

    /// The process that holds the indexes: the daemon, or the server.
    fn host(&self) -> Host {
        match (&self.daemon, self.route) {
            (Some(daemon), Route::Daemon) => Host {
                role: "ace daemon",
                pid: daemon.pid(),
            },
            _ => Host {
                role: "ace mcp",
                pid: self.child.id(),
            },
        }
    }

    /// Kills the host hard.
    fn kill_host(&mut self) {
        match (&self.daemon, self.route) {
            (Some(daemon), Route::Daemon) => daemon.kill(),
            _ => {
                self.child.kill().expect("kill the host");
                self.child.wait().expect("the host ends");
            }
        }
    }

    /// The pid of the embedding worker the host has started (from its trace line).
    fn worker_pid(&self) -> u32 {
        let begun = Instant::now();
        loop {
            let started = self.host_lines().iter().rev().find_map(|line| {
                line.strip_prefix("[ace] worker: started (pid ")?
                    .strip_suffix(')')?
                    .parse::<u32>()
                    .ok()
            });
            if let Some(pid) = started {
                return pid;
            }
            assert!(
                begun.elapsed() < Duration::from_secs(30),
                "no worker started: {:?}",
                self.host_lines()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").expect("write");
        stdin.flush().expect("flush");
    }

    /// The reply to request `id`, skipping notifications and other replies.
    fn reply(&self, id: i64) -> Value {
        self.reply_and_progress(id).0
    }

    /// The reply to request `id` and the messages of the progress notifications before it.
    fn reply_and_progress(&self, id: i64) -> (Value, Vec<String>) {
        let mut progress = Vec::new();
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(60))
                .expect("a reply within 60 s");
            let message: Value = serde_json::from_str(&line).expect("JSON line");
            if message["id"] == json!(id) {
                return (message, progress);
            }
            if message["method"] == "notifications/progress" {
                progress.push(
                    message["params"]["message"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                );
            }
        }
    }

    /// Sends a `tools/call` whose progress notifications carry `token`.
    fn send_call(&mut self, id: i64, tool: &str, arguments: Value, token: &str) {
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments, "_meta": {"progressToken": token}},
        }));
    }

    /// Sends `notifications/cancelled` for request `id`.
    fn cancel(&mut self, id: i64) {
        self.send(&json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id},
        }));
    }

    /// The next message the server writes.
    fn next_message(&self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(60))
            .expect("a message within 60 s");
        serde_json::from_str(&line).expect("JSON line")
    }

    /// Reads notifications up to a progress notification whose message holds `needle`, and
    /// returns that message. No reply may come meanwhile.
    fn progress_with(&self, needle: &str) -> String {
        loop {
            let message = self.next_message();
            assert!(message.get("id").is_none(), "a reply: {message}");
            let text = message["params"]["message"].as_str().unwrap_or("");
            if message["method"] == "notifications/progress" && text.contains(needle) {
                return text.to_string();
            }
        }
    }

    /// Calls `tool` and returns `(text, isError)`.
    fn call(&mut self, id: i64, tool: &str, arguments: Value) -> (String, bool) {
        self.send(&json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        }));
        let reply = self.reply(id);
        let result = &reply["result"];
        (
            result["content"][0]["text"]
                .as_str()
                .expect("text")
                .to_string(),
            result["isError"].as_bool().expect("isError"),
        )
    }

    /// Closes stdin, checks that every call went the way this run wants, and returns the host
    /// core's report line.
    fn finish(mut self) -> String {
        drop(self.stdin.take());
        let status = self.child.wait().expect("exits");
        assert_eq!(status.code(), Some(0));
        if let Some(reader) = self.stderr_reader.take() {
            reader.join().expect("stderr read");
        }
        let lines = self.stderr.lock().expect("stderr lines").clone();
        let calls = Calls::of(&lines);
        self.check(&calls);
        let report = match (&self.daemon, self.route) {
            (Some(daemon), Route::Daemon) => daemon.stop(false),
            _ => lines
                .iter()
                .find(|line| line.starts_with("[ace] core:"))
                .cloned(),
        };
        report.expect("the host core's report")
    }

    /// Every tool call went where this run sends it: to the daemon, or to the server's core
    /// after a miss that was recorded, or to the core with no daemon tried.
    fn check(&self, calls: &Calls) {
        let answered: Vec<&str> = calls.routes.iter().map(String::as_str).collect();
        match self.route {
            Route::Core => {
                assert!(calls.misses == 0, "{calls:?}");
                assert!(answered.iter().all(|route| *route != "daemon"), "{calls:?}");
            }
            Route::Daemon => {
                assert!(calls.misses == 0, "{calls:?}");
                assert!(answered.iter().all(|route| *route == "daemon"), "{calls:?}");
            }
            Route::Fallback => {
                assert_eq!(calls.misses, answered.len(), "{calls:?}");
                assert!(answered.iter().all(|route| *route != "daemon"), "{calls:?}");
                let misses = self
                    .daemon
                    .as_ref()
                    .and_then(|daemon| daemon.misses())
                    .expect("misses recorded");
                let unreachable = misses.counts.get("unreachable").copied().unwrap_or(0);
                assert!(
                    usize::try_from(unreachable).expect("count") >= answered.len(),
                    "{misses:?} for {calls:?}"
                );
            }
        }
    }
}

/// What a server's trace says of its tool calls.
#[derive(Debug, Default)]
struct Calls {
    /// Who answered each call (`daemon`, `served`, `refused`, `one-shot`).
    routes: Vec<String>,
    /// Calls the daemon missed (each `miss unreachable`).
    misses: usize,
}

impl Calls {
    fn of(lines: &[String]) -> Calls {
        let mut calls = Calls::default();
        for line in lines {
            let Some(rest) = line.strip_prefix("[ace] call ") else {
                continue;
            };
            let Some((_, said)) = rest.split_once(": ") else {
                continue;
            };
            if said.starts_with("miss unreachable: ") {
                calls.misses += 1;
            } else if let Some((route, _)) = said.split_once(" exit ") {
                calls.routes.push(route.to_string());
            } else {
                panic!("an unexpected trace line: {line}");
            }
        }
        calls
    }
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

/// Kills process `pid` hard.
fn kill(pid: u32) {
    let pid = pid.to_string();
    let _ = if cfg!(windows) {
        Command::new("taskkill").args(["/F", "/PID", &pid]).output()
    } else {
        Command::new("kill").args(["-9", &pid]).output()
    };
}

fn scratch() -> Scratch {
    Scratch::with_files(
        "mcp-core",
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

/// What `ace <args> --quiet --root <root>` prints one-shot, as a tool returns it.
fn one_shot(scratch: &Scratch, args: &[&str]) -> (String, bool) {
    let mut argv: Vec<&str> = args.to_vec();
    let root = scratch.root.to_string_lossy().into_owned();
    argv.extend(["--quiet", "--root", &root]);
    let out = scratch.ace_in(&scratch.base, &argv, &[("ACE_EMBEDDER", Path::new("fake"))]);
    (out.stdout.trim_end().to_string(), out.code != Some(0))
}

#[test]
fn every_tool_answers_what_the_cli_prints_one_shot() {
    let scratch = scratch();
    assert!(!one_shot(&scratch, &["embed"]).1);
    let mut server = Server::start(&scratch);
    let calls: &[(&str, Value, &[&str])] = &[
        ("ace_search", json!({"name": "alpha"}), &["search", "alpha"]),
        (
            "ace_search",
            json!({"name": "alpha", "max": 1, "in": "a.ts"}),
            &["search", "alpha", "--max", "1", "--in", "a.ts"],
        ),
        ("ace_refs", json!({"name": "alpha"}), &["refs", "alpha"]),
        (
            "ace_refs",
            json!({"name": "alpha", "more": ["beta", "nothing"]}),
            &["refs", "alpha", "beta", "nothing"],
        ),
        (
            "ace_grep",
            json!({"text": "MATRIX", "ignore_case": true, "context": 1}),
            &["grep", "MATRIX", "--ignore-case", "--context", "1"],
        ),
        (
            "ace_grep",
            json!({"text": "alpha", "count": true}),
            &["grep", "alpha", "--count"],
        ),
        (
            "ace_grep",
            json!({"text": "alpha", "compact": true, "max": 2}),
            &["grep", "alpha", "--compact", "--max", "2"],
        ),
        ("ace_inspect", json!({"file": "a.ts"}), &["inspect", "a.ts"]),
        (
            "ace_inspect",
            json!({"file": "b.ts", "files": ["a.ts", "missing.ts"], "level": "L0"}),
            &["inspect", "b.ts", "a.ts", "missing.ts", "--level", "L0"],
        ),
        (
            "ace_inspect",
            json!({"file": "missing.ts", "files": ["gone.ts"]}),
            &["inspect", "missing.ts", "gone.ts"],
        ),
        (
            "ace_inspect",
            json!({"file": "a.ts", "symbols": ["alpha"], "level": "L2"}),
            &["inspect", "a.ts", "--symbol", "alpha", "--level", "L2"],
        ),
        (
            "ace_query",
            json!({"text": "decode the vector matrix"}),
            &["query", "decode the vector matrix"],
        ),
        (
            "ace_query",
            json!({"text": "open the store", "max": 2}),
            &["query", "open the store", "--max", "2"],
        ),
        ("ace_locate", json!({"path": "b.ts"}), &["locate", "b.ts"]),
        (
            "ace_search",
            json!({"name": "nothing_here"}),
            &["search", "nothing_here"],
        ),
    ];
    let mut id = 1;
    for (tool, arguments, args) in calls {
        let expected = one_shot(&scratch, args);
        for _ in 0..2 {
            assert_eq!(
                server.call(id, tool, arguments.clone()),
                expected,
                "{tool} {arguments}"
            );
            id += 1;
        }
    }
    let report = server.finish();
    assert!(report.contains("model loads: 1;"), "{report}");
    assert!(report.contains("repositories opened: 1;"), "{report}");
}

/// m1-m2 and the matrix: three hybrid queries load the model once and decode the matrix once;
/// an edit is found at once; `ace embed --force` from another process makes the next query decode
/// again, and its answer equals one-shot's.
#[test]
fn the_core_keeps_state_across_calls_and_follows_other_processes() {
    let scratch = scratch();
    assert!(!one_shot(&scratch, &["embed"]).1);
    let mut server = Server::start(&scratch);
    let query = json!({"text": "decode the vector matrix"});
    for id in 1..=3 {
        let expected = one_shot(&scratch, &["query", "decode the vector matrix"]);
        assert_eq!(server.call(id, "ace_query", query.clone()), expected);
    }

    scratch.write("c.ts", "export function addedLater() { return 1; }\n");
    let (text, failed) = server.call(4, "ace_search", json!({"name": "addedLater"}));
    assert!(!failed && text.contains("c.ts:1"), "{text}");

    let forced = scratch.ace_in(
        &scratch.base,
        &[
            "embed",
            "--force",
            "--quiet",
            "--root",
            &scratch.root.to_string_lossy(),
        ],
        &[("ACE_EMBEDDER", Path::new("fake"))],
    );
    assert_eq!(forced.code, Some(0), "{}", forced.both());
    let expected = one_shot(&scratch, &["query", "decode the vector matrix"]);
    assert_eq!(server.call(5, "ace_query", query), expected);

    let worker = server.worker_pid();
    assert_ne!(worker, server.child.id());
    let report = server.finish();
    assert!(report.contains("model loads: 1;"), "{report}");
    assert!(report.contains("repositories opened: 1;"), "{report}");
    // Decoded for the first query, reused twice, decoded again after the other process's embed
    // (the edit added a symbol without a vector, which leaves the generation alone).
    assert!(report.contains("matrix decodes: 2, reused: 2;"), "{report}");
}

/// Requests are answered by their id; a cancel for a call already answered changes nothing.
#[test]
fn calls_are_answered_by_id_and_a_late_cancel_is_harmless() {
    let scratch = scratch();
    let mut server = Server::start(&scratch);
    server.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}));
    assert_eq!(server.reply(1)["result"]["serverInfo"]["name"], "ace");
    // A cancel for a call that has already been answered changes nothing.
    let (text, failed) = server.call(2, "ace_locate", json!({"path": "a.ts"}));
    assert!(!failed && text == "a.ts", "{text}");
    server.send(
        &json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 2}}),
    );
    server.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}));
    assert_eq!(server.reply(3)["result"], json!({}));
    let report = server.finish();
    assert!(report.contains("lookup done 1"), "{report}");
}

/// `ace_embed` and `ace_reindex` run in the server: progress arrives as notifications, the
/// result is what the CLI prints, and lookups answer from what they wrote.
#[test]
fn embed_and_reindex_are_tools() {
    let scratch = scratch();
    let mut server = Server::start(&scratch);
    server.send(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "ace_embed", "arguments": {}, "_meta": {"progressToken": "e"}},
    }));
    let (reply, progress) = server.reply_and_progress(1);
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert_eq!(reply["result"]["isError"], false, "{text}");
    assert!(text.starts_with("Embedded 5 symbols"), "{text}");
    assert!(!progress.is_empty(), "progress notifications");
    let (text, failed) = server.call(2, "ace_reindex", json!({}));
    assert!(!failed, "{text}");
    let expected = one_shot(&scratch, &["query", "decode the vector matrix"]);
    assert_eq!(
        server.call(3, "ace_query", json!({"text": "decode the vector matrix"})),
        expected
    );
    let report = server.finish();
    assert!(report.contains("long done 2"), "{report}");
}

/// While `ace mcp` holds the index, `ace cache clear` and `ace uninit` from a shell delete
/// nothing and name the server and its pid; after the server exits they succeed.
#[test]
fn deleting_from_a_shell_refuses_while_the_server_holds_the_index() {
    let scratch = scratch();
    let mut server = Server::start(&scratch);
    let (text, failed) = server.call(1, "ace_search", json!({"name": "alpha"}));
    assert!(!failed, "{text}");
    let host = server.host();
    let root = scratch.root.to_string_lossy().into_owned();
    let index = std::fs::read_dir(&scratch.index)
        .expect("index directory")
        .next()
        .expect("one index")
        .expect("entry")
        .path();
    for args in [&["cache", "clear"][..], &["uninit"][..]] {
        let mut argv = args.to_vec();
        argv.extend(["--root", &root]);
        let out = scratch.ace_in(&scratch.base, &argv, &[]);
        assert_eq!(out.code, Some(1), "{args:?}: {}", out.both());
        assert!(
            out.both().contains(&format!(
                "index in use by the ace daemon ({}, pid {})",
                host.role, host.pid
            )),
            "{args:?}: {}",
            out.both()
        );
        assert!(!out.both().contains("os error 32"), "{}", out.both());
        assert!(index.join("ace.db").exists(), "{args:?} deleted nothing");
    }
    server.finish();
    let out = scratch.ace_in(&scratch.base, &["cache", "clear", "--root", &root], &[]);
    assert_eq!(out.code, Some(0), "{}", out.both());
    assert!(!index.exists());
}

/// A standalone server (no daemon) releases a repository no call has used for
/// `ACE_DAEMON_REPO_IDLE_MS`: a shell can delete the index while the server still runs.
#[test]
fn a_standalone_server_releases_an_idle_repository() {
    if route() != Route::Core {
        return;
    }
    let scratch = scratch();
    let mut server = Server::start_with(
        &scratch,
        Route::Core,
        None,
        &[("ACE_DAEMON_REPO_IDLE_MS", Path::new("300"))],
    );
    let (text, failed) = server.call(1, "ace_search", json!({"name": "alpha"}));
    assert!(!failed, "{text}");
    let root = scratch.root.to_string_lossy().into_owned();
    eventually("the server lets go of the index", || {
        let out = scratch.ace_in(&scratch.base, &["cache", "clear", "--root", &root], &[]);
        out.code == Some(0)
    });
    let (text, failed) = server.call(2, "ace_search", json!({"name": "alpha"}));
    assert!(!failed, "{text}");
    server.finish();
}

/// m3 and cancellation: a call that waits for another process's writer lock reports its wait
/// lines as progress notifications (a lookup's too, which `--quiet` does not print), and an MCP
/// cancellation ends its job, a lookup's and a long command's, with no reply sent.
#[test]
fn a_waiting_call_reports_its_wait_and_a_cancel_ends_its_job() {
    let scratch = scratch();
    assert!(!one_shot(&scratch, &["stats"]).1);
    let db = std::fs::read_dir(&scratch.index)
        .expect("index directory")
        .next()
        .expect("one index")
        .expect("entry")
        .path()
        .join("ace.db");
    let mut server = Server::start(&scratch);
    let held = support::hold_writer_lock(&db);
    scratch.write("c.ts", "export function addedLater() { return 1; }\n");
    server.send_call(1, "ace_search", json!({"name": "addedLater"}), "s");
    let line = server.progress_with("waiting for it to finish");
    assert!(line.contains("pid 4242"), "{line}");
    server.cancel(1);
    server.send_call(2, "ace_reindex", json!({}), "r");
    server.progress_with("waiting for it to finish");
    server.cancel(2);
    server.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}));
    loop {
        let message = server.next_message();
        if message["id"] == 3 {
            break;
        }
        assert!(
            message.get("id").is_none(),
            "a cancelled call answered: {message}"
        );
    }
    drop(held);
    let report = server.finish();
    assert!(
        report.contains("lookup cancelled 1") && report.contains("long cancelled 1"),
        "{report}"
    );
}

/// Lifecycle row: the host killed hard while its worker holds a model: the worker exits at the
/// end of its input within a few seconds (nothing is killed by pid).
#[test]
fn the_worker_exits_when_its_host_is_killed() {
    let scratch = scratch();
    assert!(!one_shot(&scratch, &["embed"]).1);
    let mut server = Server::start(&scratch);
    let expected = one_shot(&scratch, &["query", "open the store"]);
    assert_eq!(
        server.call(1, "ace_query", json!({"text": "open the store"})),
        expected
    );
    let worker = server.worker_pid();
    assert!(alive(worker), "the worker runs while its host does");
    server.kill_host();
    let killed = Instant::now();
    while alive(worker) {
        assert!(
            killed.elapsed() < Duration::from_secs(5),
            "the worker outlived its host by 5 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One child run of this binary's tests with the daemon on.
struct RouteRun {
    mode: &'static str,
    output: PathBuf,
    child: Child,
}

/// The tests above run again with the daemon switched on, in two child processes: one where a
/// daemon answers every call, one where the daemon cannot be reached and every call falls back
/// to the server's own core with the miss recorded (each server checks this at its end).
#[test]
fn through_the_daemon_and_its_fall_back() {
    if route() != Route::Core {
        return;
    }
    let base = std::env::temp_dir().join(format!("ace-mcp-routes-{}", std::process::id()));
    std::fs::create_dir_all(&base).expect("output directory");
    let runs: Vec<RouteRun> = ["daemon", "fallback"]
        .into_iter()
        .map(|mode| {
            // A file, not a pipe: a daemon started by hand would hold a pipe open on Windows.
            let output = base.join(format!("{mode}.txt"));
            let file = std::fs::File::create(&output).expect("child output");
            let child = Command::new(std::env::current_exe().expect("the test binary"))
                .args(["--skip", DRIVER])
                .env(ROUTE, mode)
                .stdin(Stdio::null())
                .stdout(file.try_clone().expect("child output"))
                .stderr(file)
                .spawn()
                .expect("runs the tests again");
            RouteRun {
                mode,
                output,
                child,
            }
        })
        .collect();
    for mut run in runs {
        let status = run.child.wait().expect("child");
        let printed = std::fs::read_to_string(&run.output).unwrap_or_default();
        assert!(
            status.success()
                && printed.contains("test result: ok")
                && !printed.contains(" 0 passed"),
            "the {} run of the tests failed:\n{printed}",
            run.mode
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// `ace <args>` from a shell with the daemon on.
fn shell(scratch: &Scratch, daemon: &DaemonSide, args: &[&str]) -> support::Out {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
    daemon.switch_on(&mut command);
    let output = command
        .args(args)
        .current_dir(&scratch.base)
        .env("ACE_INDEX_DIR", &scratch.index)
        .env("ACE_EMBEDDER", "fake")
        .env("GIT_EDITOR", "true")
        .env_remove("ACE_ROOT")
        .output()
        .expect("runs ace");
    support::Out {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// End-to-end 6a: `ace mcp` with no daemon running starts one (where clients start daemons;
/// elsewhere one started by hand stands in); its calls, a shell's command and a second `ace mcp`
/// are answered by that one daemon, with one model load and one repository open; killing either
/// `ace mcp` leaves it running; with the daemon directory unusable the calls still answer.
#[test]
fn an_mcp_server_and_a_shell_share_one_daemon() {
    if route() != Route::Core {
        return;
    }
    let scratch = scratch();
    assert!(!one_shot(&scratch, &["embed"]).1);
    let daemon = DaemonSide::new(&scratch, Route::Daemon);
    if launcher::SUPPORTED {
        assert!(
            StatusFile::read(&daemon.location).is_none(),
            "no daemon before"
        );
    }
    let query = json!({"text": "decode the vector matrix"});
    let expected = one_shot(&scratch, &["query", "decode the vector matrix"]);
    let mut first = Server::start_with(&scratch, Route::Daemon, Some(Arc::clone(&daemon)), &[]);
    assert_eq!(first.call(1, "ace_query", query.clone()), expected);
    let pid = daemon.pid();
    assert_ne!(pid, first.child.id());

    let root = scratch.root.to_string_lossy().into_owned();
    let out = shell(
        &scratch,
        &daemon,
        &[
            "query",
            "decode the vector matrix",
            "--quiet",
            "--root",
            &root,
        ],
    );
    assert_eq!(out.stdout.trim_end(), expected.0, "{}", out.stderr);
    assert!(
        out.stderr.contains("[ace] daemon trace: served (job"),
        "{}",
        out.stderr
    );

    let mut second = Server::start_with(&scratch, Route::Daemon, Some(Arc::clone(&daemon)), &[]);
    assert_eq!(second.call(1, "ace_query", query), expected);

    let status = shell(&scratch, &daemon, &["daemon", "status", "--json"]).json();
    let live: Vec<&Value> = status["daemons"]
        .as_array()
        .expect("daemons")
        .iter()
        .filter(|entry| entry["live"] == true)
        .collect();
    assert_eq!(live.len(), 1, "{status}");
    assert_eq!(live[0]["status"]["pid"], pid, "{status}");
    let report = &live[0]["report"];
    assert_eq!(report["model_loads"], 1, "{report}");
    assert_eq!(
        report["repos"].as_array().map(Vec::len),
        Some(1),
        "{report}"
    );
    assert_eq!(report["hybrid_served"], 3, "{report}");
    let lookups_done = report["served"]
        .as_array()
        .expect("served")
        .iter()
        .find(|row| row["kind"] == "lookup" && row["state"] == "done")
        .map(|row| row["count"].clone());
    assert_eq!(lookups_done, Some(json!(3)), "{report}");

    let search = one_shot(&scratch, &["search", "alpha"]);
    first.child.kill().expect("kill the first server");
    first.child.wait().expect("the first server ends");
    assert!(alive(pid), "the daemon outlived the first server");
    assert_eq!(
        second.call(2, "ace_search", json!({"name": "alpha"})),
        search
    );
    second.child.kill().expect("kill the second server");
    second.child.wait().expect("the second server ends");
    assert!(alive(pid), "the daemon outlived the second server");
    assert_eq!(daemon.pid(), pid);

    let unusable = scratch.base.join("not-a-directory");
    std::fs::write(&unusable, "").expect("a file");
    let mut third = Server::start_with(
        &scratch,
        Route::Core,
        None,
        &[
            ("ACE_DAEMON", Path::new("1")),
            ("ACE_DAEMON_DIR", unusable.as_path()),
        ],
    );
    assert_eq!(
        third.call(1, "ace_search", json!({"name": "alpha"})),
        search
    );
    third.finish();
}

/// Repo-local item c through `ace mcp`: with `HOME`, `USERPROFILE` and `XDG_CACHE_HOME` pointing
/// at a directory the test made unreadable, a search and a lexical query answer; where clients
/// start daemons one is started (in `<root>/.ace/daemon`) and answers both calls (elsewhere the
/// calls fall back, with the misses recorded there); nothing is created outside the repository.
#[test]
fn repo_local_with_an_unreadable_home_answers_and_writes_nothing_outside() {
    if route() != Route::Core {
        return;
    }
    let scratch = scratch();
    scratch.write(".ace.json", "{\"indexDir\": \".\"}\n");
    let home = scratch.base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let homes = |command: &mut Command| {
        command
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CACHE_HOME", &home)
            .env("GIT_EDITOR", "true")
            .env_remove("ACE_INDEX_DIR")
            .env_remove("ACE_DAEMON_DIR")
            .env_remove("ACE_ROOT")
            .current_dir(&scratch.root);
    };
    let one_shot = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        homes(&mut command);
        let output = command
            .args(args)
            .env("ACE_NO_DAEMON", "1")
            .output()
            .expect("runs ace");
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    };
    let search = one_shot(&["search", "alpha", "--quiet"]);
    let query = one_shot(&["query", "open the store", "--quiet"]);
    let locked = Locked::new(&home);
    let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
    homes(&mut command);
    let mut child = command
        .arg("mcp")
        .env("ACE_DAEMON", "1")
        .env("ACE_DAEMON_TRACE", "1")
        .env("ACE_DAEMON_IDLE_MS", "60000")
        .env("ACE_DAEMON_START_WAIT_MS", "20000")
        .env_remove("ACE_NO_DAEMON")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("runs ace mcp");
    let answered = Answered::by(
        &mut child,
        &[
            json!({"name": "ace_search", "arguments": {"name": "alpha"}}),
            json!({"name": "ace_query", "arguments": {"text": "open the store"}}),
        ],
    );
    let (texts, stderr) = (answered.texts, answered.stderr);
    assert_eq!(texts, [search, query], "{stderr}");

    let calls = Calls::of(&stderr.lines().map(str::to_string).collect::<Vec<_>>());
    if launcher::SUPPORTED {
        assert_eq!(calls.routes, ["daemon", "daemon"], "{stderr}");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        homes(&mut command);
        let stopped = command
            .args(["daemon", "stop"])
            .output()
            .expect("runs ace daemon stop");
        assert!(stopped.status.success(), "{stopped:?}");
    } else {
        assert_eq!(calls.misses, 2, "{stderr}");
        assert!(
            scratch.root.join(".ace").join("daemon").is_dir(),
            "the misses are kept in the repository"
        );
    }
    drop(locked);
    let outside: Vec<String> = std::fs::read_dir(&scratch.base)
        .expect("scratch")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "root" && name != "home")
        .collect();
    assert!(
        outside.is_empty(),
        "created outside the repository: {outside:?}"
    );
    let in_home: Vec<_> = std::fs::read_dir(&home).expect("home").collect();
    assert!(
        in_home.is_empty(),
        "created in the home directory: {in_home:?}"
    );
}

/// What an `ace mcp` answered to a list of tool calls, sent one at a time, and its stderr once
/// its input was closed.
struct Answered {
    texts: Vec<String>,
    stderr: String,
}

impl Answered {
    /// Sends each of `calls` (`{name, arguments}`) to the running `child` after the previous one
    /// was answered, then closes its input and waits for it.
    fn by(child: &mut Child, calls: &[Value]) -> Answered {
        let mut stdin = child.stdin.take().expect("stdin");
        let mut replies = BufReader::new(child.stdout.take().expect("stdout")).lines();
        let mut texts = Vec::new();
        for (id, params) in (1..).zip(calls) {
            let call =
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params});
            writeln!(stdin, "{call}").expect("write");
            stdin.flush().expect("flush");
            let line = replies.next().expect("a reply").expect("a reply line");
            let reply: Value = serde_json::from_str(&line).expect("JSON line");
            assert_eq!(reply["id"], id, "{reply}");
            let text = reply["result"]["content"][0]["text"]
                .as_str()
                .expect("text");
            texts.push(text.to_string());
        }
        drop(stdin);
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
        }
        child.wait().expect("ace mcp ends");
        Answered { texts, stderr }
    }
}

/// A directory made unreadable while this lives (on Unix; on Windows the variables only point at
/// an empty directory that ace must leave alone).
struct Locked {
    #[cfg_attr(not(unix), expect(dead_code, reason = "only Unix changes the mode"))]
    dir: PathBuf,
}

impl Locked {
    fn new(dir: &Path) -> Locked {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o000))
                .expect("make the directory unreadable");
        }
        Locked {
            dir: dir.to_path_buf(),
        }
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o755));
        }
    }
}
