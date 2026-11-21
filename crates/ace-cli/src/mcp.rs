//! `ace mcp`: ace's lookups, `embed` and `reindex` as Model Context Protocol tools over stdio.
//!
//! The transport is newline-delimited JSON-RPC 2.0 on stdin/stdout. The server answers
//! `initialize`, `ping`, `tools/list` and `tools/call`; notifications get no reply. Each tool call
//! becomes the matching command line (`ace refs <name> --quiet ...`) and runs through the same path
//! as the CLI, so a tool returns exactly the text the command prints; a failing command returns its
//! message with `isError: true`.
//!
//! The process owns one server core (`ace_daemon::Core`) for its lifetime: each call runs as a job
//! on its own thread with kept index connections, the kept vector matrix and the loaded model
//! ([`serve_core`]). An `embed` or `reindex` call while the same command runs follows that job;
//! another long command on the same repository is refused with the running job's id. While the
//! process runs it holds each open index's in-use mark, so deleting commands run elsewhere refuse.
//! `ACE_NO_DAEMON=1` serves one call at a time, each run afresh ([`serve`]).

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ace_daemon::{Core, JobKind, Outcome, Registration, Request, StderrListener, Ticket};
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
    /// The command runs with `--quiet`. Long commands do not: their progress lines become
    /// progress notifications when the call asks for them.
    quiet: bool,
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
        quiet: true,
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
        quiet: true,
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
        quiet: true,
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
        quiet: true,
    },
    Tool {
        name: "ace_query",
        command: "query",
        description: "Find the files and symbols most likely to implement a behaviour described in words, with the matching line for body matches.",
        args: &[
            Arg::positional("text", "string", "What the code does, in words."),
            Arg::flag("max", "integer", "Most results (default 5)."),
        ],
        quiet: true,
    },
    Tool {
        name: "ace_locate",
        command: "locate",
        description: "Find files by path fragment or basename.",
        args: &[
            Arg::positional("path", "string", "Part of a path or file name."),
            Arg::flag("max", "integer", "Most results (default 20)."),
        ],
        quiet: true,
    },
    Tool {
        name: "ace_embed",
        command: "embed",
        description: "Compute embeddings for the indexed symbols so ace_query ranks by meaning (incremental; resumes where a stopped run left off). Takes minutes on a large repository; progress arrives as notifications. A repeat while it runs follows the same run.",
        args: &[
            Arg::flag("force", "boolean", "Recompute every vector."),
            Arg::flag(
                "model",
                "string",
                "Embedding model (default: embedModel in .ace.json, then ACE_EMBED_MODEL).",
            ),
        ],
        quiet: false,
    },
    Tool {
        name: "ace_reindex",
        command: "reindex",
        description: "Rebuild the whole index from scratch. Rarely needed: every call already picks up changed files.",
        args: &[],
        quiet: false,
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
    if tool.quiet {
        argv.push("--quiet".to_string());
    }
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

/// How often closing looks whether the calls in flight have ended.
const CLOSE_STEP: Duration = Duration::from_millis(50);

/// Runs one command line one-shot (a fresh run in this process, without the core).
pub type OneShot = dyn Fn(&[String]) -> Outcome + Send + Sync;

/// One tool call in flight.
#[derive(Debug, Default)]
struct InFlight {
    /// Its hold on a job of the core, once registered.
    ticket: Option<Ticket>,
    /// The client cancelled it: interrupt the job and send no reply.
    cancelled: bool,
}

/// Tool calls in flight, by request id.
#[derive(Debug, Default)]
struct Calls {
    calls: Mutex<HashMap<String, InFlight>>,
}

impl Calls {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, InFlight>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the call's hold on its job; `false` when the client already cancelled the call.
    fn started(&self, key: &str, ticket: &Ticket) -> bool {
        let mut calls = self.lock();
        let call = calls.entry(key.to_string()).or_default();
        call.ticket = Some(ticket.clone());
        !call.cancelled
    }

    /// Marks the call cancelled; its hold on a job, when it has one.
    fn cancel(&self, key: &str) -> Option<Ticket> {
        let mut calls = self.lock();
        let call = calls.get_mut(key)?;
        call.cancelled = true;
        call.ticket.clone()
    }

    /// Forgets the call; whether it was cancelled.
    fn ended(&self, key: &str) -> bool {
        self.lock().remove(key).is_some_and(|call| call.cancelled)
    }

    /// Whether every call still in flight is a job of the core (none runs one-shot).
    fn only_core_jobs(&self) -> bool {
        self.lock().values().all(|call| call.ticket.is_some())
    }

    fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
}

/// Writes one message as a line; an error means the client is gone and is ignored.
fn send(out: &Mutex<std::io::Stdout>, message: &Value) {
    let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = writeln!(out, "{message}").and_then(|()| out.flush());
}

/// The text a tool call answers with: the command's stdout; for a failure that printed nothing
/// there (an internal error, a refused long command), its `[ace] error:` lines.
pub fn call_text(outcome: &Outcome) -> String {
    if !outcome.stdout.is_empty() || outcome.code == 0 {
        return outcome.stdout.clone();
    }
    let errors: Vec<&str> = outcome
        .stderr
        .lines()
        .filter(|line| line.starts_with("[ace] error:"))
        .collect();
    if errors.is_empty() {
        outcome.stderr.clone()
    } else {
        errors.join("\n")
    }
}

/// Who answered a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// A job of the core (a new one, or a running long command joined).
    Served,
    /// The core refused it: another long command runs on the repository.
    Refused,
    /// Run one-shot: the core took no job (busy, draining, closing) or the command is not one
    /// the core runs.
    OneShot,
}

