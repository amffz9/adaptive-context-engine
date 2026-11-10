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
        unimplemented!("packet P1")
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
