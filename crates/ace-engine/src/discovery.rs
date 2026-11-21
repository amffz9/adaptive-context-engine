//! File discovery and change detection.

use ace_core::text::{compare_code_points, js_lower, looks_minified_text};
use ace_core::work::WorkToken;
use rayon::prelude::*;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// Result of `stat` on one candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum FileStat {
    /// A regular file.
    File { mtime_ms: f64, size: u64 },
    /// `ENOENT` or `ENOTDIR`: the row is removed.
    Absent,
    /// Not a regular file (a directory named `x.ts`): skipped.
    NotFile,
    /// Another error: the row is kept and a failure recorded.
    Failed(String),
}

/// Directory names never entered (exact, case-sensitive; directories only).
const IGNORED_DIRECTORY_NAMES: [&str; 9] = [
    "node_modules",
    "dist",
    "build",
    ".git",
    "vendor",
    "__pycache__",
    "target",
    "venv",
    ".venv",
];

const BINARY_SAMPLE: usize = 8000;
/// Paths seen between two ticks (and cancellation checks) of a walk or a stat sweep.
const TICK_EVERY: usize = 1000;
const MINIFIED_CHECK_EXTENSIONS: [&str; 4] = ["js", "mjs", "cjs", "css"];

/// Every file under `root` that is not hidden, generated or inside an ignored directory, sorted by
/// code point of the whole path. Unsupported types are candidates too: they are indexed for their
/// token count only.
pub fn discover(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    discover_filtered(root, None, None)
}

/// The ignore files a walk honours beyond the project's own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoreFiles {
    /// The user's global ignore file ([`global_ignore_file`]), applied inside a Git work tree.
    pub global: Option<PathBuf>,
}

/// [`discover_respecting_ignore_files`] (plus `ignore_files.global`) when `ignore_files` is
/// given, else [`discover`]. With a token the walk ticks it (per directory, or per 1,000
/// entries) and stops once it is cancelled, with an [`ErrorKind::Interrupted`] error.
pub fn discover_for(
    root: &Path,
    ignore_files: Option<&IgnoreFiles>,
    token: Option<&WorkToken>,
) -> std::io::Result<Vec<PathBuf>> {
    match ignore_files {
        Some(ignore_files) => walk_respecting_ignore_files(root, ignore_files, token),
        None => discover_filtered(root, None, token),
    }
}

/// The variables [`global_ignore_file`] reads: a request carries them to a daemon.
pub const GLOBAL_IGNORE_VARS: [&str; 5] = [
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "XDG_CONFIG_HOME",
    "HOME",
    "USERPROFILE",
];

/// The user's global ignore file, found as git and ripgrep find it but through `var` (the
/// request's variables, never the process's own): `core.excludesFile` from `GIT_CONFIG_GLOBAL`,
/// else `~/.gitconfig`, else `$XDG_CONFIG_HOME/git/config` (`~/.config/git/config`), else the
/// system config (`GIT_CONFIG_SYSTEM`, else `/etc/gitconfig`); without one,
/// `$XDG_CONFIG_HOME/git/ignore` (`~/.config/git/ignore`). `~` is the home directory: `HOME` on
/// Unix and `USERPROFILE` on Windows, else the account's.
pub fn global_ignore_file(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|value| !value.is_empty());
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = set(home_var)
        .or_else(crate::platform::password_database_home)
        .map(PathBuf::from);
    let config_home = set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".config")));
    let excludes = |path: Option<PathBuf>| {
        let text = std::fs::read(path?).ok()?;
        excludes_file(&String::from_utf8_lossy(&text), home.as_deref())
    };
    let system =
        set("GIT_CONFIG_SYSTEM").map_or_else(|| PathBuf::from("/etc/gitconfig"), PathBuf::from);
    excludes(set("GIT_CONFIG_GLOBAL").map(PathBuf::from))
        .or_else(|| excludes(home.as_ref().map(|home| home.join(".gitconfig"))))
        .or_else(|| excludes(config_home.as_ref().map(|dir| dir.join("git/config"))))
        .or_else(|| excludes(Some(system)))
        .or_else(|| config_home.map(|dir| dir.join("git/ignore")))
}

/// `core.excludesFile` in a git config file's text, read as the `ignore` crate reads it (any
/// `excludesfile = <path>` line, quotes allowed, `~` replaced by `home`).
fn excludes_file(config: &str, home: Option<&Path>) -> Option<PathBuf> {
    static LINE: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?im)^\s*excludesfile\s*=\s*"?\s*(\S+?)\s*"?\s*$"#).ok()
    });
    let path = LINE.as_ref()?.captures(config)?.get(1)?.as_str();
    Some(PathBuf::from(match home {
        Some(home) => path.replace('~', &home.to_string_lossy()),
        None => path.to_string(),
    }))
}

