//! Typed requests: what the front end hands to the commands. Values are kept raw (strings) so the
//! commands validate them in the oracle's order and produce the oracle's error messages.

/// Flags that apply to every command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlobalOptions {
    /// `--json` (true unless the last value is absent or exactly `"false"`).
    pub json: bool,
    /// `--quiet`.
    pub quiet: bool,
    /// `--root`, last value wins; empty is treated as absent.
    pub root: Option<String>,
}

/// `inspect <file> [--level L] [--symbol s]... [--symbols a,b] [--kinds k]...`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InspectRequest {
    pub file: Option<String>,
    pub level: Option<String>,
    /// Every `--symbol` value and every comma-separated `--symbols` entry, in order.
    pub symbols: Vec<String>,
    /// Kind names from `--kinds` (split on `,`) then `--kind` (not split), trimmed and lower-cased;
    /// the command validates them.
    pub kinds: Vec<String>,
}

/// `locate <query>`, `search <query>` share these fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryRequest {
    pub query: Option<String>,
    pub exact: bool,
    pub from: Option<String>,
    pub kinds: Vec<String>,
    /// Raw `--max`; the command validates it (default 20).
    pub max: Option<String>,
}

/// `refs <symbol>`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefsRequest {
    pub symbol: Option<String>,
    pub exact: bool,
    pub from: Option<String>,
}

/// `ls [dir] [--tree]`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LsRequest {
    pub dir: Option<String>,
    pub tree: bool,
}

/// One parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Help text; `command` is set for `ace <command> --help`.
    Help {
        command: Option<String>,
    },
    Inspect(InspectRequest),
    Locate(QueryRequest),
    Search(QueryRequest),
    Refs(RefsRequest),
    Ls(LsRequest),
    Stats,
    /// Hidden: `ace debug dump-index`, prints the `ace-index-dump/1` shape.
    DumpIndex,
}

/// A command with its global options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub global: GlobalOptions,
    pub command: Command,
}
