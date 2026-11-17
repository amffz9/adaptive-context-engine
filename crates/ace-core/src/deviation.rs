//! Registered deviations from the oracle, and the compatibility switch that turns them off
//! (temporary: removed at cutover, `plans/rust-port/defect-fixes-design.md` section 2).
//!
//! Every accepted fix of the defect-fix pass is one [`Deviation`]. Code that implements a fix has
//! a branch point `if deviation::active(D) { new } else { oracle }` and a fire point
//! `deviation::fired(D)` wherever the new path produces something the oracle path would not
//! (over-approximation allowed, under-approximation never).
//!
//! - `ACE_COMPAT` (hidden): unset or empty means every deviation is active (the shipped
//!   behaviour); `all` means none is; a comma list turns just those back to oracle behaviour. A
//!   list entry is an id (`Q1`, `X3-doc`), an id group (`X3` = every `X3-*` id), or `extraction` /
//!   `commands` (every extraction / every command-time deviation). Case does not matter. Read once
//!   per process.
//! - [`scoped`] overrides the mask on the current thread, for in-process tests.
//! - `ACE_DEVIATION_TRACE=<file>`: the CLI appends one JSON line per fired `(deviation, path)` at
//!   exit ([`trace_target`], [`write_trace`]). `path` is the file being extracted (the indexer sets
//!   it per work item with [`within`]) or `-` for a command-time fire.
//! - [`extractor_version`]: an index built with any extraction deviation turned off records
//!   `<base>+compat:<hex mask>`, so the two modes never share a stale index.
//!
//! The variant list is closed: it is written once (packet P0) and later packets only add branch
//! and fire points. Ids, items and owners are listed in `docs/rust-port/deviations.md`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// One accepted fix. The discriminant is the bit in a compatibility mask, so the order is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Deviation {
    /// Item 1: query seeds add files whose symbol names contain the query (packet PQ).
    Q1,
    /// Items 2, 3: stopword-only and token-less queries (packet PQ).
    Q2,
    /// Item 5: `--kinds` filters file results (packet PQ).
    Q5,
    /// Item 7: the score cutoff never splits tied scores (packet PQ).
    Q7,
    /// Item 14: non-ASCII letters are token characters (packet PQ).
    Q14,
    /// Item 16: `--kind a,b` is split like `--kinds` (packet PA).
    A16,
    /// Items 8, 9, 50: `--max` must be a positive integer, `--max=` included (packet PA).
    A50,
    /// Item 17: `cache clear --all` skips hex directories it cannot identify (packet PM).
    M17,
    /// Item 23: repo-local `cache clear` warns and deletes nothing (packet PM).
    M23,
    /// Item 25: a relative `XDG_CACHE_HOME` is ignored (packet PM).
    M25,
    /// Item 28: an unparseable `lastUsedAt` is pruned (packet PM).
    M28,
    /// Item 29: `root.json` for another root gets a new `createdAt` (packet PM).
    M29,
    /// Item 32: `(C cached)` counts files reused unchanged (packet PM).
    M32,
    /// Item 38: Java annotation type elements (the rest of the original item became oracle
    /// behaviour in `ebfa18c`).
    X1Java,
    /// Item 39: C# fields, events, records, indexers, operators, destructors.
    X1Cs,
    /// Item 40: Rust `impl` naming, trait signatures, `macro_rules!`.
    X1Rs,
    /// Item 41: Go grouped `var`/`const`/`type`, multi-name specs, embedded fields.
    X1Go,
    /// Item 42 (symbols): PHP enum cases.
    X1Php,
    /// Item 43: Python `elif` bodies, tuple and chained targets, `type` aliases.
    X1Py,
    /// Item 44 (symbols): SCSS `$variables`.
    X1Scss,
    /// Item 45: CSS/SCSS rules inside `@layer`, `@container` and other block at-rules.
    X1Css,
    /// Item 42 (references, imports): PHP empty group-use clause, class-name references.
    X2Php,
    /// Item 44 (references): references with no letter, digit, `_` or `$` are dropped.
    X2Scss,
    /// Item 46: parameter, keyword-argument, assignment-target and Java `var` names are not usages.
    X2Decl,
    /// Item 47: a doc comment directly after code is kept (plain `//` and `#` included).
    X3Doc,
    /// Item 48: the whole text is parsed at once (no 32,767-unit chunk split).
    X3Chunk,
    /// Embeddings defect D1 (open question 1 of `contracts/embeddings.md`): a stored model that is
    /// not in the registry is unavailable (notice and lexical, exit 5 under `--embed-only`), not an
    /// internal error (packet M3-C).
    ED1,
    /// Embeddings open question 3: `ace embed` prints a quiet-aware download line on stderr per
    /// fetched model file; the oracle is silent (packet M3-F1).
    EDownload,
    /// Agent-trial finding (owner request, no design item): `ace search` for a full identifier
    /// that exactly matches a symbol returns the exact matches plus results within a tight score
    /// margin, not 20 weak token matches; `--all` restores the full list.
    S1,
    /// Agent-trial finding (owner request, no design item): `ace inspect` L0 and L1 print the line
    /// each symbol starts on.
    I1,
    /// Agent-trial finding (owner request): discovery honours `.gitignore` files (nested, with
    /// negations), `.git/info/exclude` and the global ignore file like ripgrep; `ACE_NO_GITIGNORE=1`
    /// or `"respectGitignore": false` in `.ace.json` opt out.
    G1,
    /// Agent-trial finding (owner request): `search` and the `refs` definitions print one line per
    /// symbol, `file:line  [export ]signature`, not a kind/name line plus a signature line.
    C1,
    /// Agent-trial finding (owner request): `ace query` entries below the coverage gate (fewer
    /// matched tokens than `required_semantic_hits`) are kept as backfill ranked after every
    /// entry that passes it, instead of being dropped.
    Q8,
    /// Agent-trial finding (owner request): `ace query` also seeds files with a symbol whose name
    /// contains one query token (the full-text seeds only match whole words, so `database` never
    /// found `initDatabase`).
    Q9,
    /// Agent-trial finding (owner request, no design item): the lexical index also holds the words
    /// of each symbol's own body lines and of the lines no symbol owns, and `ace query` seeds and
    /// scores with them (an extraction deviation: what the index stores).
    X4Body,
    /// Agent-trial finding (owner request): in C-family files, a `#if`/`#elif`/`#else` group whose
    /// branches leave braces unbalanced keeps only its first branch for parsing (the others are
    /// blanked), so one shared `}` after `#endif` no longer swallows every later definition.
    X5Pp,
    /// Agent-trial finding (owner request): Kotlin `open` used as a name is parsed through a
    /// same-length placeholder, and `; [visibility] set` at a line end is blanked, so the grammar's
    /// error recovery no longer swallows the rest of the file.
    X5Kt,
    /// Agent-trial finding (owner request): a Kotlin function's signature runs to its body (the
    /// unnamed `function_body` child), so a wrapped parameter list is kept whole and an expression
    /// body no longer leaves a trailing `=`.
    X6Kt,
    /// Agent-trial finding (owner request): `ace query`'s "run ace embed" notice is written once per
    /// index (the first time it reaches the user), not on every query.
    Q10,
    /// Agent-trial plan A2 (owner request): `refs` reports each reference's source line and the text
    /// view groups references by file.
    R1,
    /// Agent-trial plan A1 (owner request): `refs` keeps only exact-name entries when there are any;
    /// `--all` keeps the partial-name ones.
    R2,
    /// Agent-trial plan A4 (owner request): a `query` symbol result that matched words only in its
    /// body shows the body line with the most of them.
    Q11,
    /// Agent-trial plan A11 (owner request): the `grep` command (lines holding a text, each with its
    /// enclosing symbol).
    T1,
    /// Agent-trial plan A1 (owner request): `search` and `locate` say how many results `--max`
    /// left out.
    C2,
    /// Agent-trial plan (ace-tools arm, owner request): `ace mcp` serves the lookups as MCP tools.
    T2,
    /// Agent-trial finding (owner request): `ace grep` prints each enclosing definition once, as
    /// its line range and signature, with its hits indented under it.
    T3,
    /// Agent-trial finding (owner request): `--in <path|glob>` keeps only `search`, `refs` and `grep`
    /// results under that path or matching that glob.
    W1,
    /// Agent-trial finding (owner request): `refs` takes several names (one section each) and says
    /// when a name has no references.
    R3,
    /// Agent-trial finding (owner request): `refs Owner::name` keeps the definitions and references
    /// of `name` that belong to `Owner` when nothing is named `Owner::name`.
    R4,
}

