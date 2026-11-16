//! Keeps the store equal to the tree. Packet P9.
//! Contract: `plans/rust-port/contracts/indexer-commands.md`.
//! Oracle: `src/index-store.ts` (`ensureMacroRules` 1014-1112, `indexProject` 1118-1225,
//! `indexFileContent` 1272-1446, `validateFile` 2381-2407).
//!
//! Flow of one `index_project` run: discover, stat sweep, then a *plan* from the committed state
//! (removed rows, macro-rule pass, which files changed). A plan with nothing to write returns
//! without taking the writer lock. Otherwise the per-root writer lock is taken, the plan is made
//! again from the committed state (another process may have done the work meanwhile), and the
//! files are processed on a pool of `ACE_THREADS` workers in chunks; one writer commits each
//! chunk in path order. A cold build (no rows, a macro-rule key change, or an extractor-version
//! change) is one bulk transaction; an incremental update commits one transaction per chunk.

use ace_core::body::FileBody;
use ace_core::deviation::{self, Deviation};
use ace_core::envelope::{CliError, ErrorCode};
use ace_core::extensions::{C_FAMILY_EXTENSIONS, extension_of};
use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo, estimate_tokens};
use ace_lang::macros::{
    MacroRule, format_macro_spec, load_macro_config, macro_rules_key, merge_macro_rules,
    parse_macro_spec, seed_macro_rules,
};
use ace_store::{FileRecord, FileStamp, Store, StoreError};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use crate::discovery::{self, FileStat};

/// Meta value for `referenceExtractorVersion` (this build's own constant; `ace.db` is its own file).
pub const REFERENCE_EXTRACTOR_VERSION: &str = "7";
/// Meta value for `symbolExtractorVersion`.
pub const SYMBOL_EXTRACTOR_VERSION: &str = "9";

/// The reference extractor version recorded and compared for the current compatibility mode
/// (`<base>+compat:<mask>` when an extraction deviation is off, so the modes never share rows).
fn reference_version() -> String {
    deviation::extractor_version(REFERENCE_EXTRACTOR_VERSION)
}

/// The symbol extractor version for the current compatibility mode.
fn symbol_version() -> String {
    deviation::extractor_version(SYMBOL_EXTRACTOR_VERSION)
}

const META_REFERENCE_VERSION: &str = "referenceExtractorVersion";
const META_SYMBOL_VERSION: &str = "symbolExtractorVersion";
const META_MACRO_RULES: &str = "macroRules";
const META_MACRO_SNAPSHOT: &str = "macroSourceSnapshot";
/// Candidates that produced no row, as `[[relativePath, mtimeBits, size]]`.
const META_DROPPED: &str = "droppedCandidates";

/// Relative path to (mtime as `f64` bits, size) of candidates known to produce no row (binary,
/// minified, generated, unparseable). Without it such a file would count as dirty on every
/// command: the writer lock taken, the plan made twice and the file read again.
type Dropped = HashMap<String, (u64, u64)>;

fn parse_dropped(text: Option<&str>) -> Dropped {
    let mut out = Dropped::new();
    let Some(Value::Array(entries)) = text.and_then(|t| serde_json::from_str::<Value>(t).ok())
    else {
        return out;
    };
    for entry in entries {
        if let (Some(path), Some(bits), Some(size)) = (
            entry.get(0).and_then(Value::as_str),
            entry.get(1).and_then(Value::as_u64),
            entry.get(2).and_then(Value::as_u64),
        ) {
            out.insert(path.to_string(), (bits, size));
        }
    }
    out
}

fn format_dropped(dropped: &Dropped) -> String {
    let mut entries: Vec<(&String, &(u64, u64))> = dropped.iter().collect();
    entries.sort();
    Value::Array(
        entries
            .into_iter()
            .map(|(path, (bits, size))| json!([path, bits, size]))
            .collect(),
    )
    .to_string()
}

fn is_known_dropped(dropped: &Dropped, candidate: &Candidate) -> bool {
    dropped
        .get(&candidate.relative)
        .is_some_and(|(bits, size)| {
            *bits == candidate.mtime_ms.to_bits() && *size == candidate.size
        })
}

/// The 8,000-byte NUL sniff (`fileLooksBinary`).
const BINARY_SNIFF_BYTES: usize = 8000;

/// What one `index_project` run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSummary {
    /// Files (re-)extracted and written.
    pub indexed: usize,
    /// File rows before the run (the oracle's `cachedCount`, printed as `(C cached)`). Deviation
    /// `M32`: the files whose stored row was reused without re-extraction (unchanged, or only
    /// their mtime and size refreshed); for a rebuild, those a normal run would have reused.
    pub cached: usize,
    /// Files a normal run would have (re-)extracted: equal to `indexed` for [`IndexMode::Normal`];
    /// for [`IndexMode::Rebuild`] the files that were new or changed against the previous index
    /// (all of them when the previous index was invalidated), so `reindex` can report the
    /// oracle's first-pass `[ace] indexed N files` line without indexing twice.
    pub changed: usize,
    pub skipped: usize,
    pub removed: usize,
    pub elapsed_ms: u64,
    /// The macro rules in force (empty when the root has no C-family macros).
    pub macro_rules: Vec<MacroRule>,
}

/// Progress and notices go through this, so the front end decides what reaches stderr.
pub trait IndexHooks {
    /// Called before each file a full validation checks (`onIndexProgress`).
    fn progress(&mut self, done: usize, total: usize);
    /// Another process holds the writer lock; this one waits.
    fn writer_wait(&mut self);
    /// The resolved project root, as soon as it is known (commands call this).
    fn root(&mut self, _root: &Path) {}
    /// A command's index run finished with `indexed > 0` (`[ace] indexed N files (C cached) in Tms`).
    fn indexed(&mut self, _summary: &IndexSummary) {}
    /// One `ACE_TRACE_STAGES` line.
    fn trace(&mut self, line: &str) {
        eprintln!("{line}");
    }
    /// A command's informational stderr line (e.g. `query`'s "run ace embed" notice); suppressed
    /// under `--quiet` by the implementation. Default: dropped.
    fn notice(&mut self, _line: &str) {}
    /// Whether [`IndexHooks::notice`] lines reach the user (`false` under `--quiet`). Commands that
    /// show a notice only once (deviation `Q10`) record it as shown only when this is true.
    fn shows_notices(&self) -> bool {
        false
    }
    /// `ace embed` progress after each committed batch (`Embedding <done>/<total>…`). Default:
    /// dropped.
    fn embed_progress(&mut self, _done: usize, _total: usize) {}
}

