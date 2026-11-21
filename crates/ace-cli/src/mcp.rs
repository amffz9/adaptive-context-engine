//! `ace mcp`: ace's lookups as Model Context Protocol tools over stdio.
//!
//! The transport is newline-delimited JSON-RPC 2.0 on stdin/stdout. The server answers
//! `initialize`, `ping`, `tools/list` and `tools/call`; notifications get no reply. Each tool call
//! becomes the matching command line (`ace refs <name> --quiet ...`) and runs through the same path
//! as the CLI, so a tool returns exactly the text the command prints; a failing command returns its
//! message with `isError: true`.
//!
//! The process owns one server core (`ace_daemon::Core`) for its lifetime: each lookup call runs
//! as a job on its own thread with kept index connections, the kept vector matrix and the loaded
//! model ([`serve_core`]). `ACE_NO_DAEMON=1` serves one call at a time, each run afresh
//! ([`serve`]).

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ace_daemon::{Core, JobId, JobKind, Request, StderrListener};
use ace_engine::commands::EnvVars;
use serde_json::{Map, Value, json};

/// The protocol revision this server speaks when the client does not name one.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// One tool argument.
struct Arg {
    /// The property name in the tool's input schema.
    name: &'static str,
    /// The JSON type: `string`, `integer`, `boolean`, or `array` (of strings).
    kind: &'static str,
    description: &'static str,
    required: bool,
    /// The CLI flag it becomes, or `None` for the command's positional(s). A boolean becomes
    /// `--flag`, any other value `--flag value`, and an array repeats the flag.
    flag: Option<&'static str>,
}

impl Arg {
    /// The command's required positional.
    const fn positional(name: &'static str, kind: &'static str, description: &'static str) -> Self {
        Arg {
            name,
            kind,
            description,
            required: true,
            flag: None,
        }
    }

    /// An optional `--name` flag.
    const fn flag(name: &'static str, kind: &'static str, description: &'static str) -> Self {
        Arg {
            name,
            kind,
            description,
            required: false,
            flag: Some(name),
        }
    }

    /// Optional extra positionals after the required one (an array).
    const fn rest(name: &'static str, description: &'static str) -> Self {
        Arg {
            name,
            kind: "array",
            description,
            required: false,
            flag: None,
        }
    }

    /// This flag spelled `flag` on the command line (when the property name cannot be).
    const fn with_flag(self, flag: &'static str) -> Self {
        Arg {
            flag: Some(flag),
            ..self
        }
    }
}

/// `--in`, shared by search, refs and grep.
const IN: Arg = Arg::flag(
    "in",
    "string",
    "Only results under this path or matching this glob (src/net, tests, *.rs).",
);

/// One tool: its name, the command it runs, its description, and its arguments in the order
/// they are put on the command line.
struct Tool {
    name: &'static str,
    command: &'static str,
    description: &'static str,
    args: &'static [Arg],
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "ace_search",
        command: "search",
        description: "Definitions of a name (functions, classes, methods, constants): file, line range and signature.",
        args: &[
            Arg::positional(
                "name",
                "string",
                "Identifier or part of one; Class::method works.",
            ),
            Arg::flag("max", "integer", "Most results (default 20)."),
            IN,
        ],
    },
    Tool {
        name: "ace_refs",
        command: "refs",
        description: "Definitions and every call, import and member access of a name, each with its source line and enclosing function, grouped by file.",
        args: &[
            Arg::positional("name", "string", "Symbol name (bare or Class::method)."),
            Arg::rest(
                "more",
                "More names, each answered in its own section (e.g. to check which are unused).",
            ),
            IN,
        ],
    },
    Tool {
        name: "ace_grep",
        command: "grep",
        description: "Lines holding an exact text (strings, messages, comments), listed under the definition that encloses them (its line range and signature).",
        args: &[
            Arg::positional("text", "string", "Literal text (a regex with regex: true)."),
            Arg::flag("regex", "boolean", "Treat text as a regular expression."),
            Arg::flag("ignore_case", "boolean", "Case-insensitive match.").with_flag("ignore-case"),
            Arg::flag("max", "integer", "Most lines (default 50)."),
            Arg::flag(
                "context",
                "integer",
                "Lines of context around each match (at most 10).",
            ),
            IN,
        ],
    },
    Tool {
        name: "ace_inspect",
        command: "inspect",
        description: "Read a file by structure: every signature with its line, or with symbols, exactly those bodies with their line ranges.",
        args: &[
            Arg::positional("file", "string", "Path relative to the repository root."),
            Arg::flag("symbols", "array", "Names of the symbols to print in full.")
                .with_flag("symbol"),
            Arg::flag(
                "level",
                "string",
                "L0 symbol list, L1 signatures (default), L2 bodies.",
            ),
        ],
    },
    Tool {
        name: "ace_query",
        command: "query",
        description: "Find the files and symbols most likely to implement a behaviour described in words, with the matching line for body matches.",
        args: &[
            Arg::positional("text", "string", "What the code does, in words."),
            Arg::flag("max", "integer", "Most results (default 5)."),
        ],
    },
    Tool {
        name: "ace_locate",
        command: "locate",
        description: "Find files by path fragment or basename.",
        args: &[
            Arg::positional("path", "string", "Part of a path or file name."),
            Arg::flag("max", "integer", "Most results (default 20)."),
        ],
    },
];

