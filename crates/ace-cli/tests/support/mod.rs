//! Shared scaffolding for the `*_blackbox.rs` tests: a scratch project with its own index
//! directory, a runner for the `ace` binary, and the few text matchers the tests need in place of
//! regular expressions.

#![allow(
    dead_code,
    reason = "each test crate uses a different subset of this module"
)]

pub mod parity;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

/// The fixture projects, `tests/fixtures` at the repository root.
pub fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

/// What one run of `ace` produced.
#[derive(Debug)]
pub struct Out {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    /// Stdout parsed as JSON.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {}", self.stdout))
    }

    /// Stdout followed by stderr.
    pub fn both(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }

    /// Stdout split into lines.
    pub fn lines(&self) -> Vec<&str> {
        self.stdout.lines().collect()
    }
}

/// A project root and an index directory, both inside one fresh scratch directory that is removed
/// when the value is dropped.
#[derive(Debug)]
pub struct Scratch {
    pub base: PathBuf,
    pub root: PathBuf,
    pub index: PathBuf,
}

impl Scratch {
    /// An empty project root.
    pub fn new(name: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "ace-bb-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir base");
        let base = ace_engine::platform::canonicalize(&base).expect("canonical base");
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("mkdir root");
        Scratch {
            index: base.join("index"),
            base,
            root,
        }
    }

    /// A project root holding `files` (relative path, text).
    pub fn with_files(name: &str, files: &[(&str, &str)]) -> Scratch {
        let scratch = Scratch::new(name);
        for (relative, text) in files {
            scratch.write(relative, text);
        }
        scratch
    }

    /// A project root holding a copy of the fixture directory `tests/fixtures/<fixture>`.
    pub fn with_fixture(name: &str, fixture: &str) -> Scratch {
        let scratch = Scratch::new(name);
        copy_dir(&fixtures_root().join(fixture), &scratch.root);
        scratch
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    /// Writes `text` to `relative` under the root, creating directories.
    pub fn write(&self, relative: &str, text: &str) {
        self.write_bytes(relative, text.as_bytes());
    }

    pub fn write_bytes(&self, relative: &str, bytes: &[u8]) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
    }

    /// The modification time of `relative`.
    pub fn mtime(&self, relative: &str) -> SystemTime {
        std::fs::metadata(self.path(relative))
            .and_then(|meta| meta.modified())
            .expect("mtime")
    }

    /// Sets the modification time of `relative`.
    pub fn set_mtime(&self, relative: &str, time: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(self.path(relative))
            .and_then(|file| file.set_modified(time))
            .expect("set mtime");
    }

    /// Runs `ace <args>` from the root.
    pub fn ace(&self, args: &[&str]) -> Out {
        self.ace_in(&self.root, args, &[])
    }

    /// Runs `ace <args>` from `cwd` with extra environment variables.
    pub fn ace_in(&self, cwd: &Path, args: &[&str], vars: &[(&str, &Path)]) -> Out {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .args(args)
            .current_dir(cwd)
            .env("ACE_INDEX_DIR", &self.index)
            .env("ACE_NO_DAEMON", "1")
            .env_remove("ACE_ROOT")
            .env_remove("ACE_PROGRESS_INTERVAL_MS")
            .env_remove("ACE_TRACE_STAGES");
        for (key, value) in vars {
            command.env(key, value);
        }
        let output = parity::run(&mut command);
        Out {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// `in 12ms` becomes `in <t>ms`.
pub fn mask_ms(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(" in ") {
        out.push_str(&rest[..at + 4]);
        rest = &rest[at + 4..];
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 && rest[digits..].starts_with("ms") {
            out.push_str("<t>");
            rest = &rest[digits..];
        }
    }
    out.push_str(rest);
    out
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read fixture dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

/// `line` without a leading `L<digits> ` line-number prefix (the `^(L\d+ )?` of the old patterns).
pub fn without_line_prefix(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix('L') {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits > 0
            && let Some(after) = rest[digits..].strip_prefix(' ')
        {
            return after;
        }
    }
    line
}

/// True when some line of `text`, ignoring an `L<digits> ` prefix, equals `wanted`.
pub fn has_line(text: &str, wanted: &str) -> bool {
    text.lines().any(|line| without_line_prefix(line) == wanted)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// True when `needle` occurs in `text` at word boundaries (`\b` at each end that is a word
/// character).
pub fn has_word(text: &str, needle: &str) -> bool {
    let first = needle.chars().next().is_some_and(is_word);
    let last = needle.chars().next_back().is_some_and(is_word);
    text.match_indices(needle).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + needle.len()..].chars().next();
        !(first && before.is_some_and(is_word)) && !(last && after.is_some_and(is_word))
    })
}

/// True when a line of `text` has `file:<digits>` followed by whitespace and a remainder for which
/// `rest` holds: the `file:\d+\s+...` shape of a result line.
pub fn has_located(text: &str, file: &str, rest: impl Fn(&str) -> bool) -> bool {
    let needle = format!("{file}:");
    text.lines().any(|line| {
        line.match_indices(&needle).any(|(at, _)| {
            let after = &line[at + needle.len()..];
            let digits = after.chars().take_while(char::is_ascii_digit).count();
            let tail = &after[digits..];
            let trimmed = tail.trim_start();
            digits > 0 && trimmed.len() < tail.len() && rest(trimmed)
        })
    })
}

/// True when a line of `text` has `file:<digits>` and then `needle` (after whitespace).
pub fn has_located_with(text: &str, file: &str, needle: &str) -> bool {
    has_located(text, file, |rest| rest.starts_with(needle))
}

/// True when a line of `text` has `file:<digits>` and then whitespace and `needle` somewhere later
/// on the line.
pub fn has_located_containing(text: &str, file: &str, needle: &str) -> bool {
    has_located(text, file, |rest| rest.contains(needle))
}

/// True for an indented result line that starts `<path>:<digits><whitespace>` (the
/// `^\s+\S+:\d+\s` of the old patterns).
pub fn is_indented_location_line(line: &str) -> bool {
    let body = line.trim_start();
    if body.len() == line.len() {
        return false;
    }
    let Some(end) = body.find(char::is_whitespace) else {
        return false;
    };
    body[..end].rsplit_once(':').is_some_and(|(path, line_no)| {
        !path.is_empty() && !line_no.is_empty() && line_no.chars().all(|c| c.is_ascii_digit())
    })
}

/// The part of a `refs` listing before its first `Exports:`, `Imports:`, `Usages:` or
/// `Member references:` section.
pub fn refs_definitions(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.lines() {
        if ["Exports:", "Imports:", "Usages:", "Member references:"]
            .iter()
            .any(|section| line.starts_with(section))
        {
            break;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// For an unindented result line `<path>:<digits><whitespace><rest>`, the `rest` (the
/// `^\S+:\d+\s+` of the old patterns).
pub fn location_rest(line: &str) -> Option<&str> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let end = line.find(char::is_whitespace)?;
    let (path, line_no) = line[..end].rsplit_once(':')?;
    let numbered =
        !path.is_empty() && !line_no.is_empty() && line_no.chars().all(|c| c.is_ascii_digit());
    numbered.then(|| line[end..].trim_start())
}

/// True when `text` has `prefix` followed by `<digits>-<digits>` (a line range such as `L15-18`).
pub fn has_prefixed_range(text: &str, prefix: &str) -> bool {
    text.match_indices(prefix).any(|(at, _)| {
        let after = &text[at + prefix.len()..];
        let first = after.chars().take_while(char::is_ascii_digit).count();
        after[first..]
            .strip_prefix('-')
            .is_some_and(|rest| first > 0 && rest.starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// True when `text` starts with `before`, then at least one digit, then `after` (the
/// `before\d+after` of the old patterns).
fn digits_between_at(text: &str, before: &str, after: &str) -> bool {
    let Some(rest) = text.strip_prefix(before) else {
        return false;
    };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && rest[digits..].starts_with(after)
}

/// True when `before<digits>after` occurs anywhere in `text`.
pub fn has_digits_between(text: &str, before: &str, after: &str) -> bool {
    text.match_indices(before)
        .any(|(at, _)| digits_between_at(&text[at..], before, after))
}

/// True when some line of `text` starts with `before<digits>after`.
pub fn has_line_digits_between(text: &str, before: &str, after: &str) -> bool {
    text.lines()
        .any(|line| digits_between_at(line, before, after))
}

/// True when a line of `text` has `location` (for example `foo.ts:1`) followed by whitespace and
/// then a remainder for which `rest` holds.
pub fn has_located_at(text: &str, location: &str, rest: impl Fn(&str) -> bool) -> bool {
    text.lines().any(|line| {
        line.match_indices(location).any(|(at, _)| {
            let tail = &line[at + location.len()..];
            let trimmed = tail.trim_start();
            trimmed.len() < tail.len() && rest(trimmed)
        })
    })
}

/// The endpoint the binary's clients use in the daemon directory `dir` (not repo-local): what a
/// test needs to hold its lock, play a daemon there, or read its misses.
#[expect(
    clippy::disallowed_methods,
    reason = "the test names the machine the way the client does, from its environment"
)]
pub fn daemon_location(dir: &Path) -> ace_daemon::endpoint::Location {
    use ace_daemon::endpoint::{self, DaemonDirectory};
    let build = endpoint::build_id(Path::new(env!("CARGO_BIN_EXE_ace"))).expect("build id");
    let mut vars = ace_engine::commands::EnvVars::new();
    if let Ok(computer) = std::env::var("COMPUTERNAME") {
        vars.insert("COMPUTERNAME".to_string(), computer);
    }
    let directory = DaemonDirectory {
        dir: dir.to_path_buf(),
        repo_local: false,
    };
    endpoint::locate(&directory, &endpoint::host_name(&vars), &build).expect("daemon directory")
}

/// Another process holding the writer lock of `db` (pid 4242, `ace reindex`), as a rebuild
/// would.
pub struct HeldLock {
    _file: std::fs::File,
}

pub fn hold_writer_lock(db: &Path) -> HeldLock {
    let mut lock = db.as_os_str().to_os_string();
    lock.push("-lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(PathBuf::from(lock))
        .expect("lock file");
    file.lock().expect("locks");
    let mut holder = db.as_os_str().to_os_string();
    holder.push("-holder");
    std::fs::write(PathBuf::from(holder), "4242\nace reindex\n").expect("holder");
    HeldLock { _file: file }
}
