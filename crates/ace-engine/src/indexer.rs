//! Keeps the store equal to the tree.
//!
//! Flow of one `index_project` run: discover, stat sweep, then a *plan* from the committed state
//! (removed rows, macro-rule pass, which files changed). A plan with nothing to write returns
//! without taking the writer lock. Otherwise the per-root writer lock is taken, the plan is made
//! again from the committed state (another process may have done the work meanwhile), and the
//! files are processed on a pool of `ACE_THREADS` workers in chunks; one writer commits each
//! chunk in path order. A cold build (no rows, or an extractor-version change) is one bulk
//! transaction; an incremental update commits one transaction per chunk. A macro-rule key change
//! re-extracts the C-family files, the only ones the rules apply to: incrementally, or as a bulk
//! build when they are most of the tree.

use ace_core::body::FileBody;
use ace_core::envelope::CliError;
use ace_core::extensions::{C_FAMILY_EXTENSIONS, extension_of};
use ace_core::work::{Cancelled, WorkToken};
use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo, estimate_tokens};
use ace_lang::macros::{
    MacroRule, format_macro_spec, load_macro_config, macro_rules_key, merge_macro_rules,
    parse_macro_spec, seed_macro_rules,
};
use ace_store::{BulkWriter, FileRecord, FileStamp, LockWait, Store, StoreResult, WriterLock};
use rayon::prelude::*;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use crate::discovery::{self, FileStat};
use crate::errors::{cancelled, internal, store_error};
use crate::host::IndexHost;
use crate::location::now_ms;

pub use ace_store::{Holder, LockWaitReport};

/// Meta value for `referenceExtractorVersion`.
pub const REFERENCE_EXTRACTOR_VERSION: &str = "12";
/// Meta value for `symbolExtractorVersion`.
pub const SYMBOL_EXTRACTOR_VERSION: &str = "13";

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

/// The 8,000-byte NUL sniff.
const BINARY_SNIFF_BYTES: usize = 8000;

/// What one `index_project` run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSummary {
    /// Files (re-)extracted and written.
    pub indexed: usize,
    /// The files whose stored row was reused without re-extraction (unchanged, or only their
    /// mtime and size refreshed), printed as `(C cached)`; for a rebuild, those a normal run
    /// would have reused.
    pub cached: usize,
    /// Files a normal run would have (re-)extracted: equal to `indexed` for [`IndexMode::Normal`];
    /// for [`IndexMode::Rebuild`] the files that were new or changed against the previous index
    /// (all of them when the previous index was invalidated), so `reindex` can report the
    /// first-pass `[ace] indexed N files` line without indexing twice.
    pub changed: usize,
    pub skipped: usize,
    pub removed: usize,
    pub elapsed_ms: u64,
    /// The macro rules in force (empty when the root has no C-family macros).
    pub macro_rules: Vec<MacroRule>,
}

/// A stage with no per-file or per-batch line of its own, for [`IndexHooks::tick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Walking the tree.
    Discovering,
    /// The stat sweep.
    CheckingFiles,
    /// A bulk build's index creation, full-text rebuild and commit.
    BuildingIndex,
    /// `--batch-size auto` trials.
    TuningBatchSize,
    /// Model calls between two committed batches.
    Embedding,
}

impl Step {
    /// The words of the liveness line.
    pub fn describe(self) -> &'static str {
        match self {
            Step::Discovering => "finding files",
            Step::CheckingFiles => "checking files",
            Step::BuildingIndex => "building the index",
            Step::TuningBatchSize => "choosing the embedding batch size",
            Step::Embedding => "embedding",
        }
    }
}

