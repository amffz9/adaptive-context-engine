//! `ace mcp` with its server core, driven like an MCP client: every tool answers what the CLI
//! prints one-shot, the process keeps one model load (in its embedding worker) and one repository
//! open across calls, an edit is seen at once, a matrix rebuilt by another process is decoded
//! again, and the worker never outlives its host.

mod support;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use support::Scratch;

/// A running `ace mcp`, the replies it has written and its stderr lines.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<Vec<String>>>,
    stderr_reader: Option<JoinHandle<()>>,
}

impl Server {
    fn start(scratch: &Scratch) -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ace"))
            .args(["mcp", "--root", &scratch.root.to_string_lossy()])
            .current_dir(&scratch.base)
            .env("ACE_INDEX_DIR", &scratch.index)
            .env("ACE_EMBEDDER", "fake")
            .env("ACE_DAEMON_TRACE", "1")
            .env("GIT_EDITOR", "true")
            .env_remove("ACE_NO_DAEMON")
            .env_remove("ACE_ROOT")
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
        }
    }

    /// The pid of the embedding worker the server has started (from its trace line).
    fn worker_pid(&self) -> u32 {
        let begun = Instant::now();
        loop {
            let started = self
                .stderr
                .lock()
                .expect("stderr lines")
                .iter()
                .rev()
                .find_map(|line| {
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
                self.stderr.lock().expect("stderr lines")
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

    /// Closes stdin and returns the core's report line from stderr.
    fn finish(mut self) -> String {
        drop(self.stdin.take());
        let status = self.child.wait().expect("exits");
        assert_eq!(status.code(), Some(0));
        if let Some(reader) = self.stderr_reader.take() {
            reader.join().expect("stderr read");
        }
        self.stderr
            .lock()
            .expect("stderr lines")
            .iter()
            .find(|line| line.starts_with("[ace] core:"))
            .expect("the core's report")
            .clone()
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
    let out = scratch.ace_in(
        &scratch.base,
        &argv,
        &[("ACE_EMBEDDER", std::path::Path::new("fake"))],
    );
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
        ("ace_inspect", json!({"file": "a.ts"}), &["inspect", "a.ts"]),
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
        &[("ACE_EMBEDDER", std::path::Path::new("fake"))],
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
    let pid = server.child.id();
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
                "index in use by the ace daemon (ace mcp, pid {pid})"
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
    server.child.kill().expect("kill the host");
    server.child.wait().expect("the host ends");
    let killed = Instant::now();
    while alive(worker) {
        assert!(
            killed.elapsed() < Duration::from_secs(5),
            "the worker outlived its host by 5 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
