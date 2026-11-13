//! The per-root writer lock: an exclusive advisory lock (`flock`) on `<index file>-lock`.
//!
//! A separate file is used because SQLite's own POSIX locks on the index file would be released
//! if this process opened and closed another descriptor on it.

use crate::StoreResult;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

/// The lock file beside an index file: `ace.db` gives `ace.db-lock`.
pub(crate) fn lock_path(index_path: &Path) -> PathBuf {
    let mut name = index_path.as_os_str().to_os_string();
    name.push("-lock");
    PathBuf::from(name)
}

/// Takes the lock, calling `on_wait` once (and then blocking with no timeout) if it is busy.
pub(crate) fn acquire(index_path: &Path, on_wait: &mut dyn FnMut()) -> StoreResult<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(index_path))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            on_wait();
            file.lock()?;
            Ok(file)
        }
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}