/// Progress and notices go through this, so the front end decides what reaches stderr. It also
/// carries the work's cancellation token, so a host can stop a command and see that it moves.
pub trait IndexHooks {
    /// Called before each file a full validation checks.
    fn progress(&mut self, done: usize, total: usize);
    /// Another process holds the writer lock and this one waits: called at once, then every 5 s
    /// while the wait lasts.
    fn writer_wait(&mut self, report: &LockWaitReport);
    /// The work's token when a host can cancel it (`None`: one-shot, nothing cancels). The engine
    /// checks it per file, per model call, at each step of a lock wait and between stages, and
    /// ticks it as the work moves; worker threads tick it during discovery and the stat sweep.
    fn token(&self) -> Option<&WorkToken> {
        None
    }
    /// Whether the work should stop.
    fn cancelled(&self) -> bool {
        self.token().is_some_and(WorkToken::is_cancelled)
    }
    /// The work is alive in a stage that prints no progress of its own (called about every
    /// 250 ms, or per model call). Default: ticks the token.
    fn tick(&mut self, _step: Step) {
        if let Some(token) = self.token() {
            token.tick();
        }
    }
    /// This work's turn among the writers to the index file `index` inside its host, taken
    /// before the writer lock and held until the lock is released. A host orders and shows its
    /// own writers with it; one-shot has none (`None`). `Err` when the work was cancelled while
    /// it waited.
    fn writer_turn(&mut self, _index: &Path) -> Result<Option<WriterTurn>, Cancelled> {
        Ok(None)
    }
    /// This work's turn among the bulk builds (a full index or rebuild) inside its host, taken
    /// once the writer lock is held and kept until the build ends; the build parses on its own
    /// pool of the turn's thread count (capped by `ACE_THREADS`). One-shot has no limit (`None`).
    /// `Err` when the work was cancelled while it waited.
    fn bulk_turn(&mut self) -> Result<Option<BulkTurn>, Cancelled> {
        Ok(None)
    }
    /// The resolved project root, as soon as it is known (commands call this).
    fn root(&mut self, _root: &Path) {}
    /// A command's index run finished with `indexed > 0` (`[ace] indexed N files (C cached) in Tms`).
    fn indexed(&mut self, _summary: &IndexSummary) {}
    /// One `ACE_TRACE_STAGES` line.
    #[expect(
        clippy::print_stderr,
        reason = "the default sink for trace lines; a front end overrides it to redirect them"
    )]
    fn trace(&mut self, line: &str) {
        eprintln!("{line}");
    }
    /// A command's informational stderr line (e.g. `query`'s "run ace embed" notice); suppressed
    /// under `--quiet` by the implementation. Default: dropped.
    fn notice(&mut self, _line: &str) {}
    /// An `[ace] blocked:` line ([`crate::blocked`]): shown on every run, `--quiet` included.
    /// Default: dropped.
    fn blocked(&mut self, _line: &str) {}
    /// Whether [`IndexHooks::notice`] lines reach the user (`false` under `--quiet`). Commands that
    /// show a notice only once record it as shown only when this is true.
    fn shows_notices(&self) -> bool {
        false
    }
    /// `ace embed` progress (`Embedding <done>/<total>…`): after each committed batch, and between
    /// two after each model call with the symbols whose vectors are ready. Default: dropped.
    fn embed_progress(&mut self, _done: usize, _total: usize) {}
    /// `query` answers in `mode` (`lexical`, `hybrid`, `dense`): a host counts the answers
    /// that used vectors. Default: dropped.
    fn answered(&mut self, _mode: &str) {}
}

/// `ACE_PROGRESS_INTERVAL_MS` fallback for `embed` progress (indexing uses 5000).
pub const EMBED_PROGRESS_FALLBACK_MS: f64 = 2000.0;

/// After this long with no line, a [`IndexHooks::tick`] prints one, so a command never looks
/// stalled.
pub const SILENCE: Duration = Duration::from_secs(5);

/// The stderr lines of a command: throttled progress, the `indexed` summary, the writer-wait notice
/// and trace lines. `--quiet` suppresses all but the `ACE_TRACE_STAGES` line. One value per
/// process: both passes share the throttle.
#[derive(Debug)]
pub struct StderrHooks<W: std::io::Write = std::io::Stderr> {
    quiet: bool,
    /// The resolved project root once the command has found it (progress label, error envelopes).
    pub label: Option<String>,
    interval: Duration,
    last: Instant,
    /// `embed` progress throttle; the first line always prints.
    embed_interval: Duration,
    embed_last: Option<Instant>,
    /// When the last line was written (the clock starts at creation).
    last_line: Instant,
    /// How long without a line before a tick prints one ([`SILENCE`]).
    silence: Duration,
    /// The work's token, when a host can cancel it.
    token: Option<WorkToken>,
    out: W,
}

impl StderrHooks<std::io::Stderr> {
    /// Hooks writing to the process's stderr.
    pub fn stderr(quiet: bool, interval: Duration) -> Self {
        StderrHooks::new(quiet, interval, std::io::stderr())
    }
}

