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

/// How `ace query` ranked its results (`data.mode`). Milestone 2 only produces `Lexical`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QueryMode {
    Lexical,
    Hybrid,
    Dense,
}

impl QueryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            QueryMode::Lexical => "lexical",
            QueryMode::Hybrid => "hybrid",
            QueryMode::Dense => "dense",
        }
    }
}

/// Whether a query result names a symbol or a whole file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchType {
    Symbol,
    File,
}

/// One `ace query` result (`QueryMatch` in `src/contracts.ts`), serialised in the oracle's key
/// order with every absent field omitted. Lexical scores are whole numbers held as `f64` (the
/// JSON renderer prints them without a decimal point); hybrid scores (milestone 3) are fractional.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryMatch {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::SymbolKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    pub score: f64,
    pub matched_on: Vec<String>,
    pub suggested_command: String,
    pub match_type: MatchType,
    pub primary_reason: &'static str,
    pub reasons: Vec<&'static str>,
    pub matched_tokens: Vec<String>,
    pub matched_semantic_tokens: usize,
    pub total_semantic_tokens: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical_rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dense_rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dense_similarity: Option<f64>,
}

// ── pretty JSON text ─────────────────────────────────────────────

/// A float with a whole value (within the exact-integer range), as an integer: what
/// `JSON.stringify` prints for it.
pub fn whole_float(number: &serde_json::Number) -> Option<i64> {
    let float = number.as_f64().filter(|_| number.is_f64())?;
    (float.is_finite() && float.fract() == 0.0 && float.abs() < 9.007_199_254_740_992e15)
        .then_some(float as i64)
}

/// A JSON value serialised with whole floats as integers, without copying it first.
struct Normalised<'a>(&'a Value);

impl Serialize for Normalised<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Number(number) => match whole_float(number) {
                Some(whole) => serializer.serialize_i64(whole),
                None => number.serialize(serializer),
            },
            Value::Array(items) => serializer.collect_seq(items.iter().map(Normalised)),
            Value::Object(map) => {
                serializer.collect_map(map.iter().map(|(key, value)| (key, Normalised(value))))
            }
            other => other.serialize(serializer),
        }
    }
}

/// The envelope's fields in declaration order, borrowing everything.
#[derive(Serialize)]
struct EnvelopeView<'a> {
    ok: bool,
    command: &'a str,
    root: &'a str,
    data: Normalised<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Normalised<'a>>,
    warnings: &'a [String],
    suggestions: Normalised<'a>,
    stats: Normalised<'a>,
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
}

/// The 2-space pretty JSON text of an envelope plus a newline, with whole floats printed as
/// integers as `JSON.stringify` does (a float `3.0` would otherwise print as `3.0`). Serialised
/// once: `data` and `stats` (the large parts) are walked in place; the small `error` and
/// `suggestions` parts are copied to values first.
pub fn to_pretty_json(envelope: &Envelope) -> String {
    let error = envelope
        .error
        .as_ref()
        .map(|body| serde_json::to_value(body).unwrap_or(Value::Null));
    let suggestions = serde_json::to_value(&envelope.suggestions).unwrap_or(Value::Null);
    let view = EnvelopeView {
        ok: envelope.ok,
        command: &envelope.command,
        root: &envelope.root,
        data: Normalised(&envelope.data),
        error: error.as_ref().map(Normalised),
        warnings: &envelope.warnings,
        suggestions: Normalised(&suggestions),
        stats: Normalised(&envelope.stats),
        schema_version: envelope.schema_version,
    };
    let mut text = serde_json::to_string_pretty(&view).unwrap_or_default();
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn query_match_key_order_and_absent_fields() {
        let symbol = QueryMatch {
            file: "a.ts".into(),
            line: Some(3),
            kind: Some(crate::SymbolKind::Function),
            symbol: Some("go".into()),
            signature: Some("function go()".into()),
            score: 1435.0,
            matched_on: vec!["name:go".into()],
            suggested_command: "ace inspect a.ts --symbol go".into(),
            match_type: MatchType::Symbol,
            primary_reason: "prefix",
            reasons: vec!["prefix-name"],
            matched_tokens: vec!["go".into()],
            matched_semantic_tokens: 1,
            total_semantic_tokens: 1,
            lexical_score: Some(1435.0),
            lexical_rank: None,
            dense_rank: None,
            dense_similarity: None,
        };
        assert_eq!(
            serde_json::to_string(&symbol).unwrap(),
            r#"{"file":"a.ts","line":3,"kind":"function","symbol":"go","signature":"function go()","score":1435.0,"matchedOn":["name:go"],"suggestedCommand":"ace inspect a.ts --symbol go","matchType":"symbol","primaryReason":"prefix","reasons":["prefix-name"],"matchedTokens":["go"],"matchedSemanticTokens":1,"totalSemanticTokens":1,"lexicalScore":1435.0}"#
        );
        let file = QueryMatch {
            line: None,
            kind: None,
            symbol: None,
            signature: None,
            lexical_score: None,
            match_type: MatchType::File,
            ..symbol
        };
        let text = serde_json::to_string(&file).unwrap();
        assert!(text.starts_with(r#"{"file":"a.ts","score":1435.0,"matchedOn""#));
        assert!(text.contains(r#""matchType":"file""#));
        assert!(!text.contains("lexical"));
        assert_eq!(QueryMode::Lexical.as_str(), "lexical");
        assert_eq!(
            serde_json::to_string(&QueryMode::Hybrid).unwrap(),
            "\"hybrid\""
        );
    }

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