/// `ACE_PROGRESS_INTERVAL_MS` fallback for `embed` progress (indexing uses 5000).
pub const EMBED_PROGRESS_FALLBACK_MS: f64 = 2000.0;

/// The stderr lines of a command (`indexProgress` and `getStore` in `src/engine.ts`): throttled
/// progress, the `indexed` summary, the writer-wait notice and trace lines. `--quiet` suppresses
/// all but the `ACE_TRACE_STAGES` line. One value per process: both passes share the throttle.
#[derive(Debug)]
pub struct StderrHooks<W: std::io::Write = std::io::Stderr> {
    quiet: bool,
    /// The resolved project root once the command has found it (progress label, error envelopes).
    pub label: Option<String>,
    interval: std::time::Duration,
    last: Instant,
    /// `embed` progress throttle; the first line always prints (the oracle's `lastReport = 0`).
    embed_interval: std::time::Duration,
    embed_last: Option<Instant>,
    out: W,
}

impl StderrHooks<std::io::Stderr> {
    /// Hooks writing to the process's stderr.
    pub fn stderr(quiet: bool, interval: std::time::Duration) -> Self {
        StderrHooks::new(quiet, interval, std::io::stderr())
    }
}

impl<W: std::io::Write> StderrHooks<W> {
    /// The throttle clock starts now (the oracle starts it when the hooks are made).
    pub fn new(quiet: bool, interval: std::time::Duration, out: W) -> Self {
        StderrHooks {
            quiet,
            label: None,
            interval,
            last: Instant::now(),
            embed_interval: std::time::Duration::from_millis(EMBED_PROGRESS_FALLBACK_MS as u64),
            embed_last: None,
            out,
        }
    }

    /// Sets the `embed` progress interval (default [`EMBED_PROGRESS_FALLBACK_MS`]).
    pub fn with_embed_interval(mut self, interval: std::time::Duration) -> Self {
        self.embed_interval = interval;
        self
    }

    /// The writer (tests read what was written).
    pub fn into_inner(self) -> W {
        self.out
    }

    fn note(&mut self, text: &str) {
        // A closed stderr must not fail the command.
        let _ = writeln!(self.out, "{text}");
    }
}

impl<W: std::io::Write> IndexHooks for StderrHooks<W> {
    fn progress(&mut self, done: usize, total: usize) {
        if self.quiet {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last) < self.interval {
            return;
        }
        self.last = now;
        let line = format!(
            "[ace] indexing {}: {done}/{total} files\u{2026}",
            self.label.as_deref().unwrap_or("")
        );
        self.note(&line);
    }

    fn writer_wait(&mut self) {
        if !self.quiet {
            self.note("[ace] another ace process is updating this index; waiting for it to finish");
        }
    }

    fn root(&mut self, root: &Path) {
        self.label = Some(root.to_string_lossy().into_owned());
    }

    fn indexed(&mut self, summary: &IndexSummary) {
        if !self.quiet && summary.indexed > 0 {
            let line = format!(
                "[ace] indexed {} files ({} cached) in {}ms",
                summary.indexed, summary.cached, summary.elapsed_ms
            );
            self.note(&line);
        }
    }

    fn trace(&mut self, line: &str) {
        self.note(line);
    }

    fn notice(&mut self, line: &str) {
        if !self.quiet {
            self.note(line);
        }
    }

    fn shows_notices(&self) -> bool {
        !self.quiet
    }

    fn embed_progress(&mut self, done: usize, total: usize) {
        if self.quiet {
            return;
        }
        let now = Instant::now();
        if done < total
            && self
                .embed_last
                .is_some_and(|last| now.duration_since(last) < self.embed_interval)
        {
            return;
        }
        self.embed_last = Some(now);
        self.note(&format!("Embedding {done}/{total}\u{2026}"));
    }
}

/// `progressInterval`: `ACE_PROGRESS_INTERVAL_MS` read with JavaScript `Number()` rules, used when
/// set, finite and at least 0; otherwise `fallback_ms` (5000 for indexing, 2000 for `embed`).
pub fn progress_interval(value: Option<&str>, fallback_ms: f64) -> std::time::Duration {
    let ms = value
        .map(ace_core::text::js_number)
        .filter(|ms| ms.is_finite() && *ms >= 0.0)
        .unwrap_or(fallback_ms);
    std::time::Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(std::time::Duration::MAX)
}

/// Whether a run brings the index up to date or rebuilds it from nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexMode {
    /// Write only what changed (bulk when the index is empty or invalidated).
    #[default]
    Normal,
    /// `reindex`: take the writer lock, then re-read, re-hash and re-extract every candidate in
    /// one bulk transaction (old rows stay visible to readers until the commit).
    Rebuild,
}

/// Hooks that do nothing (tests, internal callers).
#[derive(Debug, Default)]
pub struct NoHooks;

impl IndexHooks for NoHooks {
    fn progress(&mut self, _done: usize, _total: usize) {}
    fn writer_wait(&mut self) {}
    fn trace(&mut self, _line: &str) {}
}

/// Settings read from the environment by the commands (`ACE_THREADS`, `ACE_TRACE_STAGES`).
#[derive(Debug, Clone)]
pub struct IndexOptions {
    pub threads: usize,
    pub trace: bool,
}

impl IndexOptions {
    /// `ACE_THREADS` (default all cores) and `ACE_TRACE_STAGES=1` from the process environment.
    pub fn from_env() -> Self {
        IndexOptions {
            threads: crate::location::worker_count(std::env::var("ACE_THREADS").ok().as_deref()),
            trace: std::env::var("ACE_TRACE_STAGES").ok().as_deref() == Some("1"),
        }
    }
}

impl Default for IndexOptions {
    fn default() -> Self {
        IndexOptions {
            threads: crate::location::worker_count(None),
            trace: false,
        }
    }
}

