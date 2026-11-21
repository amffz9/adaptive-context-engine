//! The per-root writer lock: an exclusive advisory lock (`flock`) on `<index file>-lock`.
//!
//! A separate file is used because SQLite's own POSIX locks on the index file would be released
//! if this process opened and closed another descriptor on it.
//!
//! A busy lock is waited for in short steps: each step asks the caller whether to stop, and the
//! caller is told at once and then every [`REPORT_EVERY`] how long it has waited and, when the
//! holder said so, who holds it. The holder writes its pid and command into `<index file>-holder`
//! (Windows refuses to read a locked file, so not into the lock file) and empties it on release;
//! a holder from a build that predates this writes nothing.

use crate::{StoreError, StoreResult};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Time between two attempts while the lock is busy.
pub const STEP: Duration = Duration::from_millis(25);
/// Time between two wait reports after the first.
pub const REPORT_EVERY: Duration = Duration::from_secs(5);

/// The process holding the writer lock, as it described itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    /// The holder's command (`ace reindex`), when it named one.
    pub command: Option<String>,
}

/// One report of a wait for the writer lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockWaitReport {
    /// `None` when the holder wrote nothing (a build that predates holder files) or the file
    /// could not be read.
    pub holder: Option<Holder>,
    /// Zero for the first report.
    pub waited: Duration,
}

/// What a wait for the writer lock tells its caller and asks of it.
pub trait LockWait {
    /// At once when the lock is busy, then every [`REPORT_EVERY`] while the wait lasts.
    fn report(&mut self, report: &LockWaitReport);
    /// At every step of the wait: `true` stops it with [`StoreError::Cancelled`].
    fn cancelled(&mut self) -> bool {
        false
    }
}

/// A closure is a wait that only listens to reports and is never cancelled.
impl<F: FnMut(&LockWaitReport)> LockWait for F {
    fn report(&mut self, report: &LockWaitReport) {
        self(report);
    }
}

/// The lock file beside an index file: `ace.db` gives `ace.db-lock`.
pub(crate) fn lock_path(index_path: &Path) -> PathBuf {
    sibling(index_path, "-lock")
}

/// The holder file beside an index file: `ace.db` gives `ace.db-holder`.
pub(crate) fn holder_path(index_path: &Path) -> PathBuf {
    sibling(index_path, "-holder")
}

pub(crate) fn sibling(index_path: &Path, suffix: &str) -> PathBuf {
    let mut name = index_path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// The held lock and the holder file this process wrote.
#[derive(Debug)]
pub(crate) struct Held {
    /// Dropped last: the holder file is emptied while the lock is still held.
    _lock: File,
    holder: Option<File>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(holder) = &self.holder {
            let _ = holder.set_len(0);
        }
    }
}

/// Takes the lock, waiting in steps of [`STEP`] while it is busy (see [`LockWait`]). `command`
/// is written into the holder file with this process's pid.
pub(crate) fn acquire(
    index_path: &Path,
    command: &str,
    wait: &mut dyn LockWait,
) -> StoreResult<Held> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(index_path))?;
    let mut started: Option<Instant> = None;
    let mut next_report = Duration::ZERO;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let waited = started.get_or_insert_with(Instant::now).elapsed();
        if waited >= next_report {
            wait.report(&LockWaitReport {
                holder: read_holder(index_path),
                waited: next_report,
            });
            next_report += REPORT_EVERY;
        }
        if wait.cancelled() {
            return Err(StoreError::Cancelled);
        }
        std::thread::sleep(STEP);
    }
    Ok(Held {
        _lock: file,
        holder: write_holder(index_path, command),
    })
}

/// Writes `<pid>\n<command>\n` into the holder file; one that cannot be written is not an error.
fn write_holder(index_path: &Path, command: &str) -> Option<File> {
    write_identity(&holder_path(index_path), command)
}

/// Writes this process's `<pid>\n<command>\n` into `path` and keeps it open; a file that cannot
/// be written is not an error (`None`).
pub(crate) fn write_identity(path: &Path, command: &str) -> Option<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()?;
    let text = format!("{}\n{command}\n", std::process::id());
    file.set_len(0).ok()?;
    file.rewind().ok()?;
    file.write_all(text.as_bytes()).ok()?;
    Some(file)
}

/// The holder's pid and command, when the holder file holds them.
pub(crate) fn read_holder(index_path: &Path) -> Option<Holder> {
    read_identity(&holder_path(index_path))
}

/// The pid and command written into `path` by [`write_identity`], when complete.
pub(crate) fn read_identity(path: &Path) -> Option<Holder> {
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    parse_holder(&text)
}

fn parse_holder(text: &str) -> Option<Holder> {
    // A file being rewritten may be cut short: both lines must end.
    let mut lines = text.split_terminator('\n');
    let pid = lines.next()?.trim().parse::<u32>().ok()?;
    if !text.ends_with('\n') || text.matches('\n').count() < 2 {
        return None;
    }
    let command = lines
        .next()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(str::to_string);
    Some(Holder { pid, command })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holder_text_parses_only_when_complete() {
        assert_eq!(
            parse_holder("42\nace reindex\n"),
            Some(Holder {
                pid: 42,
                command: Some("ace reindex".into())
            })
        );
        assert_eq!(
            parse_holder("42\n\n"),
            Some(Holder {
                pid: 42,
                command: None
            })
        );
        assert_eq!(parse_holder(""), None);
        assert_eq!(parse_holder("42\n"), None);
        assert_eq!(parse_holder("42\nace re"), None);
        assert_eq!(parse_holder("x\nace\n"), None);
    }
}
