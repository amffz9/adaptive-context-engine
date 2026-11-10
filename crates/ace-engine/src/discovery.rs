//! File discovery and change detection. Packet P5.
//! Contract: `plans/rust-port/contracts/discovery-location.md`.
//! Oracle: `src/file-discovery.ts` and the stat sweep in `src/index-store.ts` (`indexProject`).

use ace_core::extensions::{RAW_TEXT_EXTENSIONS, SUPPORTED_EXTENSIONS};
use ace_core::text::{compare_code_points, js_lower};
use rayon::prelude::*;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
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

/// The extensions `discover` accepts in this build: those with a language, plus raw text.
pub fn candidate_extensions() -> Vec<&'static str> {
    SUPPORTED_EXTENSIONS
        .iter()
        .chain(RAW_TEXT_EXTENSIONS.iter())
        .copied()
        .filter(|extension| {
            RAW_TEXT_EXTENSIONS.contains(extension) || ace_lang::has_language(extension)
        })
        .collect()
}

/// Every candidate file under `root`, sorted by code point of the whole path.
pub fn discover(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    discover_with(root, &candidate_extensions())
}

/// `discover` with an explicit candidate-extension set (lower-case, no dot; matched case-sensitively).
/// An empty set finds nothing.
pub fn discover_with(root: &Path, extensions: &[&str]) -> std::io::Result<Vec<PathBuf>> {
    if extensions.is_empty() {
        return Ok(Vec::new());
    }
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

fn list_directory(directory: &Path, extensions: &[&str]) -> std::io::Result<Listing> {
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
        }
        if has_supported_extension(&name, extensions) && !is_generated_name(&name) {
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
            mtime_ms: metadata.mtime() as f64 * 1000.0 + metadata.mtime_nsec() as f64 / 1e6,
            size: metadata.len(),
        },
        Ok(_) => FileStat::NotFile,
        Err(error) if is_swallowed(&error) => FileStat::Absent,
        Err(error) => FileStat::Failed(node_style_message(&error, "stat", path)),
    }
}

/// An error text in the shape of Node's: `EACCES: permission denied, stat '/path'`.
fn node_style_message(error: &std::io::Error, syscall: &str, path: &Path) -> String {
    use rustix::io::Errno;
    let described = error.raw_os_error().and_then(|raw| {
        let errno = Errno::from_raw_os_error(raw);
        let known = [
            (Errno::PERM, "EPERM", "operation not permitted"),
            (Errno::IO, "EIO", "i/o error"),
            (Errno::NOMEM, "ENOMEM", "not enough memory"),
            (Errno::ACCESS, "EACCES", "permission denied"),
            (Errno::MFILE, "EMFILE", "too many open files"),
            (Errno::NAMETOOLONG, "ENAMETOOLONG", "name too long"),
            (Errno::LOOP, "ELOOP", "too many symbolic links encountered"),
            (
                Errno::OVERFLOW,
                "EOVERFLOW",
                "value too large for defined data type",
            ),
        ];
        known
            .iter()
            .find(|(candidate, _, _)| *candidate == errno)
            .map(|(_, code, text)| (*code, *text))
    });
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