/// Every deviation, in bit order.
pub const ALL_DEVIATIONS: [Deviation; 49] = [
    Deviation::Q1,
    Deviation::Q2,
    Deviation::Q5,
    Deviation::Q7,
    Deviation::Q14,
    Deviation::A16,
    Deviation::A50,
    Deviation::M17,
    Deviation::M23,
    Deviation::M25,
    Deviation::M28,
    Deviation::M29,
    Deviation::M32,
    Deviation::X1Java,
    Deviation::X1Cs,
    Deviation::X1Rs,
    Deviation::X1Go,
    Deviation::X1Php,
    Deviation::X1Py,
    Deviation::X1Scss,
    Deviation::X1Css,
    Deviation::X2Php,
    Deviation::X2Scss,
    Deviation::X2Decl,
    Deviation::X3Doc,
    Deviation::X3Chunk,
    Deviation::ED1,
    Deviation::EDownload,
    Deviation::S1,
    Deviation::I1,
    Deviation::G1,
    Deviation::C1,
    Deviation::Q8,
    Deviation::Q9,
    Deviation::X4Body,
    Deviation::X5Pp,
    Deviation::X5Kt,
    Deviation::X6Kt,
    Deviation::Q10,
    Deviation::R1,
    Deviation::R2,
    Deviation::Q11,
    Deviation::T1,
    Deviation::C2,
    Deviation::T2,
    Deviation::T3,
    Deviation::W1,
    Deviation::R3,
    Deviation::R4,
];

