//! Operations the environment refused (a sandbox, permissions), reported loudly: an agent that
//! meets a silent failure falls back to other tools without telling anyone.
//!
//! Each one prints `[ace] blocked: <operation> <path> (<OS error>). <what ace did>. <what to do>.`
//! on stderr on every run (`--quiet` does not silence it) and, in repo-local mode, is appended to
//! `<root>/.ace/daemon/blocked`, which keeps the last [`KEPT`] entries.

use crate::indexer::IndexHooks;
use crate::location;
use ace_embed::resolve::Blocked;
use std::path::Path;

/// Entries kept in the `blocked` file.
pub const KEPT: usize = 20;
/// The file, under the daemon directory.
pub const FILE_NAME: &str = "blocked";

/// The stderr line for one refused operation.
pub fn line(blocked: &Blocked, did: &str, todo: &str) -> String {
    format!(
        "[ace] blocked: {} {} ({}). {did}. {todo}.",
        blocked.operation,
        blocked.path.display(),
        blocked.error
    )
}

/// Prints the line through `hooks` and records it under `root` in repo-local mode. A record that
/// cannot be written is said on stderr too.
pub fn report(
    hooks: &mut dyn IndexHooks,
    root: &Path,
    repo_local: bool,
    blocked: &Blocked,
    did: &str,
    todo: &str,
) {
    let text = line(blocked, did, todo);
    hooks.blocked(&text);
    if !repo_local {
        return;
    }
    let directory = root.join(location::REPO_LOCAL_DIR_NAME).join("daemon");
    if let Err(error) = record(&directory, &text) {
        hooks.blocked(&format!(
            "[ace] blocked: writing {} ({error}). The entry above was not recorded. ace needs to write under {}.",
            directory.join(FILE_NAME).display(),
            root.join(location::REPO_LOCAL_DIR_NAME).display()
        ));
    }
}

/// Appends `text` with a timestamp, keeping the last [`KEPT`] lines.
pub fn record(directory: &Path, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    let path = directory.join(FILE_NAME);
    let previous = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<&str> = previous.lines().collect();
    let entry = format!("{} {text}", location::now_ms());
    lines.push(&entry);
    let start = lines.len().saturating_sub(KEPT);
    let mut out = lines[start..].join("\n");
    out.push('\n');
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_line_names_operation_path_error_and_advice() {
        let blocked = Blocked {
            operation: "reading the model cache",
            path: PathBuf::from("/home/u/.cache/ace/models/x/config.json"),
            error: "Permission denied (os error 13)".into(),
        };
        assert_eq!(
            line(&blocked, "Using lexical search", "Run `ace embed` once"),
            "[ace] blocked: reading the model cache /home/u/.cache/ace/models/x/config.json \
             (Permission denied (os error 13)). Using lexical search. Run `ace embed` once."
        );
    }

    #[test]
    fn the_record_keeps_the_last_entries() {
        let dir = std::env::temp_dir().join(format!("ace-blocked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for index in 0..(KEPT + 5) {
            record(&dir, &format!("entry {index}")).expect("record");
        }
        let text = std::fs::read_to_string(dir.join(FILE_NAME)).expect("read");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), KEPT);
        assert!(lines[0].ends_with("entry 5"));
        assert!(lines[KEPT - 1].ends_with(&format!("entry {}", KEPT + 4)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
