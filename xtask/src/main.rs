//! `cargo xtask <task>`: repository tasks that are not part of the build.

use std::path::{Path, PathBuf};

const TASKS: &str = "tasks:\n  sync-skills   copy skills/ace-code-navigation to ~/.claude/skills and ~/.codex/skills";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("sync-skills") => sync_skills(),
        Some(other) => {
            eprintln!("unknown task: {other}\n\n{TASKS}");
            2
        }
        None => {
            println!("{TASKS}");
            0
        }
    };
    std::process::exit(code);
}

/// Copies the skill in this repository over the installed copies, so `SKILL.md`, `references/`
/// and `agents/` stay in step. A target that is a symlink (usually back to this repository) is
/// left alone: copying through it would overwrite the source with itself.
fn sync_skills() -> i32 {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let source = repo.join("skills").join("ace-code-navigation");
    if !source.is_dir() {
        eprintln!("[sync-skills] source not found: {}", source.display());
        return 1;
    }
    let Some(home) = std::env::home_dir() else {
        eprintln!("[sync-skills] no home directory");
        return 1;
    };
    let mut code = 0;
    for tool in [".claude", ".codex"] {
        let target = home.join(tool).join("skills").join("ace-code-navigation");
        if target.is_symlink() {
            println!("[sync-skills] skipped {} (symlink)", target.display());
            continue;
        }
        match copy_dir(&source, &target) {
            Ok(()) => println!("[sync-skills] updated {}", target.display()),
            Err(error) => {
                eprintln!("[sync-skills] {}: {error}", target.display());
                code = 1;
            }
        }
    }
    code
}

fn copy_dir(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let to: PathBuf = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}