impl Route {
    fn as_str(self) -> &'static str {
        match self {
            Route::Served => "served",
            Route::Refused => "refused",
            Route::OneShot => "one-shot",
        }
    }
}

/// A tool call's outcome and who produced it.
#[derive(Debug)]
struct Answer {
    outcome: Outcome,
    route: Route,
}

/// Runs one tool call: as a job of `core` (a long command that is already running is joined,
/// and refused when another runs on the repository), or through `one_shot` when the core takes
/// no job (busy, draining, closing).
fn run_call(
    core: &Core,
    calls: &Calls,
    key: &str,
    request: &Request,
    one_shot: &OneShot,
) -> Answer {
    let one_shot = || Answer {
        outcome: one_shot(&request.argv),
        route: Route::OneShot,
    };
    if JobKind::of(&request.argv) == JobKind::Other {
        return one_shot();
    }
    let Ok(registration) = core.register(request) else {
        return one_shot();
    };
    let served = |outcome| Answer {
        outcome,
        route: Route::Served,
    };
    match registration {
        Registration::New(ticket) => {
            if !calls.started(key, &ticket) {
                core.interrupt(&ticket);
            }
            served(core.run(&ticket, request))
        }
        Registration::Joined(ticket) => {
            if !calls.started(key, &ticket) {
                core.interrupt(&ticket);
            }
            match core.wait(&ticket) {
                Some(outcome) => served(outcome),
                None => Answer {
                    outcome: Core::refusal(&ticket.job),
                    route: Route::Refused,
                },
            }
        }
        Registration::Refused(running) => Answer {
            outcome: Core::refusal(&running),
            route: Route::Refused,
        },
    }
}

/// The trace line of one tool call (`ACE_DAEMON_TRACE=1`): its request id, command, who answered,
/// exit code and wall time in the server.
fn trace_line(key: &str, argv: &[String], answer: &Answer, elapsed: Duration) -> String {
    format!(
        "[ace] call {key} {}: {} exit {} {:.1} ms",
        argv.first().map_or("", String::as_str),
        answer.route.as_str(),
        answer.outcome.code,
        elapsed.as_secs_f64() * 1000.0
    )
}

/// Serves until stdin closes, with one server core for the process's lifetime: each tool call
/// runs on its own thread as a job of `core` with the request's working directory `cwd` and
/// environment `vars`; replies carry their request's id and may come in any order.
/// `notifications/cancelled` interrupts the call's job (cancelling it unless another call follows
/// the same long command) and no reply is sent. While the core drains (a job did not end after
/// its cancel) calls run one-shot.
///
/// With `trace`, each call writes [`trace_line`] to stderr before its reply.
///
/// When stdin closes, the core takes no more calls and cancels every job but bulk builds, which
/// are let finish; this returns once every call has ended (a job that never ends after its
/// cancel is not waited for: the process exits around it).
pub fn serve_core(
    root: Option<&str>,
    core: &Arc<Core>,
    cwd: &Path,
    vars: &EnvVars,
    one_shot: &Arc<OneShot>,
    trace: bool,
) -> i32 {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let calls = Arc::new(Calls::default());
    let mut drain_noted = false;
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
        if !drain_noted && let Some(job) = core.draining() {
            drain_noted = true;
            let _ = writeln!(
                std::io::stderr(),
                "[ace] job {job} did not stop after it was cancelled; later calls run one-shot"
            );
        }
        match dispatch(&message, root) {
            Dispatch::Reply(reply) => send(&out, &reply),
            Dispatch::Nothing => {}
            Dispatch::Cancel(request) => {
                if let Some(ticket) = calls.cancel(&request.to_string()) {
                    core.interrupt(&ticket);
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
                let (core, calls, out, one_shot) = (
                    Arc::clone(core),
                    Arc::clone(&calls),
                    Arc::clone(&out),
                    Arc::clone(one_shot),
                );
                // Detached: a job that never ends must not keep the process from exiting.
                std::thread::spawn(move || {
                    let started = Instant::now();
                    let answer = run_call(&core, &calls, &key, &request, one_shot.as_ref());
                    if trace {
                        let line = trace_line(&key, &request.argv, &answer, started.elapsed());
                        let _ = writeln!(std::io::stderr(), "{line}");
                    }
                    let outcome = answer.outcome;
                    if !calls.ended(&key) {
                        send(
                            &out,
                            &reply(id, Ok(call_result(&call_text(&outcome), outcome.code))),
                        );
                    }
                });
            }
        }
    }
    core.close();
    while !calls.is_empty() && !(core.settled() && calls.only_core_jobs()) {
        std::thread::sleep(CLOSE_STEP);
    }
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
                "ace_locate",
                "ace_embed",
                "ace_reindex"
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

    /// The harness (`bench/ace_bench.py --mcp`) parses these lines to count served calls.
    #[test]
    fn a_trace_line_names_the_call_who_answered_and_the_time() {
        let answer = Answer {
            outcome: Outcome {
                stdout: String::new(),
                stderr: String::new(),
                code: 4,
            },
            route: Route::Served,
        };
        let argv = ["search".to_string(), "x".to_string()];
        assert_eq!(
            trace_line("7", &argv, &answer, Duration::from_micros(9_400)),
            "[ace] call 7 search: served exit 4 9.4 ms"
        );
        let answer = Answer {
            route: Route::OneShot,
            ..answer
        };
        assert_eq!(
            trace_line("\"a\"", &argv, &answer, Duration::from_millis(31)),
            "[ace] call \"a\" search: one-shot exit 4 31.0 ms"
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