/// The error of a walk stopped by its token.
fn interrupted() -> std::io::Error {
    std::io::Error::new(ErrorKind::Interrupted, "cancelled")
}

fn is_cancelled(token: Option<&WorkToken>) -> bool {
    token.is_some_and(WorkToken::is_cancelled)
}

/// `discover` with an explicit candidate-extension set (lower-case, no dot; matched case-sensitively).
/// An empty set finds nothing.
pub fn discover_with(root: &Path, extensions: &[&str]) -> std::io::Result<Vec<PathBuf>> {
    if extensions.is_empty() {
        return Ok(Vec::new());
    }
    discover_filtered(root, Some(extensions), None)
}

/// `discover`, honouring the project's ignore files the way ripgrep does: nested
/// `.gitignore` files with negations and `.git/info/exclude`, all only inside a Git work tree.
/// The built-in skips (dot entries, `IGNORED_DIRECTORY_NAMES`, generated names) apply on top.
/// Order is still by code point of the whole path. The user's global ignore file is added by
/// [`discover_for`], which is given it.
pub fn discover_respecting_ignore_files(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    walk_respecting_ignore_files(root, &IgnoreFiles::default(), None)
}

/// The walk behind [`discover_for`]. The global ignore file is the one the request names, not
/// the one the `ignore` crate would find from the process's own variables, and its patterns are
/// anchored at the root (git anchors them at the work tree's top), not at the process's cwd.
/// It keeps the global file's place in the precedence: below every project ignore file.
fn walk_respecting_ignore_files(
    root: &Path,
    ignore_files: &IgnoreFiles,
    token: Option<&WorkToken>,
) -> std::io::Result<Vec<PathBuf>> {
    use ignore::{WalkBuilder, WalkState};
    use std::sync::Mutex;

    let root = resolve_path(root);
    // An absent root or a file as root finds nothing, as in `discover`.
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let found: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let failure: Mutex<Option<std::io::Error>> = Mutex::new(None);
    let mut builder = WalkBuilder::new(&root);
    builder.current_dir(&root);
    if let Some(global) = &ignore_files.global
        && global.is_file()
        && inside_git_work_tree(&root)
    {
        // An unreadable file or a bad pattern is skipped, as ripgrep skips it.
        let _ = builder.add_ignore(global);
    }
    let walker = builder
        .standard_filters(false)
        .hidden(false)
        .parents(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(true)
        .follow_links(false)
        .threads(rayon::current_num_threads())
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            if name.starts_with('.') {
                return false;
            }
            let is_directory = entry.file_type().is_some_and(|kind| kind.is_dir());
            !(is_directory && is_ignored_directory(&name))
        })
        .build_parallel();
    walker.run(|| {
        let found = &found;
        let failure = &failure;
        let mut seen = 0usize;
        Box::new(move |entry| {
            seen += 1;
            if let Some(token) = token
                && seen.is_multiple_of(TICK_EVERY)
            {
                token.tick();
                if token.is_cancelled() {
                    return WalkState::Quit;
                }
            }
            let entry = match entry {
                Ok(entry) => entry,
                // An unreadable ignore file or a bad pattern never stops indexing.
                Err(ignore::Error::Partial(_)) => return WalkState::Continue,
                Err(error) => {
                    match error.io_error() {
                        Some(io) if is_swallowed(io) => {}
                        Some(io) => {
                            let mut slot = failure.lock().unwrap_or_else(|e| e.into_inner());
                            slot.get_or_insert_with(|| {
                                std::io::Error::new(io.kind(), io.to_string())
                            });
                            return WalkState::Quit;
                        }
                        None => {}
                    }
                    return WalkState::Continue;
                }
            };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            let is_directory = entry.file_type().is_some_and(|kind| kind.is_dir());
            if !is_directory && !is_generated_name(&entry.file_name().to_string_lossy()) {
                found
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(entry.into_path());
            }
            WalkState::Continue
        })
    });
    if let Some(error) = failure.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(error);
    }
    if is_cancelled(token) {
        return Err(interrupted());
    }
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    found.sort_by_cached_key(|path| path.to_string_lossy().into_owned());
    Ok(found)
}

/// Environment switch that turns ignore-file handling off (any value but empty, `0`, `false`).
pub const NO_GITIGNORE_ENV: &str = "ACE_NO_GITIGNORE";

