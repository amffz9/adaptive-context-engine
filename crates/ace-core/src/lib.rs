//! Domain: symbol, import, reference and file types, shared by every other crate.
//!
//! This crate does no I/O beyond reading the clock ([`now_ms`]) and depends on nothing but `serde`. Field names serialise as the
//! envelope and index-dump formats spell them.

// Library code returns errors and leaves printing to the front end (docs/code-standards.md).
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

pub mod body;
pub mod embedding;
pub mod envelope;
pub mod extensions;
pub mod relevance;
pub mod request;
pub mod text;
pub mod work;

use serde::{Deserialize, Serialize};

/// Milliseconds since the Unix epoch (0 before it, `i64::MAX` past the end of `i64`).
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// What a symbol is. Serialised in lower case, as in `VALID_SYMBOL_KINDS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolKind {
    Function,
    Class,
    Method,
    Property,
    Component,
    Element,
    Interface,
    Type,
    Enum,
    Selector,
    Variable,
    Constant,
    Struct,
    Trait,
    Impl,
    Namespace,
    Macro,
}

impl SymbolKind {
    /// Every kind, in the order error messages list them.
    pub const ALL: [SymbolKind; 17] = [
        SymbolKind::Function,
        SymbolKind::Class,
        SymbolKind::Method,
        SymbolKind::Property,
        SymbolKind::Component,
        SymbolKind::Element,
        SymbolKind::Interface,
        SymbolKind::Type,
        SymbolKind::Enum,
        SymbolKind::Selector,
        SymbolKind::Variable,
        SymbolKind::Constant,
        SymbolKind::Struct,
        SymbolKind::Trait,
        SymbolKind::Impl,
        SymbolKind::Namespace,
        SymbolKind::Macro,
    ];

    /// The lower-case name used in output and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Class => "class",
            SymbolKind::Method => "method",
            SymbolKind::Property => "property",
            SymbolKind::Component => "component",
            SymbolKind::Element => "element",
            SymbolKind::Interface => "interface",
            SymbolKind::Type => "type",
            SymbolKind::Enum => "enum",
            SymbolKind::Selector => "selector",
            SymbolKind::Variable => "variable",
            SymbolKind::Constant => "constant",
            SymbolKind::Struct => "struct",
            SymbolKind::Trait => "trait",
            SymbolKind::Impl => "impl",
            SymbolKind::Namespace => "namespace",
            SymbolKind::Macro => "macro",
        }
    }

    /// Parses a lower-case kind name.
    pub fn parse(name: &str) -> Option<SymbolKind> {
        SymbolKind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == name)
    }
}

/// One declaration found in a file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolInfo {
    /// Index row id. Set only when read back from the store; never set by extraction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub name: String,
    pub kind: SymbolKind,
    pub line_start: u32,
    pub line_end: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_comment: Option<String>,
    pub signature: String,
    pub tokens: u32,
    pub signature_tokens: u32,
    pub children: Vec<String>,
    pub exported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// How one name was brought in by an import or re-export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportBindingKind {
    Default,
    Named,
    Namespace,
    SideEffect,
    Other,
}

/// A structured JavaScript or TypeScript import binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBinding {
    pub imported_name: String,
    pub local_name: String,
    pub line: u32,
    pub column: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_column: Option<u32>,
    pub kind: ImportBindingKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_only: Option<bool>,
}

/// One import statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportInfo {
    pub source: String,
    pub names: Vec<String>,
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<Vec<ImportBinding>>,
}

/// What kind of place a name was mentioned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReferenceKind {
    Import,
    Export,
    Usage,
    Member,
}

/// One mention of a name. `column` is 1-based, counted in UTF-16 code units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceInfo {
    pub kind: ReferenceKind,
    pub name: String,
    pub line: u32,
    pub column: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_symbol: Option<String>,
}

/// Everything the index knows about one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileIndex {
    pub file_path: String,
    pub relative_path: String,
    pub file_hash: String,
    pub total_tokens: u32,
    pub symbols: Vec<SymbolInfo>,
    pub imports: Vec<ImportInfo>,
    pub references: Vec<ReferenceInfo>,
    pub last_indexed: i64,
    /// False for files ace indexed for their token count only (no language to extract from).
    #[serde(default = "parsed_default")]
    pub parsed: bool,
}

fn parsed_default() -> bool {
    true
}

/// How much of a file `inspect` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetrievalLevel {
    L0,
    L1,
    L2,
    L3,
}

/// Token estimate used for every budget: `ceil(UTF-16 length / 3.5)`, and 0 for empty text.
pub fn estimate_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let units = text.encode_utf16().count();
    // ceil(units / 3.5) == ceil(2 * units / 7), in integers.
    (2 * units).div_ceil(7) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_and_match_the_oracle_order() {
        let names: Vec<_> = SymbolKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "function",
                "class",
                "method",
                "property",
                "component",
                "element",
                "interface",
                "type",
                "enum",
                "selector",
                "variable",
                "constant",
                "struct",
                "trait",
                "impl",
                "namespace",
                "macro"
            ]
        );
        for kind in SymbolKind::ALL {
            assert_eq!(SymbolKind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_string(&kind).unwrap(),
                format!("\"{}\"", kind.as_str())
            );
        }
        assert_eq!(SymbolKind::parse("nope"), None);
    }

    #[test]
    fn token_estimate_matches_ceil_of_length_over_3_5() {
        assert_eq!(estimate_tokens(""), 0);
        for units in 1..200usize {
            let text = "a".repeat(units);
            assert_eq!(
                estimate_tokens(&text),
                (units as f64 / 3.5).ceil() as u32,
                "{units}"
            );
        }
        // Astral characters count as two UTF-16 code units, like JavaScript's `.length`.
        assert_eq!(estimate_tokens("\u{1F600}"), 1);
        assert_eq!(estimate_tokens("\u{1F600}\u{1F600}"), 2);
    }

    #[test]
    fn symbol_serialises_like_the_oracle_and_omits_absent_fields() {
        let symbol = SymbolInfo {
            id: None,
            name: "draw".into(),
            kind: SymbolKind::Method,
            line_start: 3,
            line_end: 9,
            doc_comment: None,
            signature: "draw(): void".into(),
            tokens: 12,
            signature_tokens: 4,
            children: vec![],
            exported: true,
            parent: Some("Widget".into()),
        };
        assert_eq!(
            serde_json::to_string(&symbol).unwrap(),
            r#"{"name":"draw","kind":"method","lineStart":3,"lineEnd":9,"signature":"draw(): void","tokens":12,"signatureTokens":4,"children":[],"exported":true,"parent":"Widget"}"#
        );
    }

    #[test]
    fn import_binding_kind_uses_the_oracle_spelling() {
        assert_eq!(
            serde_json::to_string(&ImportBindingKind::SideEffect).unwrap(),
            "\"side-effect\""
        );
    }
}
