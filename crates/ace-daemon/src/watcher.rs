//! Watcher (stage 3): tells a repository's refresh which files can have changed since its index was
//! last brought up to date, so it looks only at those instead of walking the tree, or answers
//! that only a walk can tell.
//!
//! The proof that nothing was missed is a barrier. [`Watch::changed`] writes a new marker file in
//! a folder whose events reach the watcher in the same ordered queue as the repository's, and
//! waits (up to [`BARRIER_WAIT`]) for the marker's own event: every change made before the call
//! was made before the marker, so its event has arrived by then. Step 3.1 checked where that holds
//! ([`BARRIER_PLACE`]): on Linux one inotify queue carries every watch, so the marker goes in the
//! index directory; on Windows each watched directory has its own queue (a second watch delivered
//! an earlier write after the marker in 9 of 200 rounds), so the marker goes under the
//! repository's `.git`, inside the one recursive watch, in a folder VS Code's Git does not react
//! to. Elsewhere (macOS, unchecked) there is no barrier and the answer is always
//! [`Changed::Unknown`].
//!
//! [`Changed::Unknown`] (the refresh walks, as without a watcher) whenever the watch could not be
//! made exact: no barrier or its event did not come; events were lost (an overflow or an error,
//! until a walk has run); a directory, an ignore file or `.ace.json` changed; the tree has a
//! symbolic link to a file (its target can change unseen); a `.gitignore` above the root or
//! `.git/info/exclude` differs from what the last walk saw (stamped, not watched); a file could
//! not be read at the last walk or refresh and no walk since read every file; no walk has run
//! since the watch began, or the last one used other ignore settings, is [`MAX_AGE`] old or found
//! under [`MIN_FILES`] candidates; more than [`MAX_PATHS`] paths changed; or a command wrote the index
//! outside a refresh.
//!
//! What a refresh was told is forgotten only once it has committed ([`Watch::refreshed`]): a
//! failed or cancelled refresh leaves every change for the next one.

use ace_engine::discovery::{could_list, is_ignored_directory};
use ace_engine::indexer::{IndexOptions, Refreshed};
use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Below this many candidate files a walk is cheap enough that the watcher does not vouch.
pub const MIN_FILES: usize = 1000;
/// A walk runs at least this often whatever the watcher saw.
pub const MAX_AGE: Duration = Duration::from_secs(5 * 60);
/// The longest wait for the barrier marker's event.
pub const BARRIER_WAIT: Duration = Duration::from_millis(50);
/// More changed paths than this and the refresh walks.
pub const MAX_PATHS: usize = 4096;
/// The folder under `.git` that holds the markers on Windows.
const GIT_MARKERS: &str = "ace-watch";
/// The folder in the index directory that holds the markers on Linux.
const INDEX_MARKERS: &str = "watch";

/// Where this OS's barrier marker goes (step 3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierPlace {
    /// `<index dir>/watch/`: the OS delivers that folder's events and the repository's in one
    /// ordered queue.
    IndexDir,
    /// `<root>/.git/ace-watch/`: inside the repository's own recursive watch.
    GitDir,
    /// No usable place: the watcher never vouches.
    Nowhere,
}

/// Step 3.1's choice for this OS.
pub const BARRIER_PLACE: BarrierPlace = if cfg!(windows) {
    BarrierPlace::GitDir
} else if cfg!(target_os = "linux") {
    BarrierPlace::IndexDir
} else {
    BarrierPlace::Nowhere
};

/// How repositories are watched; read once when the core starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchSettings {
    /// `ACE_DAEMON_WATCH=0` turns watching off: every refresh walks.
    pub enabled: bool,
    pub place: BarrierPlace,
    pub min_files: usize,
    pub max_age: Duration,
    pub barrier_wait: Duration,
}

impl Default for WatchSettings {
    fn default() -> Self {
        WatchSettings {
            enabled: true,
            place: BARRIER_PLACE,
            min_files: MIN_FILES,
            max_age: MAX_AGE,
            barrier_wait: BARRIER_WAIT,
        }
    }
}