impl<W: std::io::Write> StderrHooks<W> {
    /// The throttle clock starts now.
    pub fn new(quiet: bool, interval: Duration, out: W) -> Self {
        StderrHooks {
            quiet,
            label: None,
            interval,
            last: Instant::now(),
            embed_interval: Duration::from_millis(EMBED_PROGRESS_FALLBACK_MS as u64),
            embed_last: None,
            last_line: Instant::now(),
            silence: SILENCE,
            token: None,
            out,
        }
    }

    /// Sets how long without a line before a tick prints one (default [`SILENCE`]).
    pub fn with_silence(mut self, silence: Duration) -> Self {
        self.silence = silence;
        self
    }

    /// Carries `token`: the engine stops when it is cancelled and ticks it as the work moves.
    pub fn with_token(mut self, token: WorkToken) -> Self {
        self.token = Some(token);
        self
    }

    /// Sets the `embed` progress interval (default [`EMBED_PROGRESS_FALLBACK_MS`]).
    pub fn with_embed_interval(mut self, interval: Duration) -> Self {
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
        self.last_line = Instant::now();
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

    fn writer_wait(&mut self, report: &LockWaitReport) {
        if !self.quiet {
            self.note(&writer_wait_line(report));
        }
    }

    fn token(&self) -> Option<&WorkToken> {
        self.token.as_ref()
    }

    fn tick(&mut self, step: Step) {
        if let Some(token) = &self.token {
            token.tick();
        }
        if !self.quiet && self.last_line.elapsed() >= self.silence {
            self.note(&format!("[ace] still working: {}\u{2026}", step.describe()));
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

    fn blocked(&mut self, line: &str) {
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
        self.note(&embed_progress_line(done, total));
    }
}

/// The `ace embed` progress line: `Embedding 1200/9000…`.
pub fn embed_progress_line(done: usize, total: usize) -> String {
    format!("Embedding {done}/{total}\u{2026}")
}

/// The wait line: at once `[ace] another ace process (pid P, ace reindex) is updating this
/// index; waiting for it to finish`, then `[ace] still waiting for another ace process (pid P,
/// ace reindex) (Ns)`. The parenthesis is left out when the holder wrote nothing.
pub fn writer_wait_line(report: &LockWaitReport) -> String {
    let holder = match &report.holder {
        Some(Holder {
            pid,
            command: Some(command),
        }) => format!(" (pid {pid}, {command})"),
        Some(Holder { pid, command: None }) => format!(" (pid {pid})"),
        None => String::new(),
    };
    if report.waited.is_zero() {
        format!(
            "[ace] another ace process{holder} is updating this index; waiting for it to finish"
        )
    } else {
        format!(
            "[ace] still waiting for another ace process{holder} ({}s)",
            report.waited.as_secs()
        )
    }
}

/// A host's place among its own writers to one index ([`IndexHooks::writer_turn`]); dropping it
/// lets the next one in.
pub type WriterTurn = Box<dyn std::any::Any>;

/// A bulk build's turn in its host ([`IndexHooks::bulk_turn`]).
pub struct BulkTurn {
    /// Threads the build parses on.
    pub threads: usize,
    /// Held until the build ends.
    pub held: Box<dyn std::any::Any>,
}

impl std::fmt::Debug for BulkTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BulkTurn")
            .field("threads", &self.threads)
            .finish_non_exhaustive()
    }
}

/// The writer lock and, inside a host, the turn taken before it. The lock is released first.
pub(crate) struct WriterHold {
    _lock: WriterLock,
    _turn: Option<WriterTurn>,
}

/// Takes the host's writer turn, then the writer lock, reporting the wait through `hooks` and
/// stopping when it is cancelled.
pub(crate) fn lock_writer(
    store: &Store,
    hooks: &mut dyn IndexHooks,
) -> Result<WriterHold, CliError> {
    let turn = hooks
        .writer_turn(store.path())
        .map_err(|Cancelled| cancelled())?;
    struct HooksWait<'a>(&'a mut dyn IndexHooks);
    impl LockWait for HooksWait<'_> {
        fn report(&mut self, report: &LockWaitReport) {
            self.0.writer_wait(report);
        }
        fn cancelled(&mut self) -> bool {
            if let Some(token) = self.0.token() {
                token.tick();
            }
            self.0.cancelled()
        }
    }
    let lock = store
        .lock_writer(&mut HooksWait(hooks))
        .map_err(store_error)?;
    Ok(WriterHold {
        _lock: lock,
        _turn: turn,
    })
}

