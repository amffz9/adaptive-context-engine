//! Typed requests: what the front end hands to the commands. Values are kept raw (strings) so the
//! commands validate them in a fixed order and produce their own error messages.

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

/// `inspect <file> [more files...] [--level L] [--symbol s]... [--symbols a,b] [--kinds k]...`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InspectRequest {
    pub file: Option<String>,
    /// Files after the first, in order: each gets its own section, with the same flags.
    pub more: Vec<String>,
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
    /// `search --all`: keep the weak matches an exact-name hit would hide.
    pub all: bool,
    pub from: Option<String>,
    pub kinds: Vec<String>,
    /// Raw `--max`; the command validates it (default 20).
    pub max: Option<String>,
    /// `--in` values: keep only results under these paths or matching these globs.
    pub within: Vec<String>,
}

/// `query <text>`. Values stay raw; the command validates them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryTextRequest {
    /// First positional; `""` counts as absent.
    pub query: Option<String>,
    pub exact: bool,
    pub symbols_only: bool,
    pub files_only: bool,
    pub no_embed: bool,
    pub embed_only: bool,
    pub explain: bool,
    /// `--from`, last value; `""` counts as absent.
    pub from: Option<String>,
    /// Kind names from `--kinds` (split on `,`) then `--kind`, trimmed and lower-cased.
    pub kinds: Vec<String>,
    /// The last raw `--max` value, with `Some("")` kept: `--max=` is explicit (it turns the score
    /// cutoff off) while the value itself falls back to 5.
    pub max: Option<String>,
    /// The last `--device` value (device used to embed the query), raw.
    pub device: Option<String>,
}

/// `refs <symbol>`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefsRequest {
    pub symbol: Option<String>,
    pub exact: bool,
    pub from: Option<String>,
    /// `--all`: keep partial-name matches when exact-name ones exist.
    pub all: bool,
    /// `--in` values.
    pub within: Vec<String>,
    /// Names after the first: each gets its own section.
    pub more: Vec<String>,
}

/// `grep <text> [--regex] [--ignore-case] [-C N | -A N | -B N] [--count | --compact] [--max N] [--from path]`: lines of the
/// indexed files holding the text, each with its enclosing symbol.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrepRequest {
    pub pattern: Option<String>,
    pub regex: bool,
    pub ignore_case: bool,
    pub max: Option<String>,
    pub from: Option<String>,
    /// `--in` values.
    pub within: Vec<String>,
    /// `-C`/`--context`, `-B`/`--before-context`, `-A`/`--after-context` values, raw: the
    /// command validates them.
    pub context: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    /// `--count` (`-c`): only how many lines match, per file.
    pub count: bool,
    /// `--compact`: one line per match, without its enclosing definition.
    pub compact: bool,
}

/// `ls [dir] [--tree]`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LsRequest {
    pub dir: Option<String>,
    pub tree: bool,
}

/// `cache <action> [--all] [--older-than <N>d] [--root <path>]`. Values stay raw: the command
/// validates them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheRequest {
    /// Every positional after `cache` (exactly one is valid).
    pub positionals: Vec<String>,
    /// `--all` (`hasFlag`: present and the last value is not `"false"`).
    pub all: bool,
    /// The last `--older-than` value, `Some("")` kept.
    pub older_than: Option<String>,
    /// The last `--root` value; `""` counts as absent.
    pub root: Option<String>,
}

/// `embed [--model <name>] [--force]`. Positionals are kept so the command rejects them after
/// indexing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmbedRequest {
    /// Every positional after `embed` (none is valid).
    pub positionals: Vec<String>,
    /// The last `--model` value, `Some("")` kept (`--model=` skips `.ace.json`).
    pub model: Option<String>,
    /// `--force` (`hasFlag`: present and the last value is not `"false"`).
    pub force: bool,
    /// The last `--device` value, raw.
    pub device: Option<String>,
    /// The last `--dtype` value, raw.
    pub dtype: Option<String>,
    /// The last `--batch-size` value, raw (`N` or `auto`).
    pub batch_size: Option<String>,
    /// The last `--write-batch-size` value, raw.
    pub write_batch_size: Option<String>,
    /// `--profile`.
    pub profile: bool,
}

/// `uninit [--root <path>] [--force]`: remove the root's index (in repo-local mode all of
/// `<root>/.ace/`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninitRequest {
    /// The last `--root` value; `""` counts as absent.
    pub root: Option<String>,
    /// `--force`: a host cancels a long command running on the index instead of refusing.
    pub force: bool,
}

/// `benchmark [--model <name>] [--device <list>]... [--dtype <list>]... [--batch-size <list>]...
/// [--sample-size N]`: flags may repeat and hold comma- or space-separated lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BenchmarkRequest {
    pub positionals: Vec<String>,
    pub model: Option<String>,
    /// Every `--device` value, raw.
    pub devices: Vec<String>,
    pub dtypes: Vec<String>,
    pub batch_sizes: Vec<String>,
    pub sample_size: Option<String>,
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
    /// `grep <text>`.
    Grep(GrepRequest),
    Query(QueryTextRequest),
    Ls(LsRequest),
    Stats,
    /// `reindex` (no positionals, no command flags; `--root` is global).
    Reindex,
    Cache(CacheRequest),
    /// `uninit`: remove the root's index.
    Uninit(UninitRequest),
    /// `embed`: index, then embed every pending symbol.
    Embed(EmbedRequest),
    /// `benchmark`: time embedding devices, dtypes and batch sizes on an indexed sample.
    Benchmark(BenchmarkRequest),
    /// Hidden: `ace debug dump-index`, prints the `ace-index-dump/1` shape.
    DumpIndex,
}

impl Command {
    /// The command's name on the command line (`debug` for `debug dump-index`).
    pub fn name(&self) -> &'static str {
        match self {
            Command::Help { .. } => "help",
            Command::Inspect(_) => "inspect",
            Command::Locate(_) => "locate",
            Command::Search(_) => "search",
            Command::Refs(_) => "refs",
            Command::Grep(_) => "grep",
            Command::Query(_) => "query",
            Command::Ls(_) => "ls",
            Command::Stats => "stats",
            Command::Reindex => "reindex",
            Command::Cache(_) => "cache",
            Command::Uninit(_) => "uninit",
            Command::Embed(_) => "embed",
            Command::Benchmark(_) => "benchmark",
            Command::DumpIndex => "debug",
        }
    }
}

/// A command with its global options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub global: GlobalOptions,
    pub command: Command,
}