/// Why the watcher cannot vouch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The tree has a symbolic link to a file.
    Links,
    /// Events were lost: the queue overflowed or the watch reported an error.
    Lapse,
    /// A directory, an ignore file or `.ace.json` changed.
    Structure,
    /// There is no place for a marker on this OS or in this repository.
    NoBarrier,
    /// The marker's event did not arrive in time.
    BarrierMissed,
    /// No walk has run since the watch began.
    NoWalk,
    /// An ignore file outside the watch changed (a `.gitignore` above the root), or
    /// `.git/info/exclude` did where no event said so.
    IgnoreFile,
    /// A file could not be read at the last walk or refresh, and no walk since found all readable.
    Unreadable,
    /// The last walk used other ignore settings.
    OtherSettings,
    /// The last walk is older than the settings' `max_age`.
    Stale,
    /// The last walk found fewer candidates than the settings' `min_files`.
    FewFiles,
    /// More than [`MAX_PATHS`] paths changed.
    TooMany,
    /// A command wrote the index outside a refresh.
    WroteOutside,
}

/// What can differ on disk from what the index last saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    /// Only a walk can tell.
    Unknown(Cause),
    /// These paths (relative to the root, `/`-separated) and nothing else.
    Exactly(BTreeSet<String>),
}

impl Changed {
    /// The paths, or `None` for [`Changed::Unknown`].
    pub fn paths(&self) -> Option<&BTreeSet<String>> {
        match self {
            Changed::Exactly(paths) => Some(paths),
            Changed::Unknown(_) => None,
        }
    }
}

/// The answer of one [`Watch::changed`] call, handed back to [`Watch::refreshed`].
#[derive(Debug, Clone)]
pub struct Seen {
    pub changed: Changed,
    mark: Mark,
    ignore_files: Vec<IgnoreFile>,
}

/// The point in the event stream a call stands at: every event counted up to `seq` was caused by
/// a change made before `at`.
#[derive(Debug, Clone, Copy)]
struct Mark {
    seq: u64,
    at: Instant,
}

/// The settings a walk lists files by, besides the tree: the ignore switch and the global ignore
/// file with its stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkKey {
    no_gitignore: bool,
    global_ignore: Option<IgnoreFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IgnoreFile {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: Option<u64>,
}

/// The ignore files a walk reads that the watch cannot be sure to hear of: a `.gitignore` in
/// each directory above `root`, and `.git/info/exclude` of `root` (on Linux its folder may not
/// have existed when the watch began) and of each directory above it (`root` may be a folder
/// inside a work tree). Each is stamped with its modification time and size, or its absence.
fn outside_ignore_files(root: &Path) -> Vec<IgnoreFile> {
    let above = root
        .ancestors()
        .skip(1)
        .map(|directory| directory.join(".gitignore"));
    let excludes = root
        .ancestors()
        .map(|directory| directory.join(".git").join("info").join("exclude"));
    above
        .chain(excludes)
        .map(|path| IgnoreFile::of(&path))
        .collect()
}

impl IgnoreFile {
    fn of(path: &Path) -> IgnoreFile {
        let metadata = std::fs::metadata(path).ok();
        IgnoreFile {
            path: path.to_path_buf(),
            modified: metadata.as_ref().and_then(|m| m.modified().ok()),
            len: metadata.as_ref().map(std::fs::Metadata::len),
        }
    }
}

impl WalkKey {
    /// The key of a refresh run with `options`.
    pub fn of(options: &IndexOptions) -> WalkKey {
        WalkKey {
            no_gitignore: options.no_gitignore,
            global_ignore: options
                .global_ignore
                .as_ref()
                .map(|path| IgnoreFile::of(path)),
        }
    }
}

#[derive(Debug, Clone)]
struct LastWalk {
    at: Instant,
    key: WalkKey,
    files: usize,
    /// The ignore files outside the events' reach, as they were before the walk began.
    ignore_files: Vec<IgnoreFile>,
}

#[derive(Debug, Clone, Copy)]
struct Unknown {
    cause: Cause,
    seq: u64,
}

/// Events taken in and not yet covered by a committed refresh.
#[derive(Debug, Default)]
struct Pending {
    /// Events counted so far.
    seq: u64,
    /// Changed paths with the count of their latest event.
    paths: HashMap<String, u64>,
    /// The latest event only a walk can follow.
    unknown: Option<Unknown>,
    links: bool,
    /// A file could not be read (a change of its permissions need not be an event): the mark
    /// time of the latest refresh that found one.
    unreadable: Option<Instant>,
    /// A directory was created: on Linux it needs a watch of its own.
    new_directories: bool,
    /// Marker files whose event has arrived.
    markers: HashSet<PathBuf>,
    last_walk: Option<LastWalk>,
}