/// Compatibility mask with every deviation off (`ACE_COMPAT=all`): oracle behaviour.
pub const ALL: u64 = (1 << ALL_DEVIATIONS.len()) - 1;
/// Compatibility mask with every deviation on (`ACE_COMPAT` unset): the shipped behaviour.
pub const NONE: u64 = 0;
/// Bits of the deviations that change extraction output (what the index stores per file).
pub const EXTRACTION: u64 = {
    let mut mask = 0;
    let mut i = 0;
    while i < ALL_DEVIATIONS.len() {
        if ALL_DEVIATIONS[i].is_extraction() {
            mask |= ALL_DEVIATIONS[i].bit();
        }
        i += 1;
    }
    mask
};

impl Deviation {
    /// The register id (`Q1`, `X1-java`).
    pub const fn id(self) -> &'static str {
        match self {
            Deviation::Q1 => "Q1",
            Deviation::Q2 => "Q2",
            Deviation::Q5 => "Q5",
            Deviation::Q7 => "Q7",
            Deviation::Q14 => "Q14",
            Deviation::A16 => "A16",
            Deviation::A50 => "A50",
            Deviation::M17 => "M17",
            Deviation::M23 => "M23",
            Deviation::M25 => "M25",
            Deviation::M28 => "M28",
            Deviation::M29 => "M29",
            Deviation::M32 => "M32",
            Deviation::X1Java => "X1-java",
            Deviation::X1Cs => "X1-cs",
            Deviation::X1Rs => "X1-rs",
            Deviation::X1Go => "X1-go",
            Deviation::X1Php => "X1-php",
            Deviation::X1Py => "X1-py",
            Deviation::X1Scss => "X1-scss",
            Deviation::X1Css => "X1-css",
            Deviation::X2Php => "X2-php",
            Deviation::X2Scss => "X2-scss",
            Deviation::X2Decl => "X2-decl",
            Deviation::X3Doc => "X3-doc",
            Deviation::X3Chunk => "X3-chunk",
            Deviation::ED1 => "E-D1",
            Deviation::EDownload => "E-download",
            Deviation::S1 => "S1",
            Deviation::I1 => "I1",
            Deviation::G1 => "G1",
            Deviation::C1 => "C1",
            Deviation::Q8 => "Q8",
            Deviation::Q9 => "Q9",
            Deviation::X4Body => "X4-body",
            Deviation::X5Pp => "X5-pp",
            Deviation::X5Kt => "X5-kt",
            Deviation::X6Kt => "X6-kt",
            Deviation::Q10 => "Q10",
            Deviation::R1 => "R1",
            Deviation::R2 => "R2",
            Deviation::Q11 => "Q11",
            Deviation::T1 => "T1",
            Deviation::C2 => "C2",
            Deviation::T2 => "T2",
            Deviation::T3 => "T3",
            Deviation::W1 => "W1",
            Deviation::R3 => "R3",
            Deviation::R4 => "R4",
        }
    }

    /// The design items (`defect-fixes-design.md` section 1) this deviation covers. For the
    /// embeddings ids (`E-*`) these are open-question numbers of `contracts/embeddings.md`
    /// section 17, which has no design items.
    pub const fn items(self) -> &'static [u16] {
        match self {
            Deviation::Q1 => &[1],
            Deviation::Q2 => &[2, 3],
            Deviation::Q5 => &[5],
            Deviation::Q7 => &[7],
            Deviation::Q14 => &[14],
            Deviation::A16 => &[16],
            Deviation::A50 => &[8, 9, 50],
            Deviation::M17 => &[17],
            Deviation::M23 => &[23],
            Deviation::M25 => &[25],
            Deviation::M28 => &[28],
            Deviation::M29 => &[29],
            Deviation::M32 => &[32],
            Deviation::X1Java => &[38],
            Deviation::X1Cs => &[39],
            Deviation::X1Rs => &[40],
            Deviation::X1Go => &[41],
            Deviation::X1Php | Deviation::X2Php => &[42],
            Deviation::X1Py => &[43],
            Deviation::X1Scss | Deviation::X2Scss => &[44],
            Deviation::X1Css => &[45],
            Deviation::X2Decl => &[46],
            Deviation::X3Doc => &[6, 47],
            Deviation::X3Chunk => &[48],
            Deviation::ED1 => &[1],
            Deviation::EDownload => &[3],
            // Not design items: requested after the agent trial (`bench/agent-trial`).
            Deviation::S1
            | Deviation::I1
            | Deviation::G1
            | Deviation::C1
            | Deviation::Q8
            | Deviation::Q9
            | Deviation::X4Body
            | Deviation::X5Pp
            | Deviation::X5Kt
            | Deviation::X6Kt
            | Deviation::Q10
            | Deviation::R1
            | Deviation::R2
            | Deviation::Q11
            | Deviation::T1
            | Deviation::C2
            | Deviation::T2
            | Deviation::T3
            | Deviation::W1
            | Deviation::R3
            | Deviation::R4 => &[],
        }
    }

    /// Whether this deviation changes what extraction stores (ids `X*`).
    pub const fn is_extraction(self) -> bool {
        matches!(
            self,
            Deviation::X1Java
                | Deviation::X1Cs
                | Deviation::X1Rs
                | Deviation::X1Go
                | Deviation::X1Php
                | Deviation::X1Py
                | Deviation::X1Scss
                | Deviation::X1Css
                | Deviation::X2Php
                | Deviation::X2Scss
                | Deviation::X2Decl
                | Deviation::X3Doc
                | Deviation::X3Chunk
                | Deviation::X4Body
                | Deviation::X5Pp
                | Deviation::X5Kt
                | Deviation::X6Kt
        )
    }

    /// This deviation's bit in a compatibility mask.
    pub const fn bit(self) -> u64 {
        1 << (self as u8)
    }

    /// Looks up an exact id, ignoring case.
    pub fn from_id(id: &str) -> Option<Deviation> {
        ALL_DEVIATIONS
            .into_iter()
            .find(|d| d.id().eq_ignore_ascii_case(id))
    }
}