/// `tools/list` result.
fn tool_list() -> Value {
    let tools: Vec<Value> = TOOLS
        .iter()
        .map(|tool| {
            let mut properties = Map::new();
            let mut required = Vec::new();
            for Arg { name, kind, description, required: is_required, .. } in tool.args {
                let schema = if *kind == "array" {
                    json!({"type": "array", "items": {"type": "string"}, "description": description})
                } else {
                    json!({"type": kind, "description": description})
                };
                properties.insert((*name).to_string(), schema);
                if *is_required {
                    required.push(Value::String((*name).to_string()));
                }
            }
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": {"type": "object", "properties": properties, "required": required},
            })
        })
        .collect();
    json!({ "tools": tools })
}

/// The command line for a tool call, or the message for a bad call.
pub fn command_line(
    name: &str,
    arguments: &Value,
    root: Option<&str>,
) -> Result<Vec<String>, String> {
    let tool = TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .ok_or_else(|| format!("Unknown tool: {name}"))?;
    let mut argv = vec![tool.command.to_string()];
    for Arg {
        name: arg,
        required,
        flag,
        ..
    } in tool.args
    {
        let value = arguments.get(*arg).filter(|v| !v.is_null());
        let Some(value) = value else {
            if *required {
                return Err(format!("Missing argument: {arg}"));
            }
            continue;
        };
        let text = |v: &Value| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        match (flag, value) {
            (None, Value::Array(items)) => argv.extend(items.iter().map(text)),
            (None, v) => argv.push(text(v)),
            (Some(flag), Value::Bool(true)) => argv.push(format!("--{flag}")),
            (Some(_), Value::Bool(false)) => {}
            (Some(flag), Value::Array(items)) => {
                for item in items {
                    argv.push(format!("--{flag}"));
                    argv.push(text(item));
                }
            }
            (Some(flag), v) => {
                argv.push(format!("--{flag}"));
                argv.push(text(v));
            }
        }
    }
    argv.push("--quiet".to_string());
    if let Some(root) = root {
        argv.push("--root".to_string());
        argv.push(root.to_string());
    }
    Ok(argv)
}

/// What one message asks for.
#[derive(Debug, Clone, PartialEq)]
enum Dispatch {
    /// Answer at once with this reply.
    Reply(Value),
    /// Run this command line and answer `id` with its outcome.
    Call {
        id: Value,
        argv: Vec<String>,
        /// The call's `_meta.progressToken`: its stderr lines become progress notifications.
        progress: Option<Value>,
    },
    /// `notifications/cancelled` for the request with this id.
    Cancel(Value),
    /// A notification that needs nothing.
    Nothing,
}

fn reply(id: Value, result: Result<Value, Value>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
}

/// A tool call's result: the command's stdout, `isError` when it failed.
fn call_result(text: &str, code: i32) -> Value {
    json!({"content": [{"type": "text", "text": text.trim_end()}], "isError": code != 0})
}

fn dispatch(message: &Value, root: Option<&str>) -> Dispatch {
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let Some(id) = message.get("id").cloned() else {
        return match (method, params.get("requestId")) {
            ("notifications/cancelled", Some(request)) => Dispatch::Cancel(request.clone()),
            _ => Dispatch::Nothing,
        };
    };
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "ace", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "This repository's code is indexed: use these tools instead of grep and whole-file reads.",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tool_list()),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match command_line(name, &arguments, root) {
                Ok(argv) => {
                    let progress = params
                        .get("_meta")
                        .and_then(|meta| meta.get("progressToken"))
                        .cloned();
                    return Dispatch::Call { id, argv, progress };
                }
                Err(message) => {
                    Ok(json!({"content": [{"type": "text", "text": message}], "isError": true}))
                }
            }
        }
        other => Err(json!({"code": -32601, "message": format!("Method not found: {other}")})),
    };
    Dispatch::Reply(reply(id, result))
}

