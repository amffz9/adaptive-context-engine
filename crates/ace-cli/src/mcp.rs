//! `ace mcp` (deviation `T2`): ace's lookups as Model Context Protocol tools over stdio.
//!
//! The transport is newline-delimited JSON-RPC 2.0 on stdin/stdout. The server answers
//! `initialize`, `ping`, `tools/list` and `tools/call`; notifications get no reply. Each tool call
//! becomes the matching command line (`ace refs <name> --quiet ...`) and runs through the same path
//! as the CLI, so a tool returns exactly the text the command prints; a failing command returns its
//! message with `isError: true`.

use std::io::{BufRead, Write};
use std::path::Path;

use serde_json::{Map, Value, json};

/// The protocol revision this server speaks when the client does not name one.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// One tool: its name, the command it runs, its description, and its arguments
/// `(name, json type, description, required, flag)`. A `None` flag is the command's positional;
/// a boolean argument becomes `--flag`, any other `--flag value`; an array repeats the flag.
struct Tool {
    name: &'static str,
    command: &'static str,
    description: &'static str,
    args: &'static [(
        &'static str,
        &'static str,
        &'static str,
        bool,
        Option<&'static str>,
    )],
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "ace_search",
        command: "search",
        description: "Find symbol definitions by name (functions, classes, methods, constants). Returns each definition's file, line and signature. Use for a known identifier instead of grep.",
        args: &[
            (
                "name",
                "string",
                "Identifier or part of one; Class::method works.",
                true,
                None,
            ),
            (
                "kinds",
                "string",
                "Comma list to keep, e.g. class,method,function.",
                false,
                Some("kinds"),
            ),
            (
                "max",
                "integer",
                "Most results (default 20).",
                false,
                Some("max"),
            ),
            (
                "all",
                "boolean",
                "Keep weaker matches when the name matched exactly.",
                false,
                Some("all"),
            ),
        ],
    },
    Tool {
        name: "ace_refs",
        command: "refs",
        description: "Definitions and every reference to a name (imports, calls, member accesses), each with its source line and enclosing function, grouped by file. Use to find callers or usages instead of grep.",
        args: &[
            (
                "name",
                "string",
                "Symbol name (bare or Class::method).",
                true,
                None,
            ),
            (
                "all",
                "boolean",
                "Also list names that only contain this one.",
                false,
                Some("all"),
            ),
            (
                "exact",
                "boolean",
                "Match the name exactly (case-insensitive).",
                false,
                Some("exact"),
            ),
        ],
    },
    Tool {
        name: "ace_grep",
        command: "grep",
        description: "Lines of the code base holding an exact text (strings, log or error messages, comments), each with its enclosing function and that function's line range.",
        args: &[
            (
                "text",
                "string",
                "Literal text (a regex with regex: true).",
                true,
                None,
            ),
            (
                "regex",
                "boolean",
                "Treat text as a regular expression.",
                false,
                Some("regex"),
            ),
            (
                "ignore_case",
                "boolean",
                "Case-insensitive match.",
                false,
                Some("ignore-case"),
            ),
            (
                "max",
                "integer",
                "Most lines (default 50).",
                false,
                Some("max"),
            ),
        ],
    },
    Tool {
        name: "ace_inspect",
        command: "inspect",
        description: "Read a source file by structure: without symbols, every signature with its line; with symbols, exactly those functions or classes with their line ranges. Use instead of reading whole files.",
        args: &[
            (
                "file",
                "string",
                "Path relative to the repository root.",
                true,
                None,
            ),
            (
                "symbols",
                "array",
                "Names of the symbols to print in full.",
                false,
                Some("symbol"),
            ),
            (
                "level",
                "string",
                "L0 symbol list, L1 signatures (default), L2 bodies.",
                false,
                Some("level"),
            ),
        ],
    },
    Tool {
        name: "ace_query",
        command: "query",
        description: "Find the files and symbols most likely to implement a behaviour described in words, with the matching line for body matches.",
        args: &[
            (
                "text",
                "string",
                "What the code does, in words.",
                true,
                None,
            ),
            (
                "max",
                "integer",
                "Most results (default 5).",
                false,
                Some("max"),
            ),
        ],
    },
    Tool {
        name: "ace_locate",
        command: "locate",
        description: "Find files by path fragment or basename.",
        args: &[
            ("path", "string", "Part of a path or file name.", true, None),
            (
                "max",
                "integer",
                "Most results (default 20).",
                false,
                Some("max"),
            ),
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
            for (name, kind, description, is_required, _) in tool.args {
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
    for (arg, _, _, required, flag) in tool.args {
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

/// The reply to one message, or `None` for a notification.
pub fn handle(
    message: &Value,
    root: Option<&str>,
    run: &mut dyn FnMut(&[String]) -> (String, i32),
) -> Option<Value> {
    let id = message.get("id").cloned()?;
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "ace", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "ace indexes this repository's code. Prefer ace_search (definitions), ace_refs (callers and usages), ace_grep (exact text, with the enclosing function) and ace_inspect (read one function or a file's signatures) over grep and whole-file reads.",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tool_list()),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            Ok(match command_line(name, &arguments, root) {
                Ok(argv) => {
                    let (text, code) = run(&argv);
                    json!({"content": [{"type": "text", "text": text.trim_end()}], "isError": code != 0})
                }
                Err(message) => {
                    json!({"content": [{"type": "text", "text": message}], "isError": true})
                }
            })
        }
        other => Err(json!({"code": -32601, "message": format!("Method not found: {other}")})),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    })
}

/// Serves until stdin closes. `run` executes one command line and returns its stdout and exit code.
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
            Err(error) => Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {"code": -32700, "message": format!("Parse error: {error}")},
            })),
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