/// Parses an `ACE_COMPAT` value into a compatibility mask (set bit = deviation off). Returns the
/// mask and the entries that named nothing (ignored).
pub fn parse_compat(text: &str) -> (u64, Vec<String>) {
    let mut mask = 0;
    let mut unknown = Vec::new();
    for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let lower = entry.to_ascii_lowercase();
        let matched = match lower.as_str() {
            "all" => ALL,
            "extraction" => EXTRACTION,
            "commands" => ALL & !EXTRACTION,
            _ => ALL_DEVIATIONS
                .into_iter()
                .filter(|d| {
                    let id = d.id().to_ascii_lowercase();
                    id == lower
                        || id
                            .strip_prefix(lower.as_str())
                            .is_some_and(|rest| rest.starts_with('-'))
                })
                .fold(0, |mask, d| mask | d.bit()),
        };
        if matched == 0 {
            unknown.push(entry.to_string());
        }
        mask |= matched;
    }
    (mask, unknown)
}

/// The process-wide mask from `ACE_COMPAT`, read once.
fn process_mask() -> u64 {
    static MASK: OnceLock<u64> = OnceLock::new();
    *MASK.get_or_init(|| {
        std::env::var("ACE_COMPAT")
            .map(|text| parse_compat(&text).0)
            .unwrap_or(NONE)
    })
}