/// The reply to one message, or `None` for a notification. `run` executes a tool call's command
/// line and returns its stdout and exit code.
pub fn handle(
    message: &Value,
    root: Option<&str>,
    run: &mut dyn FnMut(&[String]) -> (String, i32),
) -> Option<Value> {
    match dispatch(message, root) {
        Dispatch::Reply(reply) => Some(reply),
        Dispatch::Call { id, argv, .. } => {
            let (text, code) = run(&argv);
            Some(reply(id, Ok(call_result(&text, code))))
        }
        Dispatch::Cancel(_) | Dispatch::Nothing => None,
    }
}

/// The reply to a line that is not JSON.
fn parse_error(error: &serde_json::Error) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": Value::Null,
        "error": {"code": -32700, "message": format!("Parse error: {error}")},
    })
}

/// Serves until stdin closes, one message at a time. `run` executes one command line and returns
/// its stdout and exit code. This is `ace mcp` with `ACE_NO_DAEMON=1`.
pub fn serve(root: Option<&str>, run: &mut dyn FnMut(&[String]) -> (String, i32)) -> i32 {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle(&message, root, run),
            Err(error) => Some(parse_error(&error)),
        };
        if let Some(reply) = reply {
            let written = writeln!(stdout, "{reply}").and_then(|()| stdout.flush());
            if written.is_err() {
                break;
            }
        }
    }
    0
}

/// How long calls still running when stdin closes may take before they are cancelled.
const DRAIN: Duration = Duration::from_secs(30);

/// One tool call in flight.
#[derive(Debug, Default)]
struct InFlight {
    job: Option<JobId>,
    /// The client cancelled it: cancel the job and send no reply.
    cancelled: bool,
}

/// Tool calls in flight, by request id.
#[derive(Debug, Default)]
struct Calls {
    calls: Mutex<HashMap<String, InFlight>>,
    ended: Condvar,
}

impl Calls {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, InFlight>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the call's job; `false` when the client already cancelled the call.
    fn started(&self, key: &str, job: JobId) -> bool {
        let mut calls = self.lock();
        let call = calls.entry(key.to_string()).or_default();
        call.job = Some(job);
        !call.cancelled
    }

    /// Marks the call cancelled; its job, when it has one.
    fn cancel(&self, key: &str) -> Option<JobId> {
        let mut calls = self.lock();
        let call = calls.get_mut(key)?;
        call.cancelled = true;
        call.job
    }

    /// Forgets the call; whether it was cancelled.
    fn ended(&self, key: &str) -> bool {
        let cancelled = self.lock().remove(key).is_some_and(|call| call.cancelled);
        self.ended.notify_all();
        cancelled
    }

    /// Waits until no call is in flight or `limit` has passed; whether none is left.
    fn drained(&self, limit: Duration) -> bool {
        let calls = self.lock();
        let (calls, _) = self
            .ended
            .wait_timeout_while(calls, limit, |calls| !calls.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        calls.is_empty()
    }
}

/// Writes one message as a line; an error means the client is gone and is ignored.
fn send(out: &Mutex<std::io::Stdout>, message: &Value) {
    let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = writeln!(out, "{message}").and_then(|()| out.flush());
}

/// Runs one tool call: a lookup as a job of `core`, anything else (and a lookup while the core
/// is busy) through `one_shot`.
fn run_call(
    core: &Core,
    calls: &Calls,
    key: &str,
    request: &Request,
    one_shot: &(dyn Fn(&[String]) -> (String, i32) + Sync),
) -> (String, i32) {
    if JobKind::of(&request.argv) != JobKind::Lookup {
        return one_shot(&request.argv);
    }
    let Ok(job) = core.register(&request.argv) else {
        return one_shot(&request.argv);
    };
    if !calls.started(key, job.id) {
        core.cancel(job.id);
    }
    let outcome = core.run(&job, request);
    (outcome.stdout, outcome.code)
}

/// Serves until stdin closes, with one server core for the process's lifetime: each tool call
/// runs on its own thread, a lookup as a job of `core` with the request's working directory
/// `cwd` and environment `vars`; replies carry their request's id and may come in any order.
/// `notifications/cancelled` cancels the call's job (and no reply is sent). When stdin closes,
/// calls in flight may finish for [`DRAIN`]; then they are cancelled.
pub fn serve_core(
    root: Option<&str>,
    core: &Core,
    cwd: &Path,
    vars: &EnvVars,
    one_shot: &(dyn Fn(&[String]) -> (String, i32) + Sync),
) -> i32 {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let calls = Calls::default();
    std::thread::scope(|scope| {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let message = match serde_json::from_str::<Value>(&line) {
                Ok(message) => message,
                Err(error) => {
                    send(&out, &parse_error(&error));
                    continue;
                }
            };
            match dispatch(&message, root) {
                Dispatch::Reply(reply) => send(&out, &reply),
                Dispatch::Nothing => {}
                Dispatch::Cancel(request) => {
                    if let Some(job) = calls.cancel(&request.to_string()) {
                        core.cancel(job);
                    }
                }
                Dispatch::Call { id, argv, progress } => {
                    let key = id.to_string();
                    calls.lock().insert(key.clone(), InFlight::default());
                    let request = Request {
                        argv,
                        cwd: cwd.to_path_buf(),
                        vars: vars.clone(),
                        on_stderr: progress.map(|token| progress_listener(&out, token)),
                    };
                    let (out, calls) = (Arc::clone(&out), &calls);
                    scope.spawn(move || {
                        let (text, code) = run_call(core, calls, &key, &request, one_shot);
                        if !calls.ended(&key) {
                            send(&out, &reply(id, Ok(call_result(&text, code))));
                        }
                    });
                }
            }
        }
        if !calls.drained(DRAIN) {
            core.cancel_all();
        }
    });
    0
}

