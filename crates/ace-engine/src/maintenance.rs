//! `ace reindex` and `ace cache list | prune | clear`. Packet M2a.
//! Contract: `plans/rust-port/contracts/maintenance.md` (sections 2, 3, 5, 8), with the owner's
//! milestone 2 decisions: `reindex` builds once (under the writer lock, one bulk transaction);
//! `cache` never removes anything from the working directory by accident.
//! Oracle: `src/engine.ts` (`cmdReindex` 728-736, the `cache` branch of `runAce` 1102-1134),
//! `src/render.ts` (`renderText` `cache`, `renderReindex`), `src/index-location.ts`.
//!
//! The command functions are pure in the same sense as the others in [`crate::commands`]: a plain
//! request in, an envelope out; the front end converts its parsed command into these requests,
//! renders the envelope with [`render_reindex_text`] / [`render_cache_text`] (text) or as JSON.

use crate::commands::RunEnv;
use crate::indexer::{self, IndexHooks, IndexMode, IndexSummary};
use crate::location::{self, CacheEntry, Env};
use ace_core::deviation::{self, Deviation};
use ace_core::envelope::{CliError, Envelope, ErrorCode, SCHEMA_VERSION};
use ace_core::text::js_number;
use ace_store::Store;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// `ace reindex [--root <path>]` (no positionals, no command flags).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReindexRequest {
    /// The last `--root` value; `""` counts as absent.
    pub root: Option<String>,
}

/// `ace cache <action> [--all] [--older-than <N>d] [--root <path>]` (defined in `ace-core` so the
/// front end can build it).
pub use ace_core::request::CacheRequest;

/// The usage line for a missing, unknown or repeated `cache` action.
pub const CACHE_USAGE: &str =
    "Usage: ace cache list | prune [--older-than <N>d] | clear [--root <path> | --all]";
const ALL_USAGE: &str = "--all is only valid for cache clear, without --root";
const OLDER_THAN_USAGE: &str =
    "--older-than requires a non-negative integer followed by d, for cache prune";
/// Registered deviation (owner decision (a)): with `ACE_INDEX_DIR` empty (or unset while the
/// working directory is the cache base), `prune` and `clear` refuse instead of deleting
/// directories from the working directory.
pub const CWD_BASE_REFUSAL: &str = "ACE_INDEX_DIR is empty, so the index directory is the current directory; refusing to remove cached indexes from it (set ACE_INDEX_DIR to the index directory, e.g. ACE_INDEX_DIR=.)";

/// Default `--older-than` for `prune`, in days.
const DEFAULT_PRUNE_DAYS: f64 = 30.0;
const DAY_MS: f64 = 86_400_000.0;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn usage(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Usage, message)
}

fn internal(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Internal, message)
}

fn io_error(error: &std::io::Error) -> CliError {
    internal(error.to_string())
}

fn ok_envelope(root: &Path, command: &str, data: Value) -> Envelope {
    Envelope {
        ok: true,
        command: command.to_string(),
        root: root.to_string_lossy().into_owned(),
        data,
        error: None,
        warnings: Vec::new(),
        suggestions: Vec::new(),
        stats: json!({}),
        schema_version: SCHEMA_VERSION,
    }
}

// ── reindex ──────────────────────────────────────────────────────

/// `ace reindex`: resolve the root (reported through `hooks.root`), prepare the index location,
/// then rebuild the whole index once, under the writer lock, in one bulk transaction.
///
/// stderr through `hooks`: progress before each candidate; then, when the rebuild found new or
/// changed files against the previous index, the oracle's first-pass line
/// `[ace] indexed N files (C cached) in Tms` with N those files and C the rows before (the oracle
/// builds twice and prints it for its first pass; see deviation (b)).
/// Envelope `data`: `{indexed, elapsedMs}`, `indexed` = files written by the rebuild.
pub fn cmd_reindex(
    request: &ReindexRequest,
    cwd: &Path,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let root = location::resolve_root(cwd, &env.env, request.root.as_deref())?;
    hooks.root(&root);
    let index = location::locate_index(&root, cwd, &env.env)?;
    let mut store = Store::open(&index.db_path).map_err(|error| internal(error.to_string()))?;
    let started = Instant::now();
    let summary =
        indexer::index_project_mode(&root, &mut store, hooks, &env.index, IndexMode::Rebuild)?;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if summary.changed > 0 {
        hooks.indexed(&IndexSummary {
            indexed: summary.changed,
            ..summary.clone()
        });
    }
    Ok(ok_envelope(
        &root,
        "reindex",
        json!({"indexed": summary.indexed, "elapsedMs": elapsed_ms}),
    ))
}

// ── cache ────────────────────────────────────────────────────────

/// The three `cache` actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheAction {
    List,
    Prune,
    Clear,
}