fn internal(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Internal, message)
}

fn store_error(error: StoreError) -> CliError {
    internal(error.to_string())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn millis(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// Node `path.relative(from, to)` for two absolute, normalised paths, with `/` separators.
pub(crate) fn node_relative(from: &Path, to: &Path) -> String {
    let parts = |path: &Path| -> Vec<String> {
        path.components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    };
    let from_parts = parts(from);
    let to_parts = parts(to);
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut out: Vec<String> = vec!["..".to_string(); from_parts.len() - common];
    out.extend(to_parts[common..].iter().cloned());
    out.join("/")
}

/// `node_relative(root, path)` for a discovered path, by prefix strip. Discovery
/// builds every path as `root` joined with entry names, so the path is `root + "/" + relative`
/// byte for byte and the relative form is the rest (lossily decoded, as `node_relative` decodes
/// each component). Anything else (no such prefix, an empty or doubled separator) takes the
/// component walk.
fn discovered_relative(root: &Path, path: &Path, root_prefix: &[u8]) -> String {
    if !crate::platform::SEPARATOR_IS_SLASH {
        return node_relative(root, path);
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    if let Some(rest) = bytes.strip_prefix(root_prefix)
        && !rest.is_empty()
        && !rest.starts_with(b"/")
        && !rest.ends_with(b"/")
        && !rest.windows(2).any(|pair| pair == b"//")
        && !rest
            .split(|byte| *byte == b'/')
            .any(|part| part == b"." || part == b"..")
    {
        return String::from_utf8_lossy(rest).into_owned();
    }
    node_relative(root, path)
}

/// `resolve(root, input)`: absolute, `.` and `..` folded (no symlinks resolved).
pub(crate) fn resolve_against(root: &Path, input: &str) -> PathBuf {
    discovery::resolve_path(&root.join(input))
}

/// `canonicalFilePath`: a path under the root is kept; anything else has its directory
/// canonicalised (a file symlink keeps its own name).
pub(crate) fn canonical_file_path(root: &Path, file: &Path) -> PathBuf {
    let absolute = discovery::resolve_path(file);
    if absolute.starts_with(root) {
        return absolute;
    }
    match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => crate::platform::canonicalize(parent)
            .map(|dir| dir.join(name))
            .unwrap_or(absolute),
        _ => absolute,
    }
}

fn is_c_family(extension: &str) -> bool {
    C_FAMILY_EXTENSIONS.contains(&extension)
}

/// Deviation `X4-body`: the words of the file's lines for the body index.
fn body_text(content: &str, symbols: Option<&[SymbolInfo]>) -> Option<FileBody> {
    if !deviation::active(Deviation::X4Body) {
        return None;
    }
    deviation::fired(Deviation::X4Body);
    Some(ace_core::body::file_body(content, symbols.unwrap_or(&[])))
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Content hash (a registered deviation: not the oracle's MD5 prefix).
fn hash_content(text: &str) -> String {
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(text.as_bytes()))
}

// ── Macro-rule pass ──────────────────────────────────────────────

struct SnapshotEntry {
    mtime_ms: f64,
    size: u64,
    rules: Vec<MacroRule>,
}

fn parse_snapshot(text: Option<&str>) -> HashMap<String, SnapshotEntry> {
    let mut out = HashMap::new();
    let Some(Value::Object(map)) = text.and_then(|t| serde_json::from_str::<Value>(t).ok()) else {
        return out;
    };
    for (path, value) in map {
        let (Some(mtime_ms), Some(size), Some(rules)) = (
            value.get("mtimeMs").and_then(Value::as_f64),
            value.get("size").and_then(Value::as_u64),
            value.get("rules").and_then(Value::as_array),
        ) else {
            continue;
        };
        let rules: Option<Vec<MacroRule>> = rules
            .iter()
            .map(|rule| rule.as_str().and_then(parse_macro_spec))
            .collect();
        if let Some(rules) = rules {
            out.insert(
                path,
                SnapshotEntry {
                    mtime_ms,
                    size,
                    rules,
                },
            );
        }
    }
    out
}

/// The outcome of the macro-rule pass: rules, their key, and the snapshot text to store.
struct MacroPass {
    rules: Vec<MacroRule>,
    key: String,
    snapshot_text: String,
}

/// `ensureMacroRules`: configured rules merged with the rules seeded from every C-family file's
/// `#define`s; headers whose mtime and size match the stored snapshot are not re-read.
fn macro_pass(
    root: &Path,
    candidates: &[Candidate],
    stored_snapshot: Option<&str>,
    pool: &rayon::ThreadPool,
) -> Result<MacroPass, CliError> {
    let configured = load_macro_config(root).map_err(|error| internal(error.0))?;
    let stored = parse_snapshot(stored_snapshot);
    // Candidates are in code-point order of the whole path already (discovery order).
    let headers: Vec<&Candidate> = candidates
        .iter()
        .filter(|candidate| is_c_family(&candidate.extension))
        .collect();
    let scanned: Vec<Option<(String, SnapshotEntry)>> = pool.install(|| {
        headers
            .par_iter()
            .map(|candidate| {
                let key = candidate.absolute.clone();
                if let Some(cached) = stored.get(&key)
                    && cached.mtime_ms == candidate.mtime_ms
                    && cached.size == candidate.size
                {
                    return Some((
                        key,
                        SnapshotEntry {
                            mtime_ms: cached.mtime_ms,
                            size: cached.size,
                            rules: cached.rules.clone(),
                        },
                    ));
                }
                let bytes = std::fs::read(&candidate.path).ok()?;
                let content = String::from_utf8_lossy(&bytes);
                let rules = if content.contains("#define") {
                    seed_macro_rules(&content)
                } else {
                    Vec::new()
                };
                Some((
                    key,
                    SnapshotEntry {
                        mtime_ms: candidate.mtime_ms,
                        size: candidate.size,
                        rules,
                    },
                ))
            })
            .collect()
    });
    let mut seeded = Vec::new();
    let mut snapshot = Map::new();
    for (path, entry) in scanned.into_iter().flatten() {
        let rules: Vec<Value> = entry
            .rules
            .iter()
            .map(|rule| Value::String(format_macro_spec(rule)))
            .collect();
        snapshot.insert(
            path,
            json!({"mtimeMs": entry.mtime_ms, "size": entry.size, "rules": rules}),
        );
        seeded.extend(entry.rules);
    }
    let rules = merge_macro_rules(&[configured, seeded]);
    let key = macro_rules_key(&rules);
    Ok(MacroPass {
        rules,
        key,
        snapshot_text: Value::Object(snapshot).to_string(),
    })
}

// ── Planning ─────────────────────────────────────────────────────

/// One discovered regular file.
#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    absolute: String,
    relative: String,
    extension: String,
    mtime_ms: f64,
    size: u64,
}

/// What the committed state says must be done.
struct Plan {
    stamps: HashMap<String, FileStamp>,
    removed: Vec<String>,
    macros: MacroPass,
    snapshot_changed: bool,
    key_changed: bool,
    versions_ok: bool,
    /// Rows exist and are all invalidated, or there are none: one bulk transaction.
    bulk: bool,
    /// Some file may need reading (no row, or mtime or size changed).
    files_dirty: bool,
    /// The stored dropped-candidate map.
    dropped: Dropped,
    /// The stored text of that map.
    dropped_text: Option<String>,
    /// The calling thread's deviation state, carried into each extraction work item.
    deviations: deviation::Context,
}

impl Plan {
    fn needs_write(&self) -> bool {
        self.bulk
            || !self.removed.is_empty()
            || self.snapshot_changed
            || self.key_changed
            || !self.versions_ok
            || self.files_dirty
    }
}

fn make_plan(
    root: &Path,
    store: &Store,
    candidates: &[Candidate],
    live: &HashSet<String>,
    pool: &rayon::ThreadPool,
    known_rows: Option<Vec<FileStamp>>,
) -> Result<Plan, CliError> {
    let rows = match known_rows {
        Some(rows) => rows,
        None => store.all_files().map_err(store_error)?,
    };
    let dropped_text = store.get_meta(META_DROPPED).map_err(store_error)?;
    let dropped = parse_dropped(dropped_text.as_deref());
    let removed: Vec<String> = rows
        .iter()
        .filter(|row| !live.contains(&row.relative_path))
        .map(|row| row.relative_path.clone())
        .collect();
    let stored_snapshot = store.get_meta(META_MACRO_SNAPSHOT).map_err(store_error)?;
    let stored_key = store.get_meta(META_MACRO_RULES).map_err(store_error)?;
    let versions_ok = store
        .get_meta(META_REFERENCE_VERSION)
        .map_err(store_error)?
        .as_deref()
        == Some(reference_version().as_str())
        && store
            .get_meta(META_SYMBOL_VERSION)
            .map_err(store_error)?
            .as_deref()
            == Some(symbol_version().as_str());
    let macros = macro_pass(root, candidates, stored_snapshot.as_deref(), pool)?;
    let snapshot_changed = stored_snapshot.as_deref() != Some(macros.snapshot_text.as_str());
    let key_changed = stored_key.as_deref() != Some(macros.key.as_str());
    let stamps: HashMap<String, FileStamp> = rows
        .into_iter()
        .map(|row| (row.relative_path.clone(), row))
        .collect();
    let surviving = stamps.len() - removed.len();
    let bulk = surviving == 0 || key_changed || !versions_ok;
    let files_dirty = candidates
        .iter()
        .any(|candidate| match stamps.get(&candidate.relative) {
            Some(stamp) => stamp.mtime_ms != candidate.mtime_ms || stamp.size != candidate.size,
            None => !is_known_dropped(&dropped, candidate),
        });
    Ok(Plan {
        stamps,
        removed,
        macros,
        snapshot_changed,
        key_changed,
        versions_ok,
        bulk: bulk && (!candidates.is_empty() || surviving > 0 || key_changed || !versions_ok),
        files_dirty,
        dropped,
        dropped_text,
        deviations: deviation::context(),
    })
}

// ── Per-file work ────────────────────────────────────────────────

enum Outcome {
    /// mtime and size unchanged: nothing read.
    Unchanged,
    /// Binary, generated or minified: no row (an existing one is removed).
    Drop,
    /// Known from the stored map to produce no row; nothing read.
    KnownDrop,
    /// Same content: only mtime and size are stored.
    Touch { id: i64 },
    /// New or changed content.
    Insert(Box<Extracted>),
    /// The file could not be read (its row is kept).
    Failed(String),
}

struct Extracted {
    record: FileRecord,
    symbols: Vec<SymbolInfo>,
    imports: Vec<ImportInfo>,
    references: Vec<ReferenceInfo>,
}

#[derive(Default, Clone, Copy)]
struct WorkTimes {
    read_hash: f64,
    parse_extract: f64,
}

/// Reads a file's first 8,000 bytes; `None` when they hold a NUL, else the whole content.
fn read_unless_binary(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(BINARY_SNIFF_BYTES as u64)
        .read_to_end(&mut bytes)?;
    if discovery::looks_binary_bytes(&bytes) {
        return Ok(None);
    }
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn error_text(error: &std::io::Error) -> String {
    error.to_string()
}

fn process_file(
    candidate: &Candidate,
    existing: Option<&FileStamp>,
    force: bool,
    macro_rules: &[MacroRule],
    known_dropped: bool,
    deviations: &deviation::Context,
) -> (Outcome, WorkTimes) {
    let mut times = WorkTimes::default();
    if !force
        && let Some(stamp) = existing
        && stamp.mtime_ms == candidate.mtime_ms
        && stamp.size == candidate.size
    {
        return (Outcome::Unchanged, times);
    }
    if !force && existing.is_none() && known_dropped {
        return (Outcome::KnownDrop, times);
    }
    let started = Instant::now();
    let bytes = match read_unless_binary(&candidate.path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return (Outcome::Drop, times),
        Err(error) => {
            return (
                Outcome::Failed(format!("{}: {}", candidate.relative, error_text(&error))),
                times,
            );
        }
    };
    let content = String::from_utf8_lossy(&bytes);
    if discovery::is_generated_name(base_name(&candidate.absolute))
        || discovery::looks_minified(&candidate.extension, &content)
    {
        times.read_hash = millis(started);
        return (Outcome::Drop, times);
    }
    let hash = hash_content(&content);
    times.read_hash = millis(started);
    if !force
        && let Some(stamp) = existing
        && stamp.file_hash == hash
    {
        return (Outcome::Touch { id: stamp.id }, times);
    }
    let started = Instant::now();
    let rules: &[MacroRule] = if is_c_family(&candidate.extension) {
        macro_rules
    } else {
        &[]
    };
    let (extraction, body) = deviation::within(deviations, &candidate.relative, || {
        let extraction = ace_lang::extract(&candidate.extension, &content, rules);
        let body = body_text(&content, extraction.as_ref().map(|e| e.symbols.as_slice()));
        (extraction, body)
    });
    times.parse_extract = millis(started);
    // A file no language extracts from is still indexed, for its token count only.
    let parsed = extraction.is_some();
    let extraction = extraction.unwrap_or_default();
    let record = FileRecord {
        file_path: candidate.absolute.clone(),
        relative_path: candidate.relative.clone(),
        file_hash: hash,
        total_tokens: estimate_tokens(&content),
        mtime_ms: candidate.mtime_ms,
        size: candidate.size,
        last_indexed: now_ms(),
        parsed,
        body,
    };
    (
        Outcome::Insert(Box::new(Extracted {
            record,
            symbols: extraction.symbols,
            imports: extraction.imports,
            references: extraction.references,
        })),
        times,
    )
}

// ── Stage timing ─────────────────────────────────────────────────

#[derive(Default)]
struct Trace {
    discover: f64,
    stat_sweep: f64,
    macro_rules: f64,
    read_hash: f64,
    parse_extract: f64,
    load_rows: f64,
    build_indexes: f64,
    commit: f64,
    process_wall: f64,
}

impl Trace {
    fn line(&self, mode: &str, threads: usize, files: usize, indexed: usize) -> String {
        let round = |value: f64| (value * 1000.0).round() / 1000.0;
        json!({
            "trace": "index-stages",
            "mode": mode,
            "threads": threads,
            "files": files,
            "indexed": indexed,
            "discover": round(self.discover),
            "stat_sweep": round(self.stat_sweep),
            "macro_rules": round(self.macro_rules),
            "read_hash": round(self.read_hash),
            "parse_extract": round(self.parse_extract),
            "load_rows": round(self.load_rows),
            "build_indexes": round(self.build_indexes),
            "commit": round(self.commit),
            "process_wall": round(self.process_wall),
        })
        .to_string()
    }
}

// ── index_project ────────────────────────────────────────────────

fn build_pool(threads: usize) -> Result<rayon::ThreadPool, CliError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .build()
        .map_err(|error| internal(format!("could not start the worker pool: {error}")))
}

/// Brings the index for `root` up to date (options from the environment).
pub fn index_project(
    root: &Path,
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
) -> Result<IndexSummary, CliError> {
    index_project_with(root, store, hooks, &IndexOptions::from_env())
}

/// Brings the index for `root` (canonical) up to date.
pub fn index_project_with(
    root: &Path,
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    options: &IndexOptions,
) -> Result<IndexSummary, CliError> {
    index_project_mode(root, store, hooks, options, IndexMode::Normal)
}

/// [`index_project_with`] in the given mode. `Rebuild` has the same discovery, stat sweep,
/// macro-rule pass, per-file filters, progress calls and meta rows as `Normal`, but always takes
/// the writer lock and writes every candidate again; per-file errors never fail it.
pub fn index_project_mode(
    root: &Path,
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    options: &IndexOptions,
    mode: IndexMode,
) -> Result<IndexSummary, CliError> {
    let rebuild = mode == IndexMode::Rebuild;
    let started = Instant::now();
    let mut trace = Trace::default();
    let pool = build_pool(options.threads)?;
    // Read once: the count here and the plan below both need the stamps.
    let mut first_rows = Some(store.all_files().map_err(store_error)?);
    let cached = first_rows.as_ref().map_or(0, Vec::len);

    let t = Instant::now();
    let respect_ignore_files = discovery::respects_ignore_files(root);
    if respect_ignore_files && discovery::inside_git_work_tree(root) {
        // `G1`: ignore files may have hidden files the oracle would have indexed.
        deviation::fired(Deviation::G1);
    }
    let discovered = pool
        .install(|| {
            if respect_ignore_files {
                discovery::discover_respecting_ignore_files(root)
            } else {
                discovery::discover(root)
            }
        })
        .map_err(|error| internal(error.to_string()))?;
    trace.discover = millis(t);

    let t = Instant::now();
    let stats = pool.install(|| discovery::stat_sweep(&discovered));
    trace.stat_sweep = millis(t);

    let mut root_prefix = root.as_os_str().as_encoded_bytes().to_vec();
    if root_prefix.last() != Some(&b'/') {
        root_prefix.push(b'/');
    }
    let mut candidates = Vec::with_capacity(discovered.len());
    let mut live: HashSet<String> = HashSet::with_capacity(discovered.len());
    let mut failures: Vec<String> = Vec::new();
    for (path, stat) in discovered.iter().zip(stats) {
        let absolute = path.to_string_lossy().into_owned();
        let relative = discovered_relative(root, path, &root_prefix);
        match stat {
            FileStat::File { mtime_ms, size } => {
                live.insert(relative.clone());
                candidates.push(Candidate {
                    extension: extension_of(&absolute),
                    path: path.clone(),
                    absolute,
                    relative,
                    mtime_ms,
                    size,
                });
            }
            FileStat::Failed(message) => {
                // An unreadable path may still be live: keep its row.
                live.insert(relative.clone());
                failures.push(format!("{relative}: {message}"));
            }
            FileStat::Absent | FileStat::NotFile => {}
        }
    }
    let total = candidates.len();
    let mut summary = IndexSummary {
        cached,
        skipped: discovered.len() - total,
        ..IndexSummary::default()
    };

    let mut lock = None;
    if rebuild {
        lock = Some(
            store
                .lock_writer(&mut || hooks.writer_wait())
                .map_err(store_error)?,
        );
        // Rows committed by a writer this one waited for count as the rows before the run.
        summary.cached = store.all_files().map_err(store_error)?.len();
        first_rows = None;
    }
    let t = Instant::now();
    let mut plan = make_plan(root, store, &candidates, &live, &pool, first_rows)?;
    trace.macro_rules = millis(t);

    let mut trace_mode = "none";
    if !rebuild && plan.needs_write() {
        lock = Some(
            store
                .lock_writer(&mut || hooks.writer_wait())
                .map_err(store_error)?,
        );
        // Validate again from the committed state: another writer may have finished the work.
        let t = Instant::now();
        plan = make_plan(root, store, &candidates, &live, &pool, None)?;
        trace.macro_rules += millis(t);
    }
    summary.removed = plan.removed.len();
    summary.macro_rules = plan.macros.rules.clone();
    // `M32`: from here `cached` counts reused rows; the oracle's row count is restored below.
    let oracle_cached = summary.cached;
    summary.cached = 0;

    let mut new_dropped = Dropped::new();
    let writes = rebuild || plan.needs_write();
    if !writes {
        for done in 0..total {
            hooks.progress(done, total);
        }
        summary.cached = candidates
            .iter()
            .filter(|candidate| plan.stamps.contains_key(&candidate.relative))
            .count();
        summary.skipped += total;
    } else if rebuild || plan.bulk {
        trace_mode = if rebuild { "rebuild" } else { "bulk" };
        let refresh = !rebuild && !plan.versions_ok && !plan.stamps.is_empty();
        run_bulk(
            store,
            &candidates,
            &plan,
            &pool,
            options.threads,
            hooks,
            &mut summary,
            &mut failures,
            &mut trace,
            refresh,
            &mut new_dropped,
        )?;
    } else {
        trace_mode = "incremental";
        run_incremental(
            store,
            &candidates,
            &plan,
            &pool,
            options.threads,
            hooks,
            &mut summary,
            &mut failures,
            &mut trace,
            &mut new_dropped,
        )?;
    }

    if writes {
        let t = Instant::now();
        if plan.snapshot_changed {
            store
                .set_meta(META_MACRO_SNAPSHOT, &plan.macros.snapshot_text)
                .map_err(store_error)?;
        }
        if plan.key_changed {
            store
                .set_meta(META_MACRO_RULES, &plan.macros.key)
                .map_err(store_error)?;
        }
        let text = format_dropped(&new_dropped);
        if plan.dropped_text.as_deref() != Some(text.as_str()) {
            store.set_meta(META_DROPPED, &text).map_err(store_error)?;
        }
        if !plan.versions_ok {
            store
                .set_meta(META_REFERENCE_VERSION, &reference_version())
                .map_err(store_error)?;
            store
                .set_meta(META_SYMBOL_VERSION, &symbol_version())
                .map_err(store_error)?;
        }
        trace.commit += millis(t);
    }
    drop(lock);

    if !deviation::active(Deviation::M32) {
        summary.cached = oracle_cached;
    } else if summary.cached != oracle_cached {
        deviation::fired(Deviation::M32);
    }
    summary.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if options.trace {
        hooks.trace(&trace.line(trace_mode, options.threads, total, summary.indexed));
    }
    Ok(summary)
}

/// Chunk size for the worker pool: big enough to keep every worker busy, small enough to bound
/// the results held before the writer commits them.
fn chunk_size(threads: usize) -> usize {
    (threads.max(1) * 32).max(128)
}

fn process_chunk(
    pool: &rayon::ThreadPool,
    chunk: &[Candidate],
    plan: &Plan,
    force: bool,
) -> Vec<(Outcome, WorkTimes)> {
    pool.install(|| {
        chunk
            .par_iter()
            .map(|candidate| {
                let existing = if force {
                    None
                } else {
                    plan.stamps.get(&candidate.relative)
                };
                let known = !force && is_known_dropped(&plan.dropped, candidate);
                process_file(
                    candidate,
                    existing,
                    force,
                    &plan.macros.rules,
                    known,
                    &plan.deviations,
                )
            })
            .collect()
    })
}

#[allow(clippy::too_many_arguments)]
fn run_bulk(
    store: &mut Store,
    candidates: &[Candidate],
    plan: &Plan,
    pool: &rayon::ThreadPool,
    threads: usize,
    hooks: &mut dyn IndexHooks,
    summary: &mut IndexSummary,
    failures: &mut Vec<String>,
    trace: &mut Trace,
    refresh: bool,
    new_dropped: &mut Dropped,
) -> Result<(), CliError> {
    let total = candidates.len();
    let mut writer = store.begin_bulk().map_err(store_error)?;
    crate::pipeline::run(
        pool,
        threads,
        candidates,
        &|candidate| {
            process_file(
                candidate,
                None,
                true,
                &plan.macros.rules,
                false,
                &plan.deviations,
            )
        },
        &mut |index, (outcome, times): (Outcome, WorkTimes)| {
            hooks.progress(index, total);
            trace.read_hash += times.read_hash;
            trace.parse_extract += times.parse_extract;
            match outcome {
                Outcome::Insert(extracted) => {
                    if would_normally_write(plan, &extracted.record) {
                        summary.changed += 1;
                    } else if plan.stamps.contains_key(&extracted.record.relative_path) {
                        summary.cached += 1;
                    }
                    let t = Instant::now();
                    writer
                        .add_file(
                            &extracted.record,
                            &extracted.symbols,
                            &extracted.imports,
                            &extracted.references,
                        )
                        .map_err(store_error)?;
                    trace.load_rows += millis(t);
                    summary.indexed += 1;
                }
                Outcome::Failed(message) => {
                    failures.push(message);
                    summary.skipped += 1;
                }
                Outcome::Drop | Outcome::KnownDrop => {
                    note_dropped(new_dropped, &candidates[index]);
                    summary.skipped += 1;
                }
                Outcome::Unchanged | Outcome::Touch { .. } => {
                    summary.cached += 1;
                    summary.skipped += 1;
                }
            }
            Ok(())
        },
        &mut trace.process_wall,
    )?;
    if refresh && !failures.is_empty() {
        // Dropping the writer rolls back: the previous rows stay.
        drop(writer);
        return Err(refresh_failure(failures));
    }
    let t = Instant::now();
    writer.finish().map_err(store_error)?;
    trace.build_indexes = millis(t);
    Ok(())
}

/// Remembers a candidate that produced no row.
fn note_dropped(dropped: &mut Dropped, candidate: &Candidate) {
    dropped.insert(
        candidate.relative.clone(),
        (candidate.mtime_ms.to_bits(), candidate.size),
    );
}

/// Whether a normal run would have written this freshly extracted file: always for a bulk build
/// (no surviving rows, a macro-rule key change or an extractor-version change), else when it has
/// no row, or its mtime or size changed and so did its content.
fn would_normally_write(plan: &Plan, record: &FileRecord) -> bool {
    if plan.bulk {
        return true;
    }
    plan.stamps.get(&record.relative_path).is_none_or(|stamp| {
        (stamp.mtime_ms != record.mtime_ms || stamp.size != record.size)
            && stamp.file_hash != record.file_hash
    })
}

fn refresh_failure(failures: &[String]) -> CliError {
    internal(format!(
        "Reference index refresh failed for {} file(s); retry after resolving the errors.\n{}",
        failures.len(),
        failures
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_incremental(
    store: &mut Store,
    candidates: &[Candidate],
    plan: &Plan,
    pool: &rayon::ThreadPool,
    threads: usize,
    hooks: &mut dyn IndexHooks,
    summary: &mut IndexSummary,
    failures: &mut Vec<String>,
    trace: &mut Trace,
    new_dropped: &mut Dropped,
) -> Result<(), CliError> {
    if !plan.removed.is_empty() {
        let t = Instant::now();
        store
            .transaction(|store| {
                for path in &plan.removed {
                    store.delete_file(path)?;
                }
                Ok(())
            })
            .map_err(store_error)?;
        trace.commit += millis(t);
    }
    let total = candidates.len();
    let mut done = 0;
    for chunk in candidates.chunks(chunk_size(threads)) {
        let t = Instant::now();
        let outcomes = process_chunk(pool, chunk, plan, false);
        trace.process_wall += millis(t);
        let mut writes: Vec<(usize, Outcome)> = Vec::new();
        for (index, (outcome, times)) in outcomes.into_iter().enumerate() {
            hooks.progress(done, total);
            done += 1;
            trace.read_hash += times.read_hash;
            trace.parse_extract += times.parse_extract;
            match outcome {
                Outcome::Unchanged => {
                    summary.cached += 1;
                    summary.skipped += 1;
                }
                Outcome::Failed(message) => {
                    failures.push(message);
                    summary.skipped += 1;
                }
                Outcome::KnownDrop => {
                    summary.skipped += 1;
                    note_dropped(new_dropped, &chunk[index]);
                }
                Outcome::Drop => {
                    summary.skipped += 1;
                    note_dropped(new_dropped, &chunk[index]);
                    if plan.stamps.contains_key(&chunk[index].relative) {
                        writes.push((index, Outcome::Drop));
                    }
                }
                Outcome::Touch { id } => {
                    summary.cached += 1;
                    summary.skipped += 1;
                    writes.push((index, Outcome::Touch { id }));
                }
                Outcome::Insert(extracted) => {
                    summary.indexed += 1;
                    summary.changed += 1;
                    writes.push((index, Outcome::Insert(extracted)));
                }
            }
        }
        if writes.is_empty() {
            continue;
        }
        let t = Instant::now();
        let mut load = 0.0;
        store
            .transaction(|store| {
                for (index, outcome) in &writes {
                    let candidate = &chunk[*index];
                    let t = Instant::now();
                    match outcome {
                        Outcome::Drop => store.delete_file(&candidate.relative)?,
                        Outcome::Touch { id } => {
                            store.touch_file(*id, candidate.mtime_ms, candidate.size)?;
                        }
                        Outcome::Insert(extracted) => {
                            store.replace_file(
                                &extracted.record,
                                &extracted.symbols,
                                &extracted.imports,
                                &extracted.references,
                            )?;
                        }
                        Outcome::Unchanged | Outcome::KnownDrop | Outcome::Failed(_) => {}
                    }
                    load += millis(t);
                }
                Ok(())
            })
            .map_err(store_error)?;
        trace.load_rows += load;
        trace.commit += millis(t) - load;
    }
    Ok(())
}

// ── validate_file (the inspect path) ─────────────────────────────

/// One coherent snapshot of the inspected file: the exact text whose hash and symbol ranges were
/// stored, so `inspect` renders it without a second, racing read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedFile {
    pub source: String,
    /// Root-relative path with `/` separators (the store key).
    pub relative_path: String,
    pub indexed: bool,
}

struct Snapshot {
    mtime_ms: f64,
    size: u64,
    ino: u64,
}

fn snapshot_of(path: &Path) -> Result<Snapshot, CliError> {
    let metadata = std::fs::metadata(path).map_err(|error| internal(error.to_string()))?;
    Ok(Snapshot {
        mtime_ms: crate::platform::mtime_ms(&metadata),
        size: metadata.len(),
        ino: crate::platform::file_id(&metadata),
    })
}

/// Indexes exactly one file (the `inspect` path): a C-family file runs a full `index_project`
/// first (macro revalidation); then stat, read, stat again, retrying up to 3 times when mtime,
/// size or inode changed; the file is indexed even under dot or ignored directories.
pub fn validate_file(
    root: &Path,
    store: &mut Store,
    file: &Path,
    hooks: &mut dyn IndexHooks,
    options: &IndexOptions,
) -> Result<ValidatedFile, CliError> {
    let absolute = canonical_file_path(root, file);
    let absolute_text = absolute.to_string_lossy().into_owned();
    let extension = extension_of(&absolute_text);
    let macro_rules = if is_c_family(&extension) {
        index_project_with(root, store, hooks, options)?.macro_rules
    } else {
        Vec::new()
    };
    for _ in 0..3 {
        let before = snapshot_of(&absolute)?;
        let bytes = std::fs::read(&absolute).map_err(|error| internal(error.to_string()))?;
        let source = String::from_utf8_lossy(&bytes).into_owned();
        let after = snapshot_of(&absolute)?;
        if before.mtime_ms != after.mtime_ms || before.size != after.size || before.ino != after.ino
        {
            continue;
        }
        let relative_path = node_relative(root, &absolute);
        let indexed = index_supplied(
            store,
            hooks,
            &absolute_text,
            &relative_path,
            &extension,
            &after,
            &source,
            &macro_rules,
        )?;
        return Ok(ValidatedFile {
            source,
            relative_path,
            indexed,
        });
    }
    Err(internal(format!(
        "File changed repeatedly while reading: {absolute_text}"
    )))
}

/// `indexFileContent` with supplied content.
#[allow(clippy::too_many_arguments)]
fn index_supplied(
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    absolute: &str,
    relative: &str,
    extension: &str,
    stat: &Snapshot,
    source: &str,
    macro_rules: &[MacroRule],
) -> Result<bool, CliError> {
    let rows = store.all_files().map_err(store_error)?;
    let had_rows = !rows.is_empty();
    let existing = rows.into_iter().find(|row| row.relative_path == relative);
    let versions_ok = store
        .get_meta(META_REFERENCE_VERSION)
        .map_err(store_error)?
        .as_deref()
        == Some(reference_version().as_str())
        && store
            .get_meta(META_SYMBOL_VERSION)
            .map_err(store_error)?
            .as_deref()
            == Some(symbol_version().as_str());
    let refresh = !versions_ok && had_rows;

    if discovery::looks_binary_text(source)
        || discovery::is_generated_name(base_name(absolute))
        || discovery::looks_minified(extension, source)
    {
        if existing.is_some() {
            let _lock = store
                .lock_writer(&mut || hooks.writer_wait())
                .map_err(store_error)?;
            store.delete_file(relative).map_err(store_error)?;
        }
        return Ok(false);
    }
    let hash = hash_content(source);
    if let Some(stamp) = &existing
        && stamp.file_hash == hash
        && !refresh
    {
        // `lastIndexed` is the only other effect of the oracle's touch; skip the write when
        // nothing it stores would change.
        if stamp.mtime_ms != stat.mtime_ms || stamp.size != stat.size {
            let _lock = store
                .lock_writer(&mut || hooks.writer_wait())
                .map_err(store_error)?;
            store
                .touch_file(stamp.id, stat.mtime_ms, stat.size)
                .map_err(store_error)?;
        }
        return Ok(false);
    }
    let rules: &[MacroRule] = if is_c_family(extension) {
        macro_rules
    } else {
        &[]
    };
    let (extraction, body) = deviation::within(&deviation::context(), relative, || {
        let extraction = ace_lang::extract(extension, source, rules);
        let body = body_text(source, extraction.as_ref().map(|e| e.symbols.as_slice()));
        (extraction, body)
    });
    // A file no language extracts from is still indexed, for its token count only.
    let parsed = extraction.is_some();
    let extraction = extraction.unwrap_or_default();
    let record = FileRecord {
        file_path: absolute.to_string(),
        relative_path: relative.to_string(),
        file_hash: hash,
        total_tokens: estimate_tokens(source),
        mtime_ms: stat.mtime_ms,
        size: stat.size,
        last_indexed: now_ms(),
        parsed,
        body,
    };
    let _lock = store
        .lock_writer(&mut || hooks.writer_wait())
        .map_err(store_error)?;
    store
        .transaction(|store| {
            store.replace_file(
                &record,
                &extraction.symbols,
                &extraction.imports,
                &extraction.references,
            )?;
            if !had_rows {
                // A first row in a fresh index: record the extractor versions it was made with.
                store.set_meta(META_REFERENCE_VERSION, &reference_version())?;
                store.set_meta(META_SYMBOL_VERSION, &symbol_version())?;
            }
            Ok(())
        })
        .map_err(store_error)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_follow_node() {
        assert_eq!(
            node_relative(Path::new("/a/b"), Path::new("/a/b/c/d.ts")),
            "c/d.ts"
        );
        assert_eq!(node_relative(Path::new("/a/b"), Path::new("/a/b")), "");
        assert_eq!(
            node_relative(Path::new("/a/b"), Path::new("/a/x/y.ts")),
            "../x/y.ts"
        );
        assert_eq!(node_relative(Path::new("/a/b"), Path::new("/a")), "..");
    }

    #[test]
    fn snapshot_round_trips() {
        let text = r#"{"/r/a.h":{"mtimeMs":1.5,"size":3,"rules":["A","B()","C(=)"]}}"#;
        let parsed = parse_snapshot(Some(text));
        let entry = parsed.get("/r/a.h").expect("entry");
        assert_eq!(entry.mtime_ms, 1.5);
        assert_eq!(entry.size, 3);
        assert_eq!(entry.rules.len(), 3);
        assert!(parse_snapshot(Some("not json")).is_empty());
        assert!(parse_snapshot(None).is_empty());
    }

    /// An index built with extraction deviations off is re-extracted when they are on, and back.
    #[test]
    fn compatibility_mode_is_part_of_the_extractor_version() {
        let base = std::env::temp_dir().join(format!("ace-indexer-compat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(root.join("a.ts"), "export function a() {}\n").expect("write");
        let root = crate::platform::canonicalize(&root).expect("canonical");
        let mut store = Store::open(&base.join("ace.db")).expect("open store");
        let options = IndexOptions {
            threads: 2,
            trace: false,
        };
        let mut run = |mask: u64| {
            deviation::scoped(mask, || {
                index_project_with(&root, &mut store, &mut NoHooks, &options)
                    .expect("index")
                    .indexed
            })
        };
        assert_eq!(run(deviation::NONE), 1);
        assert_eq!(run(deviation::NONE), 0);
        // Command deviations do not touch stored rows.
        assert_eq!(run(deviation::ALL & !deviation::EXTRACTION), 0);
        assert_eq!(run(deviation::ALL), 1);
        assert_eq!(run(deviation::ALL), 0);
        assert_eq!(run(deviation::NONE), 1);
        let version = store.get_meta(META_SYMBOL_VERSION).expect("meta");
        assert_eq!(version.as_deref(), Some(SYMBOL_EXTRACTOR_VERSION));
        drop(store);
        let _ = std::fs::remove_dir_all(&base);
    }
}