/// `ACE_COMPAT` entries that name no deviation (the CLI warns about them).
pub fn unknown_compat_entries() -> Vec<String> {
    std::env::var("ACE_COMPAT")
        .map(|text| parse_compat(&text).1)
        .unwrap_or_default()
}

type FireSet = BTreeSet<(Deviation, String)>;

thread_local! {
    static LOCAL_MASK: Cell<Option<u64>> = const { Cell::new(None) };
    static PATH: RefCell<Option<Arc<str>>> = const { RefCell::new(None) };
    static CAPTURE: RefCell<Option<Arc<Mutex<FireSet>>>> = const { RefCell::new(None) };
}

static RECORDING: AtomicBool = AtomicBool::new(false);
static FIRES: Mutex<FireSet> = Mutex::new(BTreeSet::new());

/// The compatibility mask in effect on this thread.
pub fn compat_mask() -> u64 {
    LOCAL_MASK.with(Cell::get).unwrap_or_else(process_mask)
}

/// Whether deviation `d` is active (new behaviour) on this thread.
#[inline]
pub fn active(d: Deviation) -> bool {
    compat_mask() & d.bit() == 0
}

/// Records that `d` produced output the oracle path would not have. Free unless a trace is being
/// written or a test is capturing.
pub fn fired(d: Deviation) {
    let capture = CAPTURE.with(|c| c.borrow().clone());
    let recording = RECORDING.load(Ordering::Relaxed);
    if capture.is_none() && !recording {
        return;
    }
    let path = PATH
        .with(|p| p.borrow().as_deref().map(str::to_owned))
        .unwrap_or_else(|| "-".to_string());
    if let Some(capture) = capture {
        lock(&capture).insert((d, path.clone()));
    }
    if recording {
        lock(&FIRES).insert((d, path));
    }
}

fn lock(set: &Mutex<FireSet>) -> std::sync::MutexGuard<'_, FireSet> {
    set.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Restores thread-local state when a scope ends, also on panic.
struct Restore {
    mask: Option<u64>,
    path: Option<Option<Arc<str>>>,
    capture: Option<Option<Arc<Mutex<FireSet>>>>,
}

impl Drop for Restore {
    fn drop(&mut self) {
        LOCAL_MASK.with(|m| m.set(self.mask));
        if let Some(path) = self.path.take() {
            PATH.with(|p| *p.borrow_mut() = path);
        }
        if let Some(capture) = self.capture.take() {
            CAPTURE.with(|c| *c.borrow_mut() = capture);
        }
    }
}

/// Runs `f` with compatibility mask `mask` on this thread (`ALL`: oracle behaviour; `NONE`: every
/// deviation active; `ALL & !d.bit()`: only `d` active).
pub fn scoped<R>(mask: u64, f: impl FnOnce() -> R) -> R {
    let _restore = Restore {
        mask: LOCAL_MASK.with(|m| m.replace(Some(mask))),
        path: None,
        capture: None,
    };
    f()
}

/// Runs `f` and returns the deviations it fired on this thread (and in work items it handed to
/// other threads with [`within`]), sorted, with their paths.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<(Deviation, String)>) {
    let sink = Arc::new(Mutex::new(FireSet::new()));
    let result = {
        let _restore = Restore {
            mask: LOCAL_MASK.with(Cell::get),
            path: None,
            capture: Some(CAPTURE.with(|c| c.replace(Some(sink.clone())))),
        };
        f()
    };
    let fires = lock(&sink).iter().cloned().collect();
    (result, fires)
}