impl Pending {
    fn unknown(&mut self, cause: Cause) {
        self.unknown = Some(Unknown {
            cause,
            seq: self.seq,
        });
    }
}

#[derive(Debug, Default)]
struct Shared {
    pending: Mutex<Pending>,
    arrived: Condvar,
}

impl Shared {
    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The event handler's side: sorts each event into the pending changes.
#[derive(Debug)]
struct Intake {
    root: PathBuf,
    markers: Option<PathBuf>,
    shared: Arc<Shared>,
    /// Held by a test to keep events from arriving, as a slow delivery would.
    #[cfg(test)]
    hold: Mutex<()>,
}

impl Intake {
    fn take(&self, event: notify::Result<Event>) {
        #[cfg(test)]
        let _held = self.hold.lock().unwrap_or_else(PoisonError::into_inner);
        let mut pending = self.shared.pending();
        pending.seq += 1;
        match event {
            Err(_) => pending.unknown(Cause::Lapse),
            Ok(event) => {
                if event.need_rescan() {
                    pending.unknown(Cause::Lapse);
                }
                if !matches!(event.kind, EventKind::Access(_)) {
                    for path in &event.paths {
                        self.sort(&mut pending, event.kind, path);
                    }
                }
            }
        }
        drop(pending);
        self.shared.arrived.notify_all();
    }

    fn sort(&self, pending: &mut Pending, kind: EventKind, path: &Path) {
        if let Some(markers) = &self.markers
            && path.parent() == Some(markers.as_path())
        {
            if !matches!(kind, EventKind::Remove(_)) {
                pending.markers.insert(path.to_path_buf());
            }
            return;
        }
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return;
        };
        let names: Vec<String> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect();
        let Some((name, directories)) = names.split_last() else {
            if matches!(
                kind,
                EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
            ) {
                pending.unknown(Cause::Structure);
            }
            return;
        };
        if names[0] == ".git" {
            if names == [".git", "info", "exclude"] {
                pending.unknown(Cause::Structure);
            }
            return;
        }
        if name == ".gitignore" || (directories.is_empty() && name == ".ace.json") {
            pending.unknown(Cause::Structure);
            return;
        }
        if !could_list(&names) {
            return;
        }
        match kind {
            EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder) => {
                pending.new_directories |= matches!(kind, EventKind::Create(_));
                pending.unknown(Cause::Structure);
                return;
            }
            EventKind::Remove(_) => {}
            _ => match std::fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    if !path.is_dir() {
                        pending.links = true;
                    }
                    return;
                }
                Ok(metadata) if metadata.is_dir() => {
                    // A directory's own modification is its entries changing; their events say
                    // which. Anything else (created, renamed) changes what a walk lists.
                    if !matches!(
                        kind,
                        EventKind::Modify(
                            ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_)
                        )
                    ) {
                        pending.new_directories = true;
                        pending.unknown(Cause::Structure);
                    }
                    return;
                }
                _ => {}
            },
        }
        if pending.paths.len() >= MAX_PATHS {
            pending.unknown(Cause::TooMany);
            return;
        }
        let seq = pending.seq;
        pending.paths.insert(names.join("/"), seq);
    }
}

/// The directories to watch on Linux (everything a walk can enter, and the ignored ones' parents),
/// and whether the tree has a symbolic link to a file.
struct Scan {
    directories: Vec<PathBuf>,
    links: bool,
}

fn scan(root: &Path) -> Scan {
    let mut found = Scan {
        directories: vec![root.to_path_buf()],
        links: false,
    };
    let mut next = 0;
    while next < found.directories.len() {
        let directory = found.directories[next].clone();
        next += 1;
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if kind.is_symlink() {
                found.links |= !entry.path().is_dir();
            } else if kind.is_dir() && !is_ignored_directory(&name) {
                found.directories.push(entry.path());
            }
        }
    }
    found
}

/// The marker folder for `root` and its index file `db_path`, created; `None` without one.
fn marker_folder(place: BarrierPlace, root: &Path, db_path: &Path) -> Option<PathBuf> {
    let folder = match place {
        BarrierPlace::IndexDir => db_path.parent()?.join(INDEX_MARKERS),
        BarrierPlace::GitDir => {
            let git = root.join(".git");
            if !git.is_dir() {
                return None;
            }
            git.join(GIT_MARKERS)
        }
        BarrierPlace::Nowhere => return None,
    };
    std::fs::create_dir_all(&folder).ok()?;
    Some(folder)
}

