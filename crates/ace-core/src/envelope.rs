//! The result envelope and error types (`src/contracts.ts`). Contract: `front-end.md`, `core-text.md`.
//! Packet P1. Key order is the declared field order; optional fields are omitted when absent.

use serde::Serialize;
use serde_json::Value;

/// Version of the envelope shape (a registered deviation from the oracle).
pub const SCHEMA_VERSION: u32 = 1;

/// Machine-readable failure class with its process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Internal,
    Usage,
    NotFound,
    Unsupported,
    NoMatch,
    EmbedUnavailable,
}

impl ErrorCode {
    /// `internal` 1, `usage` 2, `not_found` and `unsupported` 3, `no_match` 4, `embed_unavailable` 5.
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::Internal => 1,
            ErrorCode::Usage => 2,
            ErrorCode::NotFound | ErrorCode::Unsupported => 3,
            ErrorCode::NoMatch => 4,
            ErrorCode::EmbedUnavailable => 5,
        }
    }

    /// The snake_case name used in the JSON envelope.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::Internal => "internal",
            ErrorCode::Usage => "usage",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Unsupported => "unsupported",
            ErrorCode::NoMatch => "no_match",
            ErrorCode::EmbedUnavailable => "embed_unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
}

/// A follow-up the caller may run (JSON `suggestions` only; text output never prints them).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    pub label: String,
    pub command: String,
}

/// A command failure that is reported in the envelope (not an unexpected crash).
#[derive(Debug, Clone, PartialEq)]
pub struct CliError {
    pub code: ErrorCode,
    pub message: String,
}

impl CliError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        CliError {
            code,
            message: message.into(),
        }
    }

    /// Process exit code for this error.
    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    /// The error as the envelope's `error` object.
    pub fn to_body(&self) -> ErrorBody {
        ErrorBody {
            code: self.code,
            message: self.message.clone(),
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

/// One result envelope. `data` is `null` on failure; `error` is present only on failure.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Envelope {
    pub ok: bool,
    pub command: String,
    pub root: String,
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
    pub warnings: Vec<String>,
    pub suggestions: Vec<Suggestion>,
    pub stats: Value,
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exit_codes_follow_the_contract() {
        assert_eq!(ErrorCode::Internal.exit_code(), 1);
        assert_eq!(ErrorCode::Usage.exit_code(), 2);
        assert_eq!(ErrorCode::NotFound.exit_code(), 3);
        assert_eq!(ErrorCode::Unsupported.exit_code(), 3);
        assert_eq!(ErrorCode::NoMatch.exit_code(), 4);
        assert_eq!(ErrorCode::EmbedUnavailable.exit_code(), 5);
    }

    #[test]
    fn error_codes_serialise_in_snake_case() {
        for code in [
            ErrorCode::Internal,
            ErrorCode::Usage,
            ErrorCode::NotFound,
            ErrorCode::Unsupported,
            ErrorCode::NoMatch,
            ErrorCode::EmbedUnavailable,
        ] {
            assert_eq!(
                serde_json::to_string(&code).unwrap(),
                format!("\"{}\"", code.as_str())
            );
        }
    }

    #[test]
    fn success_envelope_key_order_and_absent_error() {
        let envelope = Envelope {
            ok: true,
            command: "stats".into(),
            root: "/r".into(),
            data: json!({"project": "p"}),
            error: None,
            warnings: vec![],
            suggestions: vec![Suggestion {
                label: "l".into(),
                command: "c".into(),
            }],
            stats: json!({"resultCount": 1}),
            schema_version: SCHEMA_VERSION,
        };
        assert_eq!(
            serde_json::to_string(&envelope).unwrap(),
            r#"{"ok":true,"command":"stats","root":"/r","data":{"project":"p"},"warnings":[],"suggestions":[{"label":"l","command":"c"}],"stats":{"resultCount":1},"schemaVersion":1}"#
        );
    }

    #[test]
    fn error_envelope_key_order_and_null_data() {
        let error = CliError::new(ErrorCode::NotFound, "File not found: x");
        let envelope = Envelope {
            ok: false,
            command: "inspect".into(),
            root: "/r".into(),
            data: Value::Null,
            error: Some(error.to_body()),
            warnings: vec![],
            suggestions: vec![],
            stats: json!({}),
            schema_version: SCHEMA_VERSION,
        };
        assert_eq!(
            serde_json::to_string(&envelope).unwrap(),
            r#"{"ok":false,"command":"inspect","root":"/r","data":null,"error":{"code":"not_found","message":"File not found: x"},"warnings":[],"suggestions":[],"stats":{},"schemaVersion":1}"#
        );
        assert_eq!(error.exit_code(), 3);
        assert_eq!(error.to_string(), "File not found: x");
    }

    #[test]
    fn pretty_printing_keeps_key_order() {
        let envelope = Envelope {
            ok: true,
            command: "ls".into(),
            root: "/r".into(),
            data: Value::Null,
            error: None,
            warnings: vec![],
            suggestions: vec![],
            stats: json!({}),
            schema_version: SCHEMA_VERSION,
        };
        let text = serde_json::to_string_pretty(&envelope).unwrap();
        let keys: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("  \""))
            .map(|line| line.trim_start().split('"').nth(1).unwrap())
            .collect();
        assert_eq!(
            keys,
            [
                "ok",
                "command",
                "root",
                "data",
                "warnings",
                "suggestions",
                "stats",
                "schemaVersion"
            ]
        );
    }
}