impl CacheAction {
    fn parse(text: &str) -> Option<CacheAction> {
        match text {
            "list" => Some(CacheAction::List),
            "prune" => Some(CacheAction::Prune),
            "clear" => Some(CacheAction::Clear),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CacheAction::List => "list",
            CacheAction::Prune => "prune",
            CacheAction::Clear => "clear",
        }
    }
}

/// `--older-than` days: `^\d+d$` with ASCII digits whose value is a safe integer.
fn parse_older_than(text: &str) -> Option<f64> {
    let digits = text.strip_suffix('d')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let days = js_number(digits);
    (days <= MAX_SAFE_INTEGER).then_some(days)
}

/// Whether removing cached indexes from `base` would delete directories from the working
/// directory without the user naming it (`ACE_INDEX_DIR` empty, or unset while `base` is `cwd`).
fn base_is_implicit_cwd(base: &Path, cwd: &Path, env: &Env) -> bool {
    let named = env
        .ace_index_dir
        .as_deref()
        .is_some_and(|dir| !dir.is_empty());
    !named && location::canonical_root(base) == location::canonical_root(cwd)
}

fn paths_json(paths: &[PathBuf]) -> Value {
    Value::Array(
        paths
            .iter()
            .map(|path| Value::String(path.to_string_lossy().into_owned()))
            .collect(),
    )
}

/// `ace cache list | prune | clear`. Never indexes, opens a database, takes a lock, creates the
/// base directory or writes `root.json`.
///
/// Errors are usage errors (exit 2) or internal (I/O, exit 1). The envelope root of an error is
/// the root last passed to `hooks.root`, else the working directory as given: usage errors before
/// root resolution report the cwd; for `list`, `prune` and `clear --all` the root is
/// `canonical(cwd)` (`--root` and `ACE_ROOT` are not read); for `clear` it is the resolved root.
/// `now_ms` is injected for tests (`prune`'s cutoff).
pub fn run_cache(
    request: &CacheRequest,
    cwd: &Path,
    env: &Env,
    now_ms: i64,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let action = match request.positionals.as_slice() {
        [only] => CacheAction::parse(only),
        _ => None,
    }
    .ok_or_else(|| usage(CACHE_USAGE))?;
    let root_given = request.root.as_deref().is_some_and(|root| !root.is_empty());
    if request.all && (action != CacheAction::Clear || root_given) {
        return Err(usage(ALL_USAGE));
    }
    let older_than = match request.older_than.as_deref() {
        None => None,
        Some(text) => match (action, parse_older_than(text)) {
            (CacheAction::Prune, Some(days)) => Some(days),
            _ => return Err(usage(OLDER_THAN_USAGE)),
        },
    };
    let clear_root = action == CacheAction::Clear && !request.all;
    let root = if clear_root {
        location::resolve_root(cwd, env, request.root.as_deref())?
    } else {
        location::canonical_root(cwd)
    };
    hooks.root(&root);
    let base = location::cache_directory(cwd, env);
    if action != CacheAction::List && base_is_implicit_cwd(&base, cwd, env) {
        return Err(usage(CWD_BASE_REFUSAL));
    }
    let entries = location::list_cached_indexes(&base, cwd).map_err(|e| io_error(&e))?;
    let mut warnings = Vec::new();
    let (indexes, removed) = match action {
        CacheAction::List => (
            entries.iter().map(CacheEntry::to_json).collect(),
            Vec::new(),
        ),
        CacheAction::Prune => {
            let cutoff = now_ms as f64 - older_than.unwrap_or(DEFAULT_PRUNE_DAYS) * DAY_MS;
            let selected: Vec<CacheEntry> = entries
                .into_iter()
                .filter(|entry| {
                    !entry.root_exists
                        || match location::parse_date_ms(&entry.last_used_at) {
                            Some(used) => (used as f64) < cutoff,
                            // `M28`: an unparseable `lastUsedAt` is older than any cutoff (the
                            // next use of a live root rewrites it, so only unused roots keep it).
                            None if deviation::active(Deviation::M28) => {
                                deviation::fired(Deviation::M28);
                                true
                            }
                            None => false,
                        }
                })
                .collect();
            (Vec::new(), remove_selected(&selected)?)
        }
        CacheAction::Clear if request.all => (
            Vec::new(),
            location::clear_all_cached_indexes(&base).map_err(|e| io_error(&e))?,
        ),
        CacheAction::Clear => {
            let index = location::index_location(&root, cwd, env)?;
            let selected: Vec<CacheEntry> = if index.repo_local {
                // `M23`: say why nothing is removed (owner decision A2: warn, delete nothing).
                if deviation::active(Deviation::M23) {
                    deviation::fired(Deviation::M23);
                    warnings.push(format!(
                        "Repo-local index {} is not managed by ace cache; delete it to rebuild.",
                        index.db_path.to_string_lossy()
                    ));
                }
                Vec::new()
            } else {
                let directory = index.db_path.parent().map(Path::to_path_buf);
                entries
                    .into_iter()
                    .filter(|entry| Some(&entry.directory) == directory.as_ref())
                    .collect()
            };
            (Vec::new(), remove_selected(&selected)?)
        }
    };
    let mut data = Map::new();
    data.insert(
        "action".to_string(),
        Value::String(action.as_str().to_string()),
    );
    data.insert("indexes".to_string(), Value::Array(indexes));
    data.insert("removed".to_string(), paths_json(&removed));
    let mut envelope = ok_envelope(&root, "cache", Value::Object(data));
    envelope.warnings = warnings;
    Ok(envelope)
}