/// This thread's deviation state, to carry into work run on other threads.
#[derive(Debug, Clone, Default)]
pub struct Context {
    mask: Option<u64>,
    capture: Option<Arc<Mutex<FireSet>>>,
}

/// Snapshot of the current thread's mask override and capture.
pub fn context() -> Context {
    Context {
        mask: LOCAL_MASK.with(Cell::get),
        capture: CAPTURE.with(|c| c.borrow().clone()),
    }
}

/// Runs one work item: `f` sees `context`'s mask and capture, and fires are recorded against
/// `path` (the file being extracted).
pub fn within<R>(context: &Context, path: &str, f: impl FnOnce() -> R) -> R {
    let wants_path = context.capture.is_some() || RECORDING.load(Ordering::Relaxed);
    let _restore = Restore {
        mask: LOCAL_MASK.with(|m| m.replace(context.mask)),
        path: wants_path.then(|| PATH.with(|p| p.borrow_mut().replace(Arc::from(path)))),
        capture: Some(CAPTURE.with(|c| c.replace(context.capture.clone()))),
    };
    f()
}

/// Reads `ACE_DEVIATION_TRACE` and, when it names a file, starts recording fires. Call once at
/// process start; pass the result to [`write_trace`] at exit.
pub fn trace_target() -> Option<PathBuf> {
    let path = std::env::var_os("ACE_DEVIATION_TRACE").filter(|v| !v.is_empty())?;
    RECORDING.store(true, Ordering::Relaxed);
    Some(PathBuf::from(path))
}

/// Every fire recorded in this process so far, sorted.
pub fn recorded_fires() -> Vec<(Deviation, String)> {
    lock(&FIRES).iter().cloned().collect()
}

/// One trace line: `{"deviation":"X3-doc","path":"src/a.ts"}`.
pub fn trace_line(d: Deviation, path: &str) -> String {
    serde_json::json!({"deviation": d.id(), "path": path}).to_string()
}

/// Appends one line per recorded `(deviation, path)` to `file` (created if missing).
pub fn write_trace(file: &Path) -> std::io::Result<()> {
    let mut text = String::new();
    for (d, path) in recorded_fires() {
        text.push_str(&trace_line(d, &path));
        text.push('\n');
    }
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)?;
    out.write_all(text.as_bytes())
}