/// `Err(cancelled)` once the work's token is cancelled.
pub(crate) fn check_cancelled(hooks: &dyn IndexHooks) -> Result<(), CliError> {
    if hooks.cancelled() {
        Err(cancelled())
    } else {
        Ok(())
    }
}

/// How often [`on_pool`] lets the hooks know the work is alive.
const BEAT: Duration = Duration::from_millis(250);

/// Runs `work` on `pool` while this thread ticks `hooks` (with `step`) every [`BEAT`] until it
/// returns. A panic in `work` resumes here.
fn on_pool<T: Send + 'static>(
    pool: &rayon::ThreadPool,
    hooks: &mut dyn IndexHooks,
    step: Step,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CliError> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    pool.spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        let _ = sender.send(result);
    });
    loop {
        match receiver.recv_timeout(BEAT) {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => hooks.tick(step),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(internal("the worker pool dropped a task"));
            }
        }
    }
}

/// `ACE_PROGRESS_INTERVAL_MS` read with JavaScript `Number()` rules, used when set, finite and at
/// least 0; otherwise `fallback_ms` (5000 for indexing, 2000 for `embed`).
pub fn progress_interval(value: Option<&str>, fallback_ms: f64) -> Duration {
    let ms = value
        .map(ace_core::text::js_number)
        .filter(|ms| ms.is_finite() && *ms >= 0.0)
        .unwrap_or(fallback_ms);
    Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX)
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
    fn writer_wait(&mut self, _report: &LockWaitReport) {}
    fn trace(&mut self, _line: &str) {}
}

/// Settings the commands read from the request environment (`ACE_THREADS`, `ACE_TRACE_STAGES`,
/// `ACE_NO_GITIGNORE`).
#[derive(Debug, Clone)]
pub struct IndexOptions {
    pub threads: usize,
    pub trace: bool,
    /// `ACE_NO_GITIGNORE` opts out of ignore files.
    pub no_gitignore: bool,
    /// The user's global ignore file ([`discovery::global_ignore_file`]).
    pub global_ignore: Option<PathBuf>,
}

impl IndexOptions {
    /// `ACE_THREADS` (default all cores), `ACE_TRACE_STAGES=1` and `ACE_NO_GITIGNORE`, read
    /// through `var`.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        IndexOptions {
            threads: crate::location::worker_count(var("ACE_THREADS").as_deref()),
            trace: var("ACE_TRACE_STAGES").as_deref() == Some("1"),
            no_gitignore: discovery::no_gitignore_opt_out(
                var(discovery::NO_GITIGNORE_ENV).as_deref(),
            ),
            global_ignore: discovery::global_ignore_file(&var),
        }
    }
}

impl Default for IndexOptions {
    fn default() -> Self {
        IndexOptions {
            threads: crate::location::worker_count(None),
            trace: false,
            no_gitignore: false,
            global_ignore: None,
        }
    }
}

