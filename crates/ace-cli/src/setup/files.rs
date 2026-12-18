//! A private, single-generation journal per agent. Only touch known setup targets.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Serialize, Deserialize)]
pub(super) struct Change {
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: String,
}

pub(super) fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => fs::read_to_string(path).map(Some),
        Ok(_) => Err(io::Error::other(format!(
            "Expected a regular file at {}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn replace(path: &Path, expected: Option<&str>, content: Option<&str>) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing parent"))?;
    fs::create_dir_all(parent)?;
    if read(path)?.as_deref() != expected {
        return Err(io::Error::other(format!(
            "File changed during setup: {}",
            path.display()
        )));
    }
    let Some(text) = content else {
        return fs::remove_file(path);
    };
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    if expected.is_some() {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
}

pub(super) fn apply(journal: &Path, changes: &[Change]) -> io::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let previous = read(journal)?;
    if let Some(text) = &previous {
        // Never silently overwrite an unrelated file at the backup location.
        serde_json::from_str::<Vec<Change>>(text)?;
    }
    let data = serde_json::to_string(changes)?;
    replace(journal, previous.as_deref(), Some(&data))?;
    for (i, change) in changes.iter().enumerate() {
        if let Err(e) = replace(&change.path, change.before.as_deref(), Some(&change.after)) {
            for done in changes[..i].iter().rev() {
                restore(done)?;
            }
            replace(journal, Some(&data), previous.as_deref())?;
            return Err(e);
        }
    }
    Ok(())
}

fn restore(change: &Change) -> io::Result<()> {
    replace(&change.path, Some(&change.after), change.before.as_deref())
}

pub(super) fn rollback(journal: &Path, targets: &[PathBuf]) -> io::Result<()> {
    let data = read(journal)?.ok_or_else(|| io::Error::other("No ACE setup backup found"))?;
    let changes: Vec<Change> = serde_json::from_str(&data)?;
    let mut pending = Vec::new();
    for change in &changes {
        if !targets.contains(&change.path) {
            return Err(io::Error::other(
                "Backup targets differ. Use the original agent, directory and --project setting.",
            ));
        }
        let now = read(&change.path)?;
        if now == change.before {
            continue;
        }
        if now.as_ref() != Some(&change.after) {
            return Err(io::Error::other(format!(
                "Edited since setup, keeping backup: {}",
                change.path.display()
            )));
        }
        pending.push(change);
    }
    for change in pending.into_iter().rev() {
        restore(change)?;
        println!("Restored {}", change.path.display());
    }
    replace(journal, Some(&data), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_apply_restores_prior_changes_and_previous_journal() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join("backup");
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::write(&journal, "[]").unwrap();
        fs::write(&first, "original").unwrap();
        fs::write(&second, "concurrent edit").unwrap();
        let changes = [first.clone(), second.clone()].map(|path| Change {
            path,
            before: Some("original".into()),
            after: "updated".into(),
        });
        assert!(apply(&journal, &changes).is_err());
        assert_eq!(fs::read_to_string(first).unwrap(), "original");
        assert_eq!(fs::read_to_string(second).unwrap(), "concurrent edit");
        assert_eq!(fs::read_to_string(journal).unwrap(), "[]");
    }
}
