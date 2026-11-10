//! C/C++ macro rules. Packet P2. Contract: `plans/rust-port/contracts/macros.md`.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MacroMode {
    /// `NAME`
    Empty,
    /// `NAME()`
    EmptyCall,
    /// `NAME(=)`
    Identity,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MacroRule {
    pub name: String,
    pub mode: MacroMode,
}

/// `.ace.json` could not be used (invalid JSON, wrong shape, or a bad entry); the message is the oracle's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

pub fn parse_macro_spec(spec: &str) -> Option<MacroRule> {
    let _ = spec;
    unimplemented!("packet P2")
}
pub fn format_macro_spec(rule: &MacroRule) -> String {
    let _ = rule;
    unimplemented!("packet P2")
}
/// Rules from `<root>/.ace.json` `ignoreMacros`.
pub fn load_macro_config(root: &Path) -> Result<Vec<MacroRule>, ConfigError> {
    let _ = root;
    unimplemented!("packet P2")
}
/// Rules scanned from one source file's `#define` lines.
pub fn seed_macro_rules(source: &str) -> Vec<MacroRule> {
    let _ = source;
    unimplemented!("packet P2")
}
/// Earlier lists win by name; within a list identity beats empty-call beats empty; sorted by code point.
pub fn merge_macro_rules(lists: &[Vec<MacroRule>]) -> Vec<MacroRule> {
    let _ = lists;
    unimplemented!("packet P2")
}
/// The merged rules formatted and joined with `,`.
pub fn macro_rules_key(rules: &[MacroRule]) -> String {
    let _ = rules;
    unimplemented!("packet P2")
}
/// Blanks matching macro uses, keeping every UTF-16 column (an astral character becomes two spaces).
pub fn strip_macros(source: &str, rules: &[MacroRule]) -> String {
    let _ = (source, rules);
    unimplemented!("packet P2")
}