fn millis(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// The relative path from `from` to `to` for two absolute, normalised paths, with `/` separators.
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

/// A path under the root is kept; anything else has its directory canonicalised (a file symlink
/// keeps its own name).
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

/// The words of the file's lines for the body index.
fn body_text(content: &str, symbols: Option<&[SymbolInfo]>) -> Option<FileBody> {
    Some(ace_core::body::file_body(content, symbols.unwrap_or(&[])))
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Content hash: the xxh3-64 of the text as 16 lower-case hex digits.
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

/// Configured rules merged with the rules seeded from every C-family file's `#define`s; headers
/// whose mtime and size match the stored snapshot are not re-read.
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
    /// The macro-rule key changed and the run is incremental: every C-family file is re-extracted
    /// whatever its stamp, the other files only when they changed.
    reextract_c_family: bool,
    /// Some file may need reading (no row, or mtime or size changed).
    files_dirty: bool,
    /// The stored dropped-candidate map.
    dropped: Dropped,
    /// The stored text of that map.
    dropped_text: Option<String>,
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
    macros_unchanged: bool,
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
        == Some(REFERENCE_EXTRACTOR_VERSION)
        && store
            .get_meta(META_SYMBOL_VERSION)
            .map_err(store_error)?
            .as_deref()
            == Some(SYMBOL_EXTRACTOR_VERSION);
    let macros = match (&stored_snapshot, &stored_key) {
        // No C-family file and no `.ace.json` changed: the stored pass stands. Its rules are
        // needed only to extract C-family files, and none is read.
        (Some(snapshot), Some(key)) if macros_unchanged => MacroPass {
            rules: Vec::new(),
            key: key.clone(),
            snapshot_text: snapshot.clone(),
        },
        _ => macro_pass(root, candidates, stored_snapshot.as_deref(), pool)?,
    };
    let snapshot_changed = stored_snapshot.as_deref() != Some(macros.snapshot_text.as_str());
    let key_changed = stored_key.as_deref() != Some(macros.key.as_str());
    let stamps: HashMap<String, FileStamp> = rows
        .into_iter()
        .map(|row| (row.relative_path.clone(), row))
        .collect();
    let surviving = stamps.len() - removed.len();
    // New macro rules change only C-family files. When those are most of the tree, re-extracting
    // them is most of a build, and one bulk transaction is the faster way to do it.
    let c_family = candidates
        .iter()
        .filter(|candidate| is_c_family(&candidate.extension))
        .count();
    let macro_bulk = key_changed && c_family * 2 > candidates.len();
    let bulk = surviving == 0 || macro_bulk || !versions_ok;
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
        reextract_c_family: key_changed && !bulk,
        files_dirty,
        dropped,
        dropped_text,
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
    let extraction =
        ace_lang::extract_file(&candidate.relative, &candidate.extension, &content, rules);
    let body = body_text(&content, extraction.as_ref().map(|e| e.symbols.as_slice()));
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
    fn line(
        &self,
        mode: &str,
        walked: bool,
        threads: usize,
        files: usize,
        indexed: usize,
    ) -> String {
        let round = |value: f64| (value * 1000.0).round() / 1000.0;
        json!({
            "trace": "index-stages",
            "mode": mode,
            "walked": walked,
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

/// Brings the index for `root` (canonical) up to date.
pub fn index_project_with(
    root: &Path,
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    options: &IndexOptions,
) -> Result<IndexSummary, CliError> {
    index_project_mode(root, store, hooks, options, IndexMode::Normal)
}

/// What a refresh did, for a host that watches the root.
#[derive(Debug, Clone, Default)]
pub struct Refreshed {
    pub summary: IndexSummary,
    /// The tree was walked (discovery and the stat sweep), as opposed to listed from the rows.
    pub walked: bool,
    /// Candidate files: what a later refresh looks at.
    pub files: usize,
    /// Files that could not be stat'ed or read in this refresh.
    pub unreadable: usize,
}

/// [`index_project_with`] for a host that may know which files changed. `changed`, when given,
/// holds every path (relative, `/`-separated) that can differ on disk from what the index last
/// saw; the listing a walk would give is then rebuilt from the index's rows and dropped-candidate
/// map, with only those paths stat'ed. A changed path that only a walk can judge (a directory, a
/// path with rows below it, a name that could be a new candidate) makes it walk after all. What
/// changes how a walk lists or reads files (ignore files, `.ace.json`) cannot be told this way:
/// the caller passes `None` for those. With no C-family path changed the stored macro-rule pass
/// is kept as it is.
pub fn refresh_index(
    root: &Path,
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    options: &IndexOptions,
    changed: Option<&BTreeSet<String>>,
) -> Result<Refreshed, CliError> {
    refresh_mode(root, store, hooks, options, IndexMode::Normal, changed)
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
    refresh_mode(root, store, hooks, options, mode, None).map(|refreshed| refreshed.summary)
}

/// Every path a walk finds under the root, with its stat.
struct Listing {
    discovered: Vec<PathBuf>,
    stats: Vec<FileStat>,
}

/// Discovery and the stat sweep.
fn walk(
    root: &Path,
    hooks: &mut dyn IndexHooks,
    options: &IndexOptions,
    pool: &rayon::ThreadPool,
    trace: &mut Trace,
) -> Result<Listing, CliError> {
    let t = Instant::now();
    let ignore_files = discovery::respects_ignore_files(root, options.no_gitignore).then(|| {
        discovery::IgnoreFiles {
            global: options.global_ignore.clone(),
        }
    });
    let token = hooks.token().cloned();
    let discovered = on_pool(pool, hooks, Step::Discovering, {
        let (root, token) = (root.to_path_buf(), token.clone());
        move || discovery::discover_for(&root, ignore_files.as_ref(), token.as_ref())
    })?;
    check_cancelled(hooks)?;
    let discovered = discovered.map_err(|error| internal(error.to_string()))?;
    trace.discover = millis(t);

    let t = Instant::now();
    let (discovered, stats) = on_pool(pool, hooks, Step::CheckingFiles, move || {
        let stats = discovery::stat_sweep_for(&discovered, token.as_ref());
        (discovered, stats)
    })?;
    check_cancelled(hooks)?;
    trace.stat_sweep = millis(t);
    Ok(Listing { discovered, stats })
}

/// `root` joined with the `/`-separated `relative` one component at a time, as discovery joins
/// entry names.
fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    path
}

/// The listing a walk would give, from the rows and the dropped-candidate map with only the
/// `changed` paths stat'ed; `None` when a changed path needs the walk (see [`refresh_index`]).
fn listing_from_rows(
    root: &Path,
    rows: &[FileStamp],
    dropped: &Dropped,
    changed: &BTreeSet<String>,
) -> Option<Listing> {
    let mut known: BTreeMap<&str, FileStat> = rows
        .iter()
        .map(|row| {
            let stat = FileStat::File {
                mtime_ms: row.mtime_ms,
                size: row.size,
            };
            (row.relative_path.as_str(), stat)
        })
        .collect();
    for (path, (bits, size)) in dropped {
        known.entry(path.as_str()).or_insert(FileStat::File {
            mtime_ms: f64::from_bits(*bits),
            size: *size,
        });
    }
    for relative in changed {
        let absolute = join_relative(root, relative);
        if let Some(stat) = known.get_mut(relative.as_str()) {
            *stat = discovery::stat_sweep(std::slice::from_ref(&absolute)).pop()?;
            if *stat == FileStat::NotFile {
                return None;
            }
            continue;
        }
        let prefix = format!("{relative}/");
        let holds_rows = known
            .range(prefix.as_str()..)
            .next()
            .is_some_and(|(path, _)| path.starts_with(&prefix));
        let segments: Vec<&str> = relative.split('/').collect();
        if holds_rows || absolute.is_dir() || discovery::could_list(&segments) {
            return None;
        }
    }
    let mut listing: Vec<(PathBuf, FileStat)> = known
        .into_iter()
        .map(|(relative, stat)| (join_relative(root, relative), stat))
        .collect();
    listing.sort_by_cached_key(|(path, _)| path.to_string_lossy().into_owned());
    let (discovered, stats) = listing.into_iter().unzip();
    Some(Listing { discovered, stats })
}

#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
fn refresh_mode(
    root: &Path,
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    options: &IndexOptions,
    mode: IndexMode,
    changed: Option<&BTreeSet<String>>,
) -> Result<Refreshed, CliError> {
    let rebuild = mode == IndexMode::Rebuild;
    let started = Instant::now();
    let mut trace = Trace::default();
    let pool = build_pool(options.threads)?;
    // Read once: the count here and the plan below both need the stamps.
    let mut first_rows = Some(store.all_files().map_err(store_error)?);
    let cached = first_rows.as_ref().map_or(0, Vec::len);

    let from_rows = match (changed, &first_rows) {
        (Some(changed), Some(rows)) if !rebuild => {
            let t = Instant::now();
            let dropped_text = store.get_meta(META_DROPPED).map_err(store_error)?;
            let dropped = parse_dropped(dropped_text.as_deref());
            let listing = listing_from_rows(root, rows, &dropped, changed);
            trace.stat_sweep = millis(t);
            listing
        }
        _ => None,
    };
    let walked = from_rows.is_none();
    // Listed from the rows, the tree differs only at `changed`, whose watcher sends a walk for
    // any `.ace.json` change.
    let macros_unchanged = !walked
        && changed.is_some_and(|paths| {
            !paths
                .iter()
                .any(|relative| is_c_family(&extension_of(relative)))
        });
    let Listing { discovered, stats } = match from_rows {
        Some(listing) => listing,
        None => walk(root, hooks, options, &pool, &mut trace)?,
    };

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
        lock = Some(lock_writer(store, hooks)?);
        // Rows committed by a writer this one waited for count as the rows before the run.
        summary.cached = store.all_files().map_err(store_error)?.len();
        first_rows = None;
    }
    let t = Instant::now();
    let mut plan = make_plan(
        root,
        store,
        &candidates,
        &live,
        &pool,
        first_rows,
        macros_unchanged,
    )?;
    trace.macro_rules = millis(t);

    let mut trace_mode = "none";
    check_cancelled(hooks)?;
    if !rebuild && plan.needs_write() {
        lock = Some(lock_writer(store, hooks)?);
        // Validate again from the committed state: another writer may have finished the work.
        let t = Instant::now();
        plan = make_plan(
            root,
            store,
            &candidates,
            &live,
            &pool,
            None,
            macros_unchanged,
        )?;
        trace.macro_rules += millis(t);
    }
    summary.removed = plan.removed.len();
    summary.macro_rules = plan.macros.rules.clone();
    // From here `cached` counts reused rows.
    summary.cached = 0;

    let mut new_dropped = Dropped::new();
    let mut meta_written = false;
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
        // The closing meta rows commit with the rows, inside the bulk transaction.
        meta_written = true;
        let turn = hooks.bulk_turn().map_err(|Cancelled| cancelled())?;
        let bulk_pool;
        let (bulk_pool, bulk_threads) = match &turn {
            Some(turn) => {
                let threads = turn.threads.clamp(1, options.threads.max(1));
                bulk_pool = build_pool(threads)?;
                (&bulk_pool, threads)
            }
            None => (&pool, options.threads),
        };
        run_bulk(
            store,
            &candidates,
            &plan,
            bulk_pool,
            bulk_threads,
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

    if writes && !meta_written {
        let t = Instant::now();
        let rows = closing_meta(&plan, &new_dropped);
        store
            .transaction(|store| {
                for row in &rows {
                    store.set_meta(row.key, &row.value)?;
                }
                Ok(())
            })
            .map_err(store_error)?;
        trace.commit += millis(t);
    }
    drop(lock);

    summary.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if options.trace {
        let line = trace.line(trace_mode, walked, options.threads, total, summary.indexed);
        hooks.trace(&line);
    }
    Ok(Refreshed {
        summary,
        walked,
        files: total,
        unreadable: failures.len(),
    })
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
                let force = force || (plan.reextract_c_family && is_c_family(&candidate.extension));
                let existing = if force {
                    None
                } else {
                    plan.stamps.get(&candidate.relative)
                };
                let known = !force && is_known_dropped(&plan.dropped, candidate);
                process_file(candidate, existing, force, &plan.macros.rules, known)
            })
            .collect()
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "predates the 7-parameter limit; group the parameters when the function is next changed"
)]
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
    let token = hooks.token().cloned();
    let mut writer = store.begin_bulk().map_err(store_error)?;
    crate::pipeline::run(
        pool,
        threads,
        candidates,
        &|candidate| process_file(candidate, None, true, &plan.macros.rules, false),
        &mut |index, (outcome, times): (Outcome, WorkTimes)| {
            if let Some(token) = &token {
                // Dropping the writer on this error rolls the build back.
                token.tick();
                token.check().map_err(|_| cancelled())?;
            }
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
    write_meta(&mut writer, &closing_meta(plan, new_dropped)).map_err(store_error)?;
    check_cancelled(hooks)?;
    writer
        .finish_with(&mut || hooks.tick(Step::BuildingIndex))
        .map_err(store_error)?;
    trace.build_indexes = millis(t);
    Ok(())
}

/// One meta row a run writes when it ends.
struct MetaRow {
    key: &'static str,
    value: String,
}

/// The meta rows that record what a writing run used: the macro snapshot and key when they
/// changed, the dropped-candidate map when it changed, the extractor versions when they were
/// stale.
fn closing_meta(plan: &Plan, new_dropped: &Dropped) -> Vec<MetaRow> {
    let mut rows = Vec::new();
    if plan.snapshot_changed {
        rows.push(MetaRow {
            key: META_MACRO_SNAPSHOT,
            value: plan.macros.snapshot_text.clone(),
        });
    }
    if plan.key_changed {
        rows.push(MetaRow {
            key: META_MACRO_RULES,
            value: plan.macros.key.clone(),
        });
    }
    let text = format_dropped(new_dropped);
    if plan.dropped_text.as_deref() != Some(text.as_str()) {
        rows.push(MetaRow {
            key: META_DROPPED,
            value: text,
        });
    }
    if !plan.versions_ok {
        rows.push(MetaRow {
            key: META_REFERENCE_VERSION,
            value: REFERENCE_EXTRACTOR_VERSION.to_string(),
        });
        rows.push(MetaRow {
            key: META_SYMBOL_VERSION,
            value: SYMBOL_EXTRACTOR_VERSION.to_string(),
        });
    }
    rows
}

fn write_meta(writer: &mut BulkWriter<'_>, rows: &[MetaRow]) -> StoreResult<()> {
    for row in rows {
        writer.set_meta(row.key, &row.value)?;
    }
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
/// (no surviving rows, an extractor-version change, or a macro-rule key change in a mostly
/// C-family tree) and for a C-family file after a key change, else when it has no row, or its
/// mtime or size changed and so did its content.
fn would_normally_write(plan: &Plan, record: &FileRecord) -> bool {
    if plan.bulk || (plan.reextract_c_family && is_c_family(&extension_of(&record.relative_path))) {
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

#[expect(
    clippy::too_many_arguments,
    reason = "predates the 7-parameter limit; group the parameters when the function is next changed"
)]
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
        // Every committed chunk is consistent on its own: stopping between two is safe.
        check_cancelled(hooks)?;
        if let Some(token) = hooks.token() {
            token.tick();
        }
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

/// Indexes exactly one file (the `inspect` path): a C-family file brings the whole index up to
/// date through `host` first (macro revalidation; a daemon's watch can spare the walk); then
/// stat, read, stat again, retrying up to 3 times when mtime, size or inode changed; the file is
/// indexed even under dot or ignored directories.
pub fn validate_file(
    root: &Path,
    store: &mut Store,
    file: &Path,
    hooks: &mut dyn IndexHooks,
    host: &dyn IndexHost,
    options: &IndexOptions,
) -> Result<ValidatedFile, CliError> {
    let absolute = canonical_file_path(root, file);
    let absolute_text = absolute.to_string_lossy().into_owned();
    let extension = extension_of(&absolute_text);
    let macro_rules = if is_c_family(&extension) {
        host.refresh(root, store, hooks, options)?.macro_rules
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

/// Indexes one file from supplied content.
#[expect(
    clippy::too_many_arguments,
    reason = "predates the 7-parameter limit; group the parameters when the function is next changed"
)]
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
        == Some(REFERENCE_EXTRACTOR_VERSION)
        && store
            .get_meta(META_SYMBOL_VERSION)
            .map_err(store_error)?
            .as_deref()
            == Some(SYMBOL_EXTRACTOR_VERSION);
    let refresh = !versions_ok && had_rows;

    if discovery::looks_binary_text(source)
        || discovery::is_generated_name(base_name(absolute))
        || discovery::looks_minified(extension, source)
    {
        if existing.is_some() {
            let _lock = lock_writer(store, hooks)?;
            store.delete_file(relative).map_err(store_error)?;
        }
        return Ok(false);
    }
    let hash = hash_content(source);
    if let Some(stamp) = &existing
        && stamp.file_hash == hash
        && !refresh
    {
        // `lastIndexed` is the only other effect of the touch; skip the write when
        // nothing it stores would change.
        if stamp.mtime_ms != stat.mtime_ms || stamp.size != stat.size {
            let _lock = lock_writer(store, hooks)?;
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
    let extraction = ace_lang::extract_file(relative, extension, source, rules);
    let body = body_text(source, extraction.as_ref().map(|e| e.symbols.as_slice()));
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
    let _lock = lock_writer(store, hooks)?;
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
                store.set_meta(META_REFERENCE_VERSION, REFERENCE_EXTRACTOR_VERSION)?;
                store.set_meta(META_SYMBOL_VERSION, SYMBOL_EXTRACTOR_VERSION)?;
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
}