/// Removes the selected directories; returns their `indexPath`s in listing order.
fn remove_selected(selected: &[CacheEntry]) -> Result<Vec<PathBuf>, CliError> {
    location::remove_cached_indexes(selected).map_err(|e| io_error(&e))?;
    Ok(selected
        .iter()
        .map(|entry| entry.index_path.clone())
        .collect())
}

// ── text renderers ───────────────────────────────────────────────

/// A JSON value as a JavaScript template literal prints it (`undefined` when absent).
fn js_field(value: &Value, key: &str) -> String {
    match value.get(key) {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 1e21 && number.is_f64() => {
                format!("{float:.0}")
            }
            _ => number.to_string(),
        },
        Some(other @ (Value::Bool(_) | Value::Array(_) | Value::Object(_))) => other.to_string(),
    }
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// Text body for a `reindex` envelope's `data` (the front end trims the end and adds `\n`):
/// `Reindexed <indexed> files in <elapsedMs>ms. Cache saved.`
pub fn render_reindex_text(data: &Value) -> String {
    format!(
        "Reindexed {} files in {}ms. Cache saved.",
        js_field(data, "indexed"),
        js_field(data, "elapsedMs")
    )
}

/// Text body for a `cache` envelope's `data`: for `list`, each entry as
/// `<root>\n  <indexPath>  <sizeBytes> bytes  last used <lastUsedAt>  root exists|missing`,
/// joined by `\n` (no entries: `""`); otherwise `Removed <n> cached index(es).`
pub fn render_cache_text(data: &Value) -> String {
    if data.get("action").and_then(Value::as_str) == Some("list") {
        let entries = data
            .get("indexes")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        return entries
            .iter()
            .map(|entry| {
                format!(
                    "{}\n  {}  {} bytes  last used {}  root {}",
                    js_field(entry, "root"),
                    js_field(entry, "indexPath"),
                    js_field(entry, "sizeBytes"),
                    js_field(entry, "lastUsedAt"),
                    if truthy(entry.get("rootExists")) {
                        "exists"
                    } else {
                        "missing"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let removed = data
        .get("removed")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    format!("Removed {removed} cached index(es).")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_than_accepts_safe_day_counts_only() {
        assert_eq!(parse_older_than("0d"), Some(0.0));
        assert_eq!(parse_older_than("007d"), Some(7.0));
        assert_eq!(parse_older_than("30d"), Some(30.0));
        assert_eq!(
            parse_older_than("9007199254740991d"),
            Some(MAX_SAFE_INTEGER)
        );
        for bad in [
            "",
            "d",
            "3",
            "1.5d",
            "-1d",
            "+1d",
            " 1d",
            "1d ",
            "1D",
            "1dd",
            "١d",
            "0x10d",
            "9007199254740992d",
            "99999999999999999d",
        ] {
            assert_eq!(parse_older_than(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn text_renderers_follow_the_oracle() {
        assert_eq!(
            render_reindex_text(&json!({"indexed": 1, "elapsedMs": 4})),
            "Reindexed 1 files in 4ms. Cache saved."
        );
        assert_eq!(
            render_cache_text(&json!({"action": "prune", "indexes": [], "removed": ["/a", "/b"]})),
            "Removed 2 cached index(es)."
        );
        assert_eq!(
            render_cache_text(&json!({"action": "list", "indexes": [], "removed": []})),
            ""
        );
        let data = json!({"action": "list", "removed": [], "indexes": [
            {"root": "/r/a", "createdAt": "x", "lastUsedAt": "2026-11-10T19:12:26.068Z",
             "indexPath": "/i/331a0a178a68d41d/ace.db", "sizeBytes": 106496, "rootExists": true},
            {"extra": 1, "root": "/r/gone", "createdAt": "x", "lastUsedAt": "garbage",
             "indexPath": "/i/3e3df97b06d2908d/ace.db", "sizeBytes": 12.0, "rootExists": false},
        ]});
        assert_eq!(
            render_cache_text(&data),
            "/r/a\n  /i/331a0a178a68d41d/ace.db  106496 bytes  last used 2026-11-10T19:12:26.068Z  root exists\n/r/gone\n  /i/3e3df97b06d2908d/ace.db  12 bytes  last used garbage  root missing"
        );
    }
}