/// Whether an `ACE_NO_GITIGNORE` value opts out (any value but empty, `0`, `false`).
pub fn no_gitignore_opt_out(value: Option<&str>) -> bool {
    value.is_some_and(|value| !matches!(value.trim(), "" | "0" | "false"))
}

/// Whether discovery should honour ignore files for `root`: neither `ACE_NO_GITIGNORE`
/// (`opted_out_by_env`, see [`no_gitignore_opt_out`]) nor `"respectGitignore": false` in
/// `<root>/.ace.json` opts out.
pub fn respects_ignore_files(root: &Path, opted_out_by_env: bool) -> bool {
    if opted_out_by_env {
        return false;
    }
    let config = std::fs::read(root.join(".ace.json"))
        .ok()
        .and_then(|bytes| {
            serde_json::from_str::<serde_json::Value>(&String::from_utf8_lossy(&bytes)).ok()
        });
    config
        .as_ref()
        .and_then(|value| value.get("respectGitignore"))
        .is_none_or(|value| value.as_bool() != Some(false))
}

/// Whether `root` or one of its ancestors holds a `.git` entry, i.e. whether ignore files apply.
pub fn inside_git_work_tree(root: &Path) -> bool {
    resolve_path(root)
        .ancestors()
        .any(|directory| directory.join(".git").exists())
}

fn discover_filtered(
    root: &Path,
    extensions: Option<&[&str]>,
    token: Option<&WorkToken>,
) -> std::io::Result<Vec<PathBuf>> {
    let mut pending = vec![resolve_path(root)];
    let mut found: Vec<PathBuf> = Vec::new();

    // Breadth-first: each level is listed in parallel and merged in order, then sorted at the end.
    while !pending.is_empty() {
        if is_cancelled(token) {
            return Err(interrupted());
        }
        let listings: Vec<std::io::Result<Listing>> = pending
            .par_iter()
            .map(|directory| {
                if let Some(token) = token {
                    token.tick();
                }
                list_directory(directory, extensions)
            })
            .collect();
        let mut next = Vec::new();
        for listing in listings {
            let listing = listing?;
            next.extend(listing.directories);
            found.extend(listing.files);
        }
        pending = next;
    }

    found.sort_by_cached_key(|path| path.to_string_lossy().into_owned());
    Ok(found)
}