/// What [`Watch::changed`] holds while it runs: one barrier at a time.
#[derive(Debug, Default)]
struct Barrier {
    /// Markers written so far.
    written: u64,
    /// Directories with a watch of their own (Linux).
    watched: HashSet<PathBuf>,
}

/// One repository's watch. Dropping it ends the watch.
pub struct Watch {
    root: PathBuf,
    intake: Arc<Intake>,
    watcher: Mutex<RecommendedWatcher>,
    barrier: Mutex<Barrier>,
    /// Marker names start with this: the process and the watch, so no other watch's marker
    /// counts as this one's.
    prefix: String,
    settings: WatchSettings,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("root", &self.root)
            .field("markers", &self.intake.markers)
            .finish_non_exhaustive()
    }
}

/// Linux watches each directory on its own (ignored ones are never entered); elsewhere one
/// recursive watch on the root covers the tree.
const PER_DIRECTORY: bool = cfg!(target_os = "linux");

impl Watch {
    /// Starts watching `root`, whose index file is `db_path`.
    pub fn start(root: &Path, db_path: &Path, settings: WatchSettings) -> notify::Result<Watch> {
        static WATCHES: AtomicU64 = AtomicU64::new(0);
        let found = scan(root);
        let markers = marker_folder(settings.place, root, db_path);
        let shared = Arc::new(Shared::default());
        shared.pending().links = found.links;
        let intake = Arc::new(Intake {
            root: root.to_path_buf(),
            markers: markers.clone(),
            shared,
            #[cfg(test)]
            hold: Mutex::new(()),
        });
        let handler = {
            let intake = Arc::clone(&intake);
            move |event| intake.take(event)
        };
        // Changes only: the default also reports opening and closing (inotify `IN_OPEN`), so
        // every file a `grep` or a refresh reads would be an event to take and drop, and a large
        // tree's reads could overflow the queue.
        let config = notify::Config::default().with_event_kinds(notify::EventKindMask::CORE);
        let mut watcher = RecommendedWatcher::new(handler, config)?;
        let mut barrier = Barrier::default();
        if PER_DIRECTORY {
            for directory in found.directories {
                watcher.watch(&directory, RecursiveMode::NonRecursive)?;
                barrier.watched.insert(directory);
            }
            let info = root.join(".git").join("info");
            if info.is_dir() {
                watcher.watch(&info, RecursiveMode::NonRecursive)?;
            }
        } else {
            watcher.watch(root, RecursiveMode::Recursive)?;
        }
        if let Some(folder) = &markers
            && (PER_DIRECTORY || !folder.starts_with(root))
        {
            watcher.watch(folder, RecursiveMode::NonRecursive)?;
        }
        Ok(Watch {
            root: root.to_path_buf(),
            intake,
            watcher: Mutex::new(watcher),
            barrier: Mutex::new(barrier),
            prefix: format!(
                "{}-{}",
                std::process::id(),
                WATCHES.fetch_add(1, Ordering::Relaxed)
            ),
            settings,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn shared(&self) -> &Shared {
        &self.intake.shared
    }

    /// What can have changed since the last committed refresh: [`Changed::Exactly`] only when
    /// the barrier proved every change made before this call is among the paths.
    pub fn changed(&self, key: &WalkKey) -> Seen {
        let mut barrier = self.barrier.lock().unwrap_or_else(PoisonError::into_inner);
        self.watch_new_directories(&mut barrier);
        let passed = self.pass_barrier(&mut barrier);
        self.judge(key, passed)
    }

    /// [`Watch::changed`] as if the barrier had passed without writing one: the negative control
    /// of the tests.
    #[cfg(test)]
    fn changed_without_barrier(&self, key: &WalkKey) -> Seen {
        self.judge(key, Ok(()))
    }

    fn judge(&self, key: &WalkKey, passed: Result<(), Cause>) -> Seen {
        // Stamped before the lock: the stats must not hold up the events' intake.
        let ignore_files = outside_ignore_files(&self.root);
        let pending = self.shared().pending();
        let mark = Mark {
            seq: pending.seq,
            at: Instant::now(),
        };
        let unknown = |cause| Seen {
            changed: Changed::Unknown(cause),
            mark,
            ignore_files: ignore_files.clone(),
        };
        if pending.links {
            return unknown(Cause::Links);
        }
        if let Some(found) = pending.unknown {
            return unknown(found.cause);
        }
        if let Err(cause) = passed {
            return unknown(cause);
        }
        let Some(walk) = &pending.last_walk else {
            return unknown(Cause::NoWalk);
        };
        if walk.key != *key {
            return unknown(Cause::OtherSettings);
        }
        if walk.ignore_files != ignore_files {
            return unknown(Cause::IgnoreFile);
        }
        if pending.unreadable.is_some() {
            return unknown(Cause::Unreadable);
        }
        if walk.at.elapsed() > self.settings.max_age {
            return unknown(Cause::Stale);
        }
        if walk.files < self.settings.min_files {
            return unknown(Cause::FewFiles);
        }
        Seen {
            changed: Changed::Exactly(pending.paths.keys().cloned().collect()),
            mark,
            ignore_files,
        }
    }

    /// Writes a new marker and waits for its event.
    fn pass_barrier(&self, barrier: &mut Barrier) -> Result<(), Cause> {
        let Some(folder) = &self.intake.markers else {
            return Err(Cause::NoBarrier);
        };
        barrier.written += 1;
        let marker = folder.join(format!("{}-{}", self.prefix, barrier.written));
        if std::fs::write(&marker, b"").is_err() {
            return Err(Cause::NoBarrier);
        }
        let deadline = Instant::now() + self.settings.barrier_wait;
        let mut pending = self.shared().pending();
        let arrived = loop {
            if pending.markers.remove(&marker) {
                break true;
            }
            let now = Instant::now();
            if now >= deadline {
                break false;
            }
            pending = self
                .shared()
                .arrived
                .wait_timeout(pending, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        // Late events of earlier markers (or other watches' markers in a shared folder).
        pending.markers.clear();
        drop(pending);
        let _ = std::fs::remove_file(&marker);
        if arrived {
            Ok(())
        } else {
            Err(Cause::BarrierMissed)
        }
    }

    /// Linux: gives directories created since the last call a watch (the answer is `Unknown`
    /// meanwhile, and the walk it causes starts after this).
    fn watch_new_directories(&self, barrier: &mut Barrier) {
        if !PER_DIRECTORY {
            return;
        }
        {
            let mut pending = self.shared().pending();
            if !pending.new_directories {
                return;
            }
            pending.new_directories = false;
        }
        let found = scan(&self.root);
        let mut watcher = self.watcher.lock().unwrap_or_else(PoisonError::into_inner);
        let mut failed = false;
        for directory in found.directories {
            if barrier.watched.contains(&directory) {
                continue;
            }
            if watcher
                .watch(&directory, RecursiveMode::NonRecursive)
                .is_ok()
            {
                barrier.watched.insert(directory);
            } else {
                failed = true;
            }
        }
        let mut pending = self.shared().pending();
        pending.links |= found.links;
        if failed {
            pending.seq += 1;
            pending.unknown(Cause::Lapse);
        }
    }

    /// The refresh that was told `seen` has committed: the changes it covered are forgotten, and
    /// a walk clears what only a walk could follow (up to its mark) and becomes the last walk.
    pub fn refreshed(&self, seen: &Seen, refreshed: &Refreshed, key: WalkKey) {
        let mark = seen.mark;
        let mut pending = self.shared().pending();
        pending.paths.retain(|_, seq| *seq > mark.seq);
        // Refreshes can commit out of order: only a walk that read every file and began after
        // the refresh that could not read one clears it, and an older walk replaces no newer one.
        if refreshed.unreadable > 0 {
            pending.unreadable = pending.unreadable.max(Some(mark.at));
        } else if refreshed.walked && pending.unreadable.is_some_and(|at| at <= mark.at) {
            pending.unreadable = None;
        }
        if refreshed.walked {
            if pending.unknown.is_some_and(|found| found.seq <= mark.seq) {
                pending.unknown = None;
            }
            if pending
                .last_walk
                .as_ref()
                .is_none_or(|last| last.at <= mark.at)
            {
                pending.last_walk = Some(LastWalk {
                    at: mark.at,
                    key,
                    files: refreshed.files,
                    ignore_files: seen.ignore_files.clone(),
                });
            }
        }
    }

    /// A command wrote the index outside a refresh: the next refresh walks.
    pub fn wrote_outside(&self) {
        let mut pending = self.shared().pending();
        pending.seq += 1;
        pending.unknown(Cause::WroteOutside);
    }
}

#[cfg(test)]
mod tests;
