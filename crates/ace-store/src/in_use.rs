//! The in-use mark: a host that keeps an index open (`ace mcp`, later the daemon) holds a shared
//! lock on `<index file>-open` for as long as it has the index open. A command that deletes index
//! files first takes an exclusive lock on the same file; when a host holds it, nothing is deleted
//! and the command says which host has the index. This works across builds and processes, and
//! the OS drops the lock when a host dies.
//!
//! The host names itself (pid and role) in `<index file>-host`: Windows refuses writes to a file
//! under any lock, so the name cannot live in the lock file. With several hosts the name is the
//! last one to open the index.

use crate::Holder;
use crate::lock::{read_identity, sibling, write_identity};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// The lock file beside an index file: `ace.db` gives `ace.db-open`.
pub fn mark_path(index_path: &Path) -> PathBuf {
    sibling(index_path, "-open")
}

/// The file a host names itself in: `ace.db` gives `ace.db-host`.
pub fn host_path(index_path: &Path) -> PathBuf {
    sibling(index_path, "-host")
}

/// A host's mark on one index: held while the host has the index open, dropped when it closes it.
#[derive(Debug)]
pub struct InUseMark {
    _lock: File,
}

impl InUseMark {
    /// Takes the shared lock on `<index>-open` and writes `<pid>\n<role>\n` into `<index>-host`
    /// (a host file that cannot be written is not an error). `Ok(None)` while a deleting command
    /// holds the lock; an error when the lock file cannot be created or locked (a read-only
    /// directory), and the host then runs without a mark.
    ///
    /// The host file is left as it is when the mark is dropped: it is read only while the lock
    /// is held, and with several hosts it names the last one to open the index.
    pub fn try_take(index_path: &Path, role: &str) -> std::io::Result<Option<InUseMark>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(mark_path(index_path))?;
        match file.try_lock_shared() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
        drop(write_identity(&host_path(index_path), role));
        Ok(Some(InUseMark { _lock: file }))
    }
}

/// An index that a host holds open: a deleting command found its mark and deleted nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InUse {
    /// The index file.
    pub index: PathBuf,
    /// The host as it named itself, when its host file could be read.
    pub holder: Option<Holder>,
}

impl std::fmt::Display for InUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("index in use by the ace daemon")?;
        if let Some(holder) = &self.holder {
            match &holder.command {
                Some(role) => write!(f, " ({role}, pid {})", holder.pid)?,
                None => write!(f, " (pid {})", holder.pid)?,
            }
        }
        write!(
            f,
            ": {}; nothing was deleted. End that process first.",
            self.index.display()
        )
    }
}

impl std::error::Error for InUse {}

impl InUse {
    /// This refusal as an I/O error (kind `ResourceBusy`), for code that deletes through
    /// `std::io::Result`; [`InUse::from_io`] gets it back.
    pub fn into_io(self) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::ResourceBusy, self)
    }

    /// The refusal inside an error made by [`InUse::into_io`].
    pub fn from_io(error: &std::io::Error) -> Option<&InUse> {
        error.get_ref()?.downcast_ref::<InUse>()
    }
}

/// The exclusive lock a deleting command holds on `<index>-open` while it deletes. Dropping it
/// unlocks; [`DeleteLock::remove`] also removes the lock file.
#[derive(Debug)]
pub struct DeleteLock {
    lock: File,
    path: PathBuf,
}

impl DeleteLock {
    /// The lock file, which must be left in place until [`DeleteLock::remove`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Unlocks and removes the lock file (an error removing it is ignored: another process may
    /// have it open, and it holds no data).
    pub fn remove(self) {
        let DeleteLock { lock, path } = self;
        drop(lock);
        let _ = std::fs::remove_file(path);
    }
}

/// Takes the exclusive lock that deleting the index at `index_path` needs. `Err(InUse)` when a
/// host holds the index; `Ok(None)` when no lock file can be opened there (the directory is
/// missing, or not writable and holds none), so no host can hold a mark on it either.
pub fn lock_for_delete(index_path: &Path) -> Result<Option<DeleteLock>, InUse> {
    let path = mark_path(index_path);
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .or_else(|_| File::open(&path));
    let Ok(lock) = opened else {
        return Ok(None);
    };
    match lock.try_lock() {
        Ok(()) => Ok(Some(DeleteLock { lock, path })),
        Err(TryLockError::WouldBlock) => Err(InUse {
            index: index_path.to_path_buf(),
            holder: read_identity(&host_path(index_path)),
        }),
        // A file system without locks: no host can hold a mark there either.
        Err(TryLockError::Error(_)) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ace-in-use-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_held_mark_refuses_deleting_and_names_the_host() {
        let dir = scratch("held");
        let index = dir.join("ace.db");
        let mark = InUseMark::try_take(&index, "ace mcp").unwrap().unwrap();
        let refused = lock_for_delete(&index).unwrap_err();
        assert_eq!(
            refused.holder,
            Some(Holder {
                pid: std::process::id(),
                command: Some("ace mcp".into())
            })
        );
        let text = refused.to_string();
        assert!(
            text.starts_with(&format!(
                "index in use by the ace daemon (ace mcp, pid {}): ",
                std::process::id()
            )),
            "{text}"
        );
        let io = refused.clone().into_io();
        assert_eq!(InUse::from_io(&io), Some(&refused));
        // Two hosts share the mark.
        let second = InUseMark::try_take(&index, "ace mcp").unwrap().unwrap();
        drop(mark);
        assert!(lock_for_delete(&index).is_err());
        drop(second);
        // Free again: the lock can be taken, and a host cannot mark the index meanwhile.
        let lock = lock_for_delete(&index).unwrap().unwrap();
        assert!(InUseMark::try_take(&index, "ace mcp").unwrap().is_none());
        assert_eq!(lock.path(), mark_path(&index));
        lock.remove();
        assert!(!mark_path(&index).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_directory_needs_no_lock() {
        let dir = scratch("missing");
        assert!(
            lock_for_delete(&dir.join("gone").join("ace.db"))
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
