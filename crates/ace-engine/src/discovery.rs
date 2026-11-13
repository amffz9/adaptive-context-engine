//! File discovery and change detection. Packet P5.
//! Contract: `plans/rust-port/contracts/discovery-location.md`.
//! Oracle: `src/file-discovery.ts` and the stat sweep in `src/index-store.ts` (`indexProject`).

use ace_core::text::{compare_code_points, js_lower};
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
const MINIFIED_CHECK_EXTENSIONS: [&str; 4] = ["js", "mjs", "cjs", "css"];
const MINIFIED_SAMPLE_CHARS: usize = 64 * 1024;
const MINIFIED_LONG_LINE_CHARS: usize = 2000;
const MINIFIED_AVERAGE_LINE_CHARS: f64 = 500.0;

/// Every file under `root` that is not hidden, generated or inside an ignored directory, sorted by
/// code point of the whole path. Unsupported types are candidates too: they are indexed for their
/// token count only (oracle commit `ebfa18c`, `discoverSourceFiles(root, null)`).
pub fn discover(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    discover_filtered(root, None)
}

/// `discover` with an explicit candidate-extension set (lower-case, no dot; matched case-sensitively).
/// An empty set finds nothing.
pub fn discover_with(root: &Path, extensions: &[&str]) -> std::io::Result<Vec<PathBuf>> {
    if extensions.is_empty() {
        return Ok(Vec::new());
    }
    discover_filtered(root, Some(extensions))
}

/// `discover`, honouring the project's ignore files the way ripgrep does (deviation `G1`): nested
/// `.gitignore` files with negations, `.git/info/exclude` and the user's global ignore file
/// (`core.excludesFile`, else `$XDG_CONFIG_HOME/git/ignore`), all only inside a Git work tree.
/// The built-in skips (dot entries, `IGNORED_DIRECTORY_NAMES`, generated names) apply on top.
/// Order is still by code point of the whole path.
pub fn discover_respecting_ignore_files(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    use ignore::{WalkBuilder, WalkState};
    use std::sync::Mutex;

    let root = resolve_path(root);
    // An absent root or a file as root finds nothing, as in `discover`.
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let found: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let failure: Mutex<Option<std::io::Error>> = Mutex::new(None);
    let walker = WalkBuilder::new(&root)
        .standard_filters(false)
        .hidden(false)
        .parents(true)
        .git_ignore(true)
        .git_global(true)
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
        Box::new(move |entry| {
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
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    found.sort_by_cached_key(|path| path.to_string_lossy().into_owned());
    Ok(found)
}

/// Environment switch that turns ignore-file handling off (any value but empty, `0`, `false`).
pub const NO_GITIGNORE_ENV: &str = "ACE_NO_GITIGNORE";

/// Whether discovery should honour ignore files for `root`: deviation `G1` is active, and neither
/// `ACE_NO_GITIGNORE` nor `"respectGitignore": false` in `<root>/.ace.json` opts out. Call on the
/// command's thread (the deviation mask is thread-local).
pub fn respects_ignore_files(root: &Path) -> bool {
    if !ace_core::deviation::active(ace_core::deviation::Deviation::G1) {
        return false;
    }
    let opted_out_by_env = std::env::var(NO_GITIGNORE_ENV)
        .is_ok_and(|value| !matches!(value.trim(), "" | "0" | "false"));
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

fn discover_filtered(root: &Path, extensions: Option<&[&str]>) -> std::io::Result<Vec<PathBuf>> {
    let mut pending = vec![resolve_path(root)];
    let mut found: Vec<PathBuf> = Vec::new();

    // Breadth-first: each level is listed in parallel and merged in order, then sorted at the end.
    while !pending.is_empty() {
        let listings: Vec<std::io::Result<Listing>> = pending
            .par_iter()
            .map(|directory| list_directory(directory, extensions))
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

/// Node `extname(name).slice(1)`: text after the last `.`, empty when the only dot is the first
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
    let Some((name, directories)) = names.split_last() else {
        return false;
    };
    if names.iter().any(|segment| segment.starts_with('.')) {
        return false;
    }
    if directories
        .iter()
        .any(|segment| is_ignored_directory(segment))
    {
        return false;
    }
    has_supported_extension(name, extensions) && !is_generated_name(name)
}

/// Node `path.resolve` for one path: absolute, `.` and `..` folded, no trailing separator. A
/// relative path is taken against the process working directory.
pub(crate) fn resolve_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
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

fn stat_one(path: &Path) -> FileStat {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => FileStat::File {
            // Node: `sec * 1000 + nsec / 1e6`, in doubles.
            mtime_ms: crate::platform::mtime_ms(&metadata),
            size: metadata.len(),
        },
        Ok(_) => FileStat::NotFile,
        Err(error) if is_swallowed(&error) => FileStat::Absent,
        Err(error) => FileStat::Failed(node_style_message(&error, "stat", path)),
    }
}

/// An error text in the shape of Node's: `EACCES: permission denied, stat '/path'`.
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
    // Sample the first 65,536 UTF-16 units, as JavaScript's `slice`: an astral character that
    // straddles the limit contributes its first unit only.
    let mut sample_len = 0usize;
    let mut lines = 1usize;
    let mut line_len = 0usize;
    let mut long_line = false;
    'chars: for character in text.chars() {
        let width = character.len_utf16();
        let mut take = width;
        if sample_len + width > MINIFIED_SAMPLE_CHARS {
            take = MINIFIED_SAMPLE_CHARS - sample_len;
            if take == 0 {
                break 'chars;
            }
        }
        if character == '\n' {
            long_line |= line_len > MINIFIED_LONG_LINE_CHARS;
            lines += 1;
            line_len = 0;
        } else {
            line_len += take;
        }
        sample_len += take;
        if take < width {
            break 'chars;
        }
    }
    long_line |= line_len > MINIFIED_LONG_LINE_CHARS;
    if !long_line {
        return false;
    }
    sample_len as f64 / lines as f64 > MINIFIED_AVERAGE_LINE_CHARS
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