struct Listing {
    directories: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

fn is_swallowed(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn list_directory(directory: &Path, extensions: Option<&[&str]>) -> std::io::Result<Listing> {
    let mut listing = Listing {
        directories: Vec::new(),
        files: Vec::new(),
    };
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if is_swallowed(&error) => return Ok(listing),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            // The directory vanished while it was being read.
            Err(error) if is_swallowed(&error) => return Ok(listing),
            Err(error) => return Err(error),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = directory.join(entry.file_name());
        let is_directory = match entry.file_type() {
            Ok(file_type) => file_type.is_dir(),
            // The entry vanished between listing and typing.
            Err(error) if is_swallowed(&error) => continue,
            Err(error) => return Err(error),
        };
        if is_directory {
            if is_ignored_directory(&name) {
                continue;
            }
            listing.directories.push(path.clone());
            // Without an extension filter a directory is never a candidate file.
            if extensions.is_none() {
                continue;
            }
        }
        let wanted = extensions.is_none_or(|set| has_supported_extension(&name, set));
        if wanted && !is_generated_name(&name) {
            listing.files.push(path);
        }
    }
    Ok(listing)
}

/// True for the directory names discovery never enters.
pub fn is_ignored_directory(name: &str) -> bool {
    IGNORED_DIRECTORY_NAMES.contains(&name)
}

/// The extension of `name`: text after the last `.`, empty when the only dot is the first
/// character or there is none.
fn extension_of_name(name: &str) -> &str {
    match name.rfind('.') {
        Some(0) | None => "",
        Some(index) => &name[index + 1..],
    }
}

fn has_supported_extension(name: &str, extensions: &[&str]) -> bool {
    let extension = extension_of_name(name);
    extensions.contains(&extension)
}

/// Whether `discover` would list this path, judged by its name alone: inside the root, no dot
/// segments, no ignored directory, a candidate extension, not a generated name. Whether it exists,
/// and is a file, is the caller's check.
pub fn is_discoverable_path(root: &Path, file_path: &Path, extensions: &[&str]) -> bool {
    let root = resolve_path(root);
    let file_path = resolve_path(file_path);
    let Ok(relative) = file_path.strip_prefix(&root) else {
        return false;
    };
    let names: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    could_list(&names)
        && names
            .last()
            .is_some_and(|name| has_supported_extension(name, extensions))
}

/// Whether a walk could list the path with these segments (relative to the root), judged by
/// name alone: no hidden or empty segment, no ignored directory, not a generated name.
pub fn could_list<S: AsRef<str>>(segments: &[S]) -> bool {
    let Some((name, directories)) = segments.split_last() else {
        return false;
    };
    !segments
        .iter()
        .any(|segment| segment.as_ref().is_empty() || segment.as_ref().starts_with('.'))
        && !directories
            .iter()
            .any(|segment| is_ignored_directory(segment.as_ref()))
        && !is_generated_name(name.as_ref())
}

/// Folds `.` and `..` and drops a trailing separator. Callers pass absolute paths (the
/// request's working directory joined first); the process working directory is never read,
/// since a long-lived host serves requests from many directories.
pub(crate) fn resolve_path(path: &Path) -> PathBuf {
    let absolute = path.to_path_buf();
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if resolved.parent().is_some() {
                    resolved.pop();
                }
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    if resolved.as_os_str().is_empty() {
        resolved.push("/");
    }
    resolved
}

/// Parallel `stat` of every path, in order.
pub fn stat_sweep(paths: &[PathBuf]) -> Vec<FileStat> {
    paths.par_iter().map(|path| stat_one(path)).collect()
}

/// [`stat_sweep`] that ticks `token` per 1,000 paths and, once it is cancelled, stats nothing
/// more: the rest read as [`FileStat::Absent`], so the caller must check the token after it.
pub fn stat_sweep_for(paths: &[PathBuf], token: Option<&WorkToken>) -> Vec<FileStat> {
    let Some(token) = token else {
        return stat_sweep(paths);
    };
    paths
        .par_iter()
        .enumerate()
        .map(|(index, path)| {
            if index.is_multiple_of(TICK_EVERY) {
                token.tick();
            }
            if token.is_cancelled() {
                FileStat::Absent
            } else {
                stat_one(path)
            }
        })
        .collect()
}

fn stat_one(path: &Path) -> FileStat {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => FileStat::File {
            // `sec * 1000 + nsec / 1e6`, in doubles.
            mtime_ms: crate::platform::mtime_ms(&metadata),
            size: metadata.len(),
        },
        Ok(_) => FileStat::NotFile,
        Err(error) if is_swallowed(&error) => FileStat::Absent,
        Err(error) => FileStat::Failed(node_style_message(&error, "stat", path)),
    }
}

/// An error text in the shape `EACCES: permission denied, stat '/path'`.
fn node_style_message(error: &std::io::Error, syscall: &str, path: &Path) -> String {
    let described = crate::platform::os_error_code(error);
    match described {
        Some((code, text)) => format!("{code}: {text}, {syscall} '{}'", path.display()),
        None => format!("{error}, {syscall} '{}'", path.display()),
    }
}

/// A NUL byte in the first 8000 bytes.
pub fn looks_binary_bytes(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(BINARY_SAMPLE)].contains(&0)
}

/// A NUL in the first 8000 UTF-16 characters of decoded text (the `inspect` path).
pub fn looks_binary_text(text: &str) -> bool {
    let mut units = 0usize;
    for character in text.chars() {
        if units >= BINARY_SAMPLE {
            return false;
        }
        if character == '\0' {
            return true;
        }
        units += character.len_utf16();
    }
    false
}

/// Minified-file heuristic for `js mjs cjs css` (extension lower-cased here).
pub fn looks_minified(extension: &str, text: &str) -> bool {
    if !MINIFIED_CHECK_EXTENSIONS.contains(&js_lower(extension).as_str()) {
        return false;
    }
    looks_minified_text(text)
}

/// True for names matching `\.(?:min|bundle)\.[^.]+$` (case-insensitive).
pub fn is_generated_name(file_name: &str) -> bool {
    let Some(last) = file_name.rfind('.') else {
        return false;
    };
    if last + 1 >= file_name.len() {
        return false;
    }
    let head = &file_name[..last];
    let Some(previous) = head.rfind('.') else {
        return false;
    };
    let segment = &head[previous + 1..];
    segment.eq_ignore_ascii_case("min") || segment.eq_ignore_ascii_case("bundle")
}

/// Orders two paths by code point (re-exported helper for callers that merge sorted lists).
pub fn compare_paths(a: &Path, b: &Path) -> std::cmp::Ordering {
    compare_code_points(&a.to_string_lossy(), &b.to_string_lossy())
}
