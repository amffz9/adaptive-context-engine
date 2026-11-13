//! `cargo xtask slice <corpus> --ext a,b,c --out <dir>`: a copy of a corpus holding only the files
//! one build can index.
//!
//! Milestone 1's Rust build supports a subset of languages. Running both builds on a slice copy
//! means they index exactly the same files, so `stats`, `ls` and `locate` compare in full without
//! any filtering in the comparison itself. The copy follows the oracle's discovery rules: dot
//! entries and the fixed ignored directories are skipped, extensions match case-sensitively, and
//! only regular files are copied (symlinks are skipped).

use std::fs;
use std::path::Path;

/// Directory names the oracle never descends into (`file-discovery.ts`).
const IGNORED_DIRECTORIES: [&str; 9] = [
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

/// Copies every file under `corpus` whose extension is in `extensions` into `out`, keeping relative
/// paths. Returns the number of files copied.
pub fn build(corpus: &Path, extensions: &[String], out: &Path) -> std::io::Result<usize> {
    if out.exists() {
        fs::remove_dir_all(out)?;
    }
    fs::create_dir_all(out)?;
    copy(corpus, corpus, extensions, out)
}

fn copy(base: &Path, dir: &Path, extensions: &[String], out: &Path) -> std::io::Result<usize> {
    let mut copied = 0;
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            if IGNORED_DIRECTORIES.contains(&name_str) {
                continue;
            }
            copied += copy(base, &path, extensions, out)?;
        } else if kind.is_file() {
            let wanted = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| extensions.iter().any(|x| x == e));
            if !wanted {
                continue;
            }
            let relative = path.strip_prefix(base).unwrap_or(&path);
            let target = out.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&path, &target)?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// `cargo xtask slice ...`
pub fn run(args: &[String]) -> i32 {
    let usage = "usage: cargo xtask slice <corpus-dir> --ext a,b,c --out <dir>";
    let mut corpus = None;
    let mut extensions = None;
    let mut out = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ext" if i + 1 < args.len() => {
                extensions = Some(
                    args[i + 1]
                        .split(',')
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                );
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out = Some(args[i + 1].clone());
                i += 2;
            }
            other if !other.starts_with("--") && corpus.is_none() => {
                corpus = Some(other.to_owned());
                i += 1;
            }
            _ => {
                eprintln!("{usage}");
                return 2;
            }
        }
    }
    let (Some(corpus), Some(extensions), Some(out)) = (corpus, extensions, out) else {
        eprintln!("{usage}");
        return 2;
    };
    match build(Path::new(&corpus), &extensions, Path::new(&out)) {
        Ok(count) => {
            println!("slice: {count} files copied to {out}");
            0
        }
        Err(error) => {
            eprintln!("slice: {error}");
            2
        }
    }
}