/// Sends each stderr line of a call as a `notifications/progress` for `token`.
fn progress_listener(out: &Arc<Mutex<std::io::Stdout>>, token: Value) -> StderrListener {
    let out = Arc::clone(out);
    let count = AtomicU64::new(0);
    Arc::new(move |line: &str| {
        let progress = count.fetch_add(1, Ordering::Relaxed) + 1;
        send(
            &out,
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": {"progressToken": token, "progress": progress, "message": line},
            }),
        );
    })
}

/// `ace mcp [--root path]`: the root argument, or the usage error.
pub fn parse(argv: &[String], cwd: &Path) -> Result<Option<String>, String> {
    let mut root = None;
    let mut rest = argv.iter().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--root" => {
                let value = rest.next().ok_or("Missing value for --root")?;
                root = Some(cwd.join(value).to_string_lossy().into_owned());
            }
            other if other.starts_with("--root=") => {
                root = Some(
                    cwd.join(&other["--root=".len()..])
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            other => {
                return Err(format!(
                    "Usage: ace mcp [--root path] (unexpected {other:?})"
                ));
            }
        }
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(message: Value) -> (Option<Value>, Vec<Vec<String>>) {
        let mut seen = Vec::new();
        let reply = handle(&message, Some("/r"), &mut |argv: &[String]| {
            seen.push(argv.to_vec());
            ("out\n".to_string(), 0)
        });
        (reply, seen)
    }

    #[test]
    fn initialize_lists_tools_and_answers_ping() {
        let (reply, _) = call(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        );
        let reply = reply.unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(reply["result"]["serverInfo"]["name"], "ace");
        let (reply, _) = call(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let names: Vec<&str> = reply.as_ref().unwrap()["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "ace_search",
                "ace_refs",
                "ace_grep",
                "ace_inspect",
                "ace_query",
                "ace_locate"
            ]
        );
        assert_eq!(
            call(json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}))
                .0
                .unwrap()["result"],
            json!({})
        );
        assert!(
            call(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .0
                .is_none()
        );
        assert_eq!(
            call(json!({"jsonrpc": "2.0", "id": 4, "method": "nope"}))
                .0
                .unwrap()["error"]["code"],
            -32601
        );
    }

    #[test]
    fn tool_calls_become_command_lines() {
        let (reply, seen) = call(
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "ace_inspect", "arguments": {"file": "a.ts", "symbols": ["f", "g"], "level": "L2"}}}),
        );
        assert_eq!(
            seen[0],
            [
                "inspect", "a.ts", "--symbol", "f", "--symbol", "g", "--level", "L2", "--quiet",
                "--root", "/r"
            ]
        );
        assert_eq!(
            reply.unwrap()["result"],
            json!({"content": [{"type": "text", "text": "out"}], "isError": false})
        );
        let (_, seen) = call(
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "ace_grep", "arguments": {"text": "x y", "ignore_case": true, "regex": false, "max": 5}}}),
        );
        assert_eq!(
            seen[0],
            [
                "grep",
                "x y",
                "--ignore-case",
                "--max",
                "5",
                "--quiet",
                "--root",
                "/r"
            ]
        );
        let (reply, seen) = call(
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "ace_refs", "arguments": {}}}),
        );
        assert!(seen.is_empty());
        assert_eq!(reply.unwrap()["result"]["isError"], true);
    }
}