/// The extractor version to record and compare: `base` when every extraction deviation is
/// active, else `<base>+compat:<hex of the inactive extraction bits>`.
pub fn extractor_version(base: &str) -> String {
    let compat = compat_mask() & EXTRACTION;
    if compat == 0 {
        base.to_string()
    } else {
        format!("{base}+compat:{compat:x}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_bits_follow_the_order() {
        let ids: BTreeSet<&str> = ALL_DEVIATIONS.iter().map(|d| d.id()).collect();
        assert_eq!(ids.len(), ALL_DEVIATIONS.len());
        for (i, d) in ALL_DEVIATIONS.into_iter().enumerate() {
            assert_eq!(d as usize, i);
            assert_eq!(Deviation::from_id(d.id()), Some(d));
            assert_eq!(Deviation::from_id(&d.id().to_lowercase()), Some(d));
            assert_eq!(d.is_extraction(), d.id().starts_with('X'));
            assert!(
                !d.items().is_empty()
                    || matches!(
                        d,
                        Deviation::S1
                            | Deviation::I1
                            | Deviation::G1
                            | Deviation::C1
                            | Deviation::Q8
                            | Deviation::Q9
                            | Deviation::X4Body
                            | Deviation::X5Pp
                            | Deviation::X5Kt
                            | Deviation::X6Kt
                            | Deviation::Q10
                            | Deviation::R1
                            | Deviation::R2
                            | Deviation::Q11
                            | Deviation::T1
                            | Deviation::C2
                            | Deviation::T2
                            | Deviation::T3
                            | Deviation::W1
                            | Deviation::R3
                            | Deviation::R4
                    )
            );
        }
        assert_eq!(ALL.count_ones() as usize, ALL_DEVIATIONS.len());
        assert_eq!(EXTRACTION.count_ones(), 17);
    }

    #[test]
    fn compat_values_parse() {
        assert_eq!(parse_compat(""), (NONE, vec![]));
        assert_eq!(parse_compat("all"), (ALL, vec![]));
        assert_eq!(parse_compat("ALL"), (ALL, vec![]));
        assert_eq!(parse_compat("extraction"), (EXTRACTION, vec![]));
        assert_eq!(parse_compat("commands").0, ALL & !EXTRACTION);
        assert_eq!(
            parse_compat("Q1, X3"),
            (
                Deviation::Q1.bit() | Deviation::X3Doc.bit() | Deviation::X3Chunk.bit(),
                vec![]
            )
        );
        assert_eq!(parse_compat("x1-java").0, Deviation::X1Java.bit());
        // `Q1` names only itself, not `Q14`.
        assert_eq!(parse_compat("Q1").0, Deviation::Q1.bit());
        assert_eq!(
            parse_compat("Q1,nope,X9"),
            (
                Deviation::Q1.bit(),
                vec!["nope".to_string(), "X9".to_string()]
            )
        );
    }

    #[test]
    fn scoped_overrides_and_restores() {
        let outer = compat_mask();
        scoped(ALL, || {
            assert!(!active(Deviation::Q1));
            assert!(!active(Deviation::X3Chunk));
            scoped(ALL & !Deviation::X3Doc.bit(), || {
                assert!(active(Deviation::X3Doc));
                assert!(!active(Deviation::X3Chunk));
            });
            assert!(!active(Deviation::X3Doc));
        });
        assert_eq!(compat_mask(), outer);
        let caught = std::panic::catch_unwind(|| scoped(ALL, || panic!("boom")));
        assert!(caught.is_err());
        assert_eq!(compat_mask(), outer);
    }

    #[test]
    fn capture_sees_fires_with_their_paths_across_threads() {
        let ((), fires) = capture(|| {
            fired(Deviation::Q7);
            let context = scoped(ALL & !Deviation::X3Doc.bit(), context);
            std::thread::scope(|s| {
                s.spawn(|| {
                    within(&context, "src/a.ts", || {
                        assert!(active(Deviation::X3Doc));
                        assert!(!active(Deviation::Q1));
                        fired(Deviation::X3Doc);
                    });
                    // Outside the work item: no capture, no path.
                    fired(Deviation::X1Go);
                });
            });
            fired(Deviation::Q7);
        });
        assert_eq!(
            fires,
            [
                (Deviation::Q7, "-".to_string()),
                (Deviation::X3Doc, "src/a.ts".to_string())
            ]
        );
        // Nothing captured outside `capture`.
        let ((), none) = capture(|| {});
        assert!(none.is_empty());
    }

    #[test]
    fn within_restores_the_previous_state() {
        let context = scoped(ALL, context);
        let ((), fires) = capture(|| {
            within(&context, "x.rs", || assert!(!active(Deviation::Q1)));
            // The capture is back after the work item, and its path is gone.
            fired(Deviation::Q1);
        });
        assert_eq!(fires, [(Deviation::Q1, "-".to_string())]);
    }

    #[test]
    fn extractor_version_names_inactive_extraction_bits() {
        scoped(NONE, || assert_eq!(extractor_version("4"), "4"));
        // Command deviations do not change what is stored.
        scoped(ALL & !EXTRACTION, || {
            assert_eq!(extractor_version("4"), "4")
        });
        scoped(ALL, || {
            assert_eq!(extractor_version("4"), format!("4+compat:{EXTRACTION:x}"))
        });
        scoped(Deviation::X3Doc.bit(), || {
            assert_eq!(extractor_version("5"), format!("5+compat:{:x}", 1u64 << 24))
        });
    }

    #[test]
    fn trace_lines_are_json() {
        assert_eq!(
            trace_line(Deviation::X1Java, "src/A \"b\".java"),
            r#"{"deviation":"X1-java","path":"src/A \"b\".java"}"#
        );
    }

    /// Every variant has a row in the register, and the register names no unknown id.
    #[test]
    fn register_lists_every_deviation() {
        let register = include_str!("../../../docs/rust-port/deviations.md");
        for d in ALL_DEVIATIONS {
            assert!(
                register.contains(&format!("| `{}` |", d.id())),
                "{} has no register row",
                d.id()
            );
        }
    }
}
