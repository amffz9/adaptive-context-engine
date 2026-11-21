//! Launcher: starts a daemon that outlives the client that starts it, survives that client's
//! process tree being killed, and holds none of its standard streams.
//!
//! - [`start`] (the client): nothing is run while a daemon holds the lock, or while the start
//!   marker `<name>.spawn` says an attempt is under way or the back-off after failed attempts has
//!   not passed (30 s after an attempt that failed once, then 2 min, 8 min, 32 min, 1 h). The
//!   one client that creates the marker runs the trampoline, `ace daemon spawn`, from its own
//!   executable (the source) in a process group of its own, and waits for it to exit. On Windows
//!   the trampoline is started holding none of the client's handles (`inherit_handles(false)`)
//!   and with no console.
//! - [`trampoline`] (`ace daemon spawn`): makes sure the image (a copy of the source, see
//!   [`place_image`]) exists, starts `ace daemon run` from it with null standard input and output
//!   and `daemon.log` as standard error, and exits without waiting. The daemon then leaves the
//!   trampoline's process group for a session of its own ([`detach`]): `setsid` fails for a group
//!   leader, which is why the trampoline is one and the daemon is not. On Windows the daemon is
//!   started in a process group and hidden console of its own instead.
//! - The daemon removes the marker once it listens and carries the failures before it into its
//!   status file. A daemon that is gone without an exit record before its idle time (killed with
//!   the sandbox or task it was born in) counts as one more failed start, made when it started
//!   ([`account_for_dead`]), so a place where daemons cannot outlive a command stops starting
//!   them.
//!
//! Auto-start runs on Unix, and on Windows when built with Rust 1.101 or newer ([`SUPPORTED`]):
//! the trampoline needs `inherit_handles(false)`, which the build script detects as the cfg
//! `ace_inherit_handles` (plan step 2.5). Built with an older compiler, Windows starts no daemon
//! (`ace daemon run` by hand works): std's start would let the daemon hold the client's standard
//! output pipe, so whoever reads it would wait for the daemon's whole life.

use crate::endpoint::{self, ExitRecord, Location, SpawnMarker, StatusFile};
use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Whether clients start daemons on this system: Unix, and Windows built with Rust 1.101 or newer.
pub const SUPPORTED: bool = cfg!(any(unix, all(windows, ace_inherit_handles)));
/// `ACE_DAEMON_START_WAIT_MS` when unset: how long a client waits for a daemon it (or another
/// client) just started.
pub const START_WAIT: Duration = Duration::from_millis(500);
/// A marker this young without an error is a start under way: other clients wait for it.
const UNDER_WAY: Duration = Duration::from_secs(5);
/// The longest a client waits for the trampoline to exit.
const TRAMPOLINE_LIMIT: Duration = Duration::from_secs(30);
/// The waits after 1, 2, 3, 4 and more failed attempts in a row.
const BACK_OFF: [Duration; 5] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(480),
    Duration::from_secs(1920),
    Duration::from_secs(3600),
];
/// The daemons' only output, in the daemon directory.
pub const LOG_FILE: &str = "daemon.log";
/// `daemon.log` is emptied when a daemon starts and finds it over this size.
const LOG_LIMIT: u64 = 5 * 1024 * 1024;
/// A temporary image copy older than this was left by a trampoline that died.
const STALE_COPY: Duration = Duration::from_secs(60);
/// Another build's image directory unused for this long is removed by a daemon.
const UNUSED_IMAGE: Duration = Duration::from_secs(600);
/// The file in an image directory that its daemons hold shared and its trampolines touch.
const IMAGE_LOCK: &str = "lock";

/// How long to wait after `failures` failed attempts in a row.
pub fn back_off(failures: u32) -> Duration {
    let index = usize::try_from(failures.saturating_sub(1)).unwrap_or(usize::MAX);
    BACK_OFF[index.min(BACK_OFF.len() - 1)]
}

/// When the next attempt after `marker` may be made (milliseconds since the Unix epoch).
pub fn next_attempt_ms(marker: &SpawnMarker) -> u64 {
    let wait = u64::try_from(back_off(marker.failures).as_millis()).unwrap_or(u64::MAX);
    marker.attempt_ms.saturating_add(wait)
}

/// Whether `marker` is an attempt still under way (another client's, or one whose daemon has not
/// listened yet).
pub fn under_way(marker: &SpawnMarker, now_ms: u64) -> bool {
    marker.error.is_none()
        && now_ms.saturating_sub(marker.attempt_ms)
            < u64::try_from(UNDER_WAY.as_millis()).unwrap_or(u64::MAX)
}

/// Where a daemon comes from: the build it is, the executable it is copied from, and where its
/// image goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub build: String,
    /// The client's executable; the daemon watches it and exits when it changes.
    pub source: PathBuf,
    /// The image directory: `<cache>/ace/daemon-bin`, or `<daemon directory>/bin` in
    /// repo-local mode. The trampoline falls back to the latter when the former cannot be used.
    pub images: PathBuf,
}

/// One daemon to start: where it lives and where it comes from. What the client passes the
/// trampoline and the trampoline the daemon, as arguments ([`Launch::args`], [`Launch::parse`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub location: Location,
    pub origin: Origin,
}

impl Launch {
    /// `daemon <command> --dir … --name … --build … --source … --images …`.
    pub fn args(&self, command: &str) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["daemon".into(), command.into()];
        for (flag, value) in [
            ("--dir", self.location.dir.as_os_str()),
            ("--name", self.location.name.as_ref()),
            ("--build", self.origin.build.as_ref()),
            ("--source", self.origin.source.as_os_str()),
            ("--images", self.origin.images.as_os_str()),
        ] {
            args.push(flag.into());
            args.push(value.to_os_string());
        }
        args
    }

    /// The words after `daemon spawn` or `daemon run`, as [`Launch::args`] wrote them.
    pub fn parse(words: &[String]) -> Result<Launch, String> {
        let mut values: [Option<&String>; 5] = [None; 5];
        const FLAGS: [&str; 5] = ["--dir", "--name", "--build", "--source", "--images"];
        let mut words = words.iter();
        while let Some(word) = words.next() {
            let index = FLAGS
                .iter()
                .position(|flag| flag == word)
                .ok_or_else(|| format!("Unexpected argument: {word}"))?;
            values[index] = Some(
                words
                    .next()
                    .ok_or_else(|| format!("Missing value for {word}"))?,
            );
        }
        let [
            Some(dir),
            Some(name),
            Some(build),
            Some(source),
            Some(images),
        ] = values
        else {
            return Err(format!("A launch needs {}", FLAGS.join(", ")));
        };
        Ok(Launch {
            location: Location {
                dir: PathBuf::from(dir),
                name: name.clone(),
            },
            origin: Origin {
                build: build.clone(),
                source: PathBuf::from(source),
                images: PathBuf::from(images),
            },
        })
    }
}

/// What [`start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// This client ran the trampoline, which started a daemon.
    Started,
    /// Another client's start is under way.
    UnderWay,
    NotStarted(NotStarted),
}

/// Why [`start`] ran nothing (or what it ran failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotStarted {
    /// A daemon holds the lock: one claiming its name, or one this client cannot reach.
    Live,
    /// Earlier attempts failed; the next is due at `next_ms`.
    BackingOff {
        failures: u32,
        next_ms: u64,
        error: Option<String>,
    },
    /// This client's attempt failed.
    Failed(String),
    /// Clients do not start daemons on this system yet.
    Unsupported,
}

impl std::fmt::Display for NotStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotStarted::Live => write!(f, "a daemon holds the lock but does not answer"),
            NotStarted::BackingOff {
                failures,
                next_ms,
                error,
            } => {
                write!(
                    f,
                    "not starting a daemon: {failures} failed start{} in a row, next attempt in {} s",
                    if *failures == 1 { "" } else { "s" },
                    next_ms.saturating_sub(endpoint::now_ms()).div_ceil(1000)
                )?;
                match error {
                    Some(error) => write!(f, " (last: {error})"),
                    None => Ok(()),
                }
            }
            NotStarted::Failed(error) => write!(f, "starting a daemon failed: {error}"),
            NotStarted::Unsupported => write!(f, "daemons are not started on this system"),
        }
    }
}

/// Starts the daemon of `launch` unless one is there, a start is under way or the back-off has
/// not passed. `sink` gets the `[ace] blocked:` line when daemons keep dying with the command
/// that started them.
pub fn start(launch: &Launch, sink: &mut dyn FnMut(&str)) -> Start {
    if !SUPPORTED {
        return Start::NotStarted(NotStarted::Unsupported);
    }
    let location = &launch.location;
    if endpoint::lock_held(location) {
        return Start::NotStarted(NotStarted::Live);
    }
    // Twice in a row, the last within the first back-off of its start: the pattern of a
    // sandbox that ends the daemon with the command, not of someone killing one by hand.
    if let Some(death) = account_for_dead(location)
        && death.failures >= 2
        && death.lived < back_off(1)
    {
        report_deaths(location, &death, sink);
    }
    let now = endpoint::now_ms();
    let before = match SpawnMarker::read(location) {
        None => 0,
        Some(marker) if under_way(&marker, now) => return Start::UnderWay,
        Some(marker) if now < next_attempt_ms(&marker) => {
            return Start::NotStarted(NotStarted::BackingOff {
                failures: marker.failures,
                next_ms: next_attempt_ms(&marker),
                error: marker.error,
            });
        }
        Some(_) => match SpawnMarker::take(location) {
            Some(marker) => marker.failures,
            None => return Start::UnderWay,
        },
    };
    let marker = SpawnMarker {
        failures: before.saturating_add(1),
        attempt_ms: now,
        error: None,
        pid: std::process::id(),
    };
    match marker.create(location) {
        Ok(true) => {}
        Ok(false) => return Start::UnderWay,
        Err(error) => {
            return Start::NotStarted(NotStarted::Failed(format!(
                "creating {}: {error}",
                location.file("spawn").display()
            )));
        }
    }
    match run_trampoline(launch) {
        Ok(()) => Start::Started,
        Err(error) => {
            let _ = SpawnMarker::record_error(location, &error);
            Start::NotStarted(NotStarted::Failed(error))
        }
    }
}

/// Runs the trampoline and waits for it; why it failed, from the marker it wrote when it could.
fn run_trampoline(launch: &Launch) -> Result<(), String> {
    let mut child = spawn_trampoline(launch).map_err(|error| {
        format!(
            "running {} daemon spawn: {error}",
            launch.origin.source.display()
        )
    })?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < TRAMPOLINE_LIMIT => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(None) => {
                return Err(format!(
                    "ace daemon spawn did not exit within {} s",
                    TRAMPOLINE_LIMIT.as_secs()
                ));
            }
            Err(error) => return Err(format!("waiting for ace daemon spawn: {error}")),
        }
    };
    if status.success() {
        return Ok(());
    }
    Err(SpawnMarker::read(&launch.location)
        .and_then(|marker| marker.error)
        .unwrap_or_else(|| format!("ace daemon spawn exited with {status}")))
}

/// Starts `<source> daemon spawn …` with null standard streams, in the daemon directory, as the
/// leader of a process group of its own.
#[cfg(unix)]
fn spawn_trampoline(launch: &Launch) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    Command::new(&launch.origin.source)
        .args(launch.args("spawn"))
        .current_dir(&launch.location.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
}

/// Starts `<source> daemon spawn …` holding none of the client's handles, in the daemon directory,
/// with no console and in a process group of its own. Without `inherit_handles(false)` the
/// trampoline, and through it the daemon, would hold every inheritable handle of the client: the
/// caller's stdout pipe among them. The trampoline's standard handles are unusable that way (the
/// values std passes mean nothing in it), so it writes to none of them.
#[cfg(all(windows, ace_inherit_handles))]
#[expect(
    clippy::incompatible_msrv,
    reason = "compiled only by Rust 1.101 or newer (`ace_inherit_handles`, see build.rs); \
              `rust-version` stays at what the rest needs"
)]
fn spawn_trampoline(launch: &Launch) -> std::io::Result<std::process::Child> {
    use crate::creation_flags::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
    use std::os::windows::process::CommandExt;
    Command::new(&launch.origin.source)
        .args(launch.args("spawn"))
        .current_dir(&launch.location.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .inherit_handles(false)
        .spawn()
}

/// Windows built with a compiler older than Rust 1.101 starts no daemon: the trampoline cannot be
/// started holding none of the client's handles (`inherit_handles(false)`; plan step 2.5).
#[cfg(not(any(unix, all(windows, ace_inherit_handles))))]
fn spawn_trampoline(_launch: &Launch) -> std::io::Result<std::process::Child> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "daemons are not started on this system yet",
    ))
}

/// A daemon found gone without an exit record before its idle time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Death {
    pub pid: u32,
    /// How long it lived, as far as anyone can tell (until it was found gone).
    pub lived: Duration,
    /// The failed starts in a row, this one included.
    pub failures: u32,
}

/// When the daemon of `location` (whose lock nobody holds) left a status file and no exit
/// record, removes the status file; when it died before its idle time, counts that as a failed
/// start made when it started and returns it. Only one process counts each death: the one that
/// renames the status file away.
pub fn account_for_dead(location: &Location) -> Option<Death> {
    let status_path = location.file("json");
    if !status_path.exists() {
        return None;
    }
    let taken = location.dir.join(format!(
        "{}.{}.dead",
        location.file_name("json"),
        std::process::id()
    ));
    std::fs::rename(&status_path, &taken).ok()?;
    let status: Option<StatusFile> = std::fs::read(&taken)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let _ = std::fs::remove_file(&taken);
    let status = status?;
    let exited = ExitRecord::read(location).is_some_and(|exit| exit.time_ms >= status.started_ms);
    let lived_ms = endpoint::now_ms().saturating_sub(status.started_ms);
    if exited || lived_ms >= status.settings.idle_ms {
        return None;
    }
    let lived = Duration::from_millis(lived_ms);
    let failures = status.start_failures.saturating_add(1);
    let marker = SpawnMarker {
        failures,
        attempt_ms: status.started_ms,
        error: Some(format!(
            "the daemon (pid {}) was gone within {} s of its start, without an exit record",
            status.pid,
            lived.as_secs().max(1)
        )),
        pid: std::process::id(),
    };
    let _ = marker.create(location);
    Some(Death {
        pid: status.pid,
        lived,
        failures,
    })
}

/// The `[ace] blocked:` line for daemons that keep dying soon after they start: on the sink and
/// in the directory's `blocked` file. Said by the client that found the death, so once per
/// back-off period.
fn report_deaths(location: &Location, death: &Death, sink: &mut dyn FnMut(&str)) {
    let line = format!(
        "[ace] blocked: keeping a daemon alive in {} ({} in a row were gone before their idle time without an exit record; the last, pid {}, after {} s). Daemons cannot outlive a command here; running without the daemon. Run one command outside the sandbox, or configure ace as an MCP server, so that a daemon started there serves this shell.",
        location.dir.display(),
        death.failures,
        death.pid,
        death.lived.as_secs().max(1),
    );
    sink(&format!("{line}\n"));
    let _ = ace_engine::blocked::record(&location.dir, &line);
}

/// `ace daemon spawn`: places the image and starts the daemon from it. On failure the error is
/// also written into the start marker, for the client and for `ace daemon status`.
pub fn trampoline(launch: &Launch) -> Result<u32, String> {
    let started = image_and_daemon(launch);
    if let Err(error) = &started {
        let _ = SpawnMarker::record_error(&launch.location, error);
    }
    started
}

fn image_and_daemon(launch: &Launch) -> Result<u32, String> {
    let image = place_image(&launch.location, &launch.origin)?;
    let log = open_log(&launch.location.dir).map_err(|error| {
        format!(
            "opening {}: {error}",
            launch.location.dir.join(LOG_FILE).display()
        )
    })?;
    if image.copied {
        let mut log = &log;
        let _ = std::io::Write::write_all(
            &mut log,
            format!("[ace] daemon image copied to {}\n", image.path.display()).as_bytes(),
        );
    }
    let mut daemon = Command::new(&image.path);
    daemon
        .args(launch.args("run"))
        .current_dir(&launch.location.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    #[cfg(windows)]
    {
        use crate::creation_flags::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        use std::os::windows::process::CommandExt;
        // A hidden console of its own, shared by the `git` it runs; no terminal's close reaches it.
        daemon.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    let child = daemon
        .spawn()
        .map_err(|error| format!("starting the image {}: {error}", image.path.display()))?;
    Ok(child.id())
}

/// `daemon.log`, emptied when over its size limit, opened for appending.
fn open_log(dir: &Path) -> std::io::Result<File> {
    let path = dir.join(LOG_FILE);
    let oversized = std::fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_LIMIT);
    let mut options = OpenOptions::new();
    if oversized {
        options.write(true).truncate(true);
    } else {
        options.append(true);
    }
    options.create(true).open(path)
}

/// The executable a daemon runs, and whether this trampoline copied it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub path: PathBuf,
    pub copied: bool,
}

/// Makes sure the image of `origin` exists: `<images>/<build id>/<source file name>`, or under
/// `<daemon directory>/bin` when the image directory cannot be used. A copy goes to a temporary
/// name beside the image and is renamed into place, so an image that exists is complete; a
/// trampoline that loses the race to another uses the winner's. A daemon runs the image, never
/// the source, so overwriting, renaming or rebuilding the source never touches it.
pub fn place_image(location: &Location, origin: &Origin) -> Result<Image, String> {
    let mut bases = vec![origin.images.clone()];
    let fallback = location.dir.join("bin");
    if fallback != origin.images {
        bases.push(fallback);
    }
    let mut errors = Vec::new();
    for base in &bases {
        match place_image_in(base, origin) {
            Ok(image) => return Ok(image),
            Err(error) => errors.push(format!("{}: {error}", base.display())),
        }
    }
    Err(format!("placing the daemon image: {}", errors.join("; ")))
}

fn place_image_in(base: &Path, origin: &Origin) -> std::io::Result<Image> {
    let dir = base.join(&origin.build);
    create_private_dirs(&dir)?;
    touch_image_lock(&dir)?;
    let name = origin
        .source
        .file_name()
        .ok_or_else(|| std::io::Error::other("the source has no file name"))?;
    let path = dir.join(name);
    remove_stale_copies(&dir, &name.to_string_lossy());
    let source_len = std::fs::metadata(&origin.source)?.len();
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() == source_len) {
        return Ok(Image {
            path,
            copied: false,
        });
    }
    static COPIES: AtomicUsize = AtomicUsize::new(0);
    let temporary = dir.join(format!(
        "{}.{}-{}.tmp",
        name.to_string_lossy(),
        std::process::id(),
        COPIES.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::copy(&origin.source, &temporary)?;
    match std::fs::rename(&temporary, &path) {
        Ok(()) => Ok(Image { path, copied: true }),
        // Another trampoline's image is in place (Windows refuses to rename over it).
        Err(_) if std::fs::metadata(&path).is_ok_and(|meta| meta.len() == source_len) => {
            let _ = std::fs::remove_file(&temporary);
            Ok(Image {
                path,
                copied: false,
            })
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

fn create_private_dirs(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Marks the image directory as just used, so no daemon of another build removes it before the
/// daemon about to start holds it.
fn touch_image_lock(dir: &Path) -> std::io::Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(IMAGE_LOCK))?;
    file.set_modified(SystemTime::now())
}

/// Removes `<name>.<pid>-<n>.tmp` copies older than [`STALE_COPY`] from `dir`.
fn remove_stale_copies(dir: &Path, name: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let file = entry.file_name().to_string_lossy().into_owned();
        let Some(middle) = file
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.strip_suffix(".tmp"))
        else {
            continue;
        };
        if middle.is_empty()
            || !middle
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'-')
        {
            continue;
        }
        if older_than(&entry.path(), STALE_COPY) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn older_than(path: &Path, age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|elapsed| elapsed >= age)
}

/// A daemon's hold on the image it runs: while it is held no daemon of another build removes it.
#[derive(Debug)]
pub struct ImageHold {
    _lock: File,
}

/// When `exe` is an image (`<images>/<build>/<file>`), holds it for this daemon's life and
/// removes, in the background, the image directories of other builds that nobody holds and
/// nobody used for [`UNUSED_IMAGE`].
pub fn hold_image(exe: &Path, build: &str) -> Option<ImageHold> {
    let dir = exe.parent()?;
    if dir.file_name()? != build {
        return None;
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(IMAGE_LOCK))
        .ok()?;
    lock.lock_shared().ok()?;
    if let Some(base) = dir.parent() {
        let (base, build) = (base.to_path_buf(), build.to_string());
        std::thread::spawn(move || remove_other_images(&base, &build));
    }
    Some(ImageHold { _lock: lock })
}

/// Removes the image directories in `base` other than `build`'s that no daemon holds and no
/// trampoline touched for [`UNUSED_IMAGE`]; how many.
pub fn remove_other_images(base: &Path, build: &str) -> usize {
    let Ok(entries) = std::fs::read_dir(base) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if entry.file_name() == build || !dir.is_dir() {
            continue;
        }
        let lock_path = dir.join(IMAGE_LOCK);
        let Ok(lock) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
            continue;
        };
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock | TryLockError::Error(_)) => continue,
        }
        if older_than(&lock_path, UNUSED_IMAGE) && std::fs::remove_dir_all(&dir).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Puts the daemon in a session of its own (Unix): it then shares no process group, session
/// or terminal with the client that started it.
pub fn detach() -> Result<(), String> {
    #[cfg(unix)]
    {
        rustix::process::setsid()
            .map(|_| ())
            .map_err(|error| format!("setsid: {error}"))
    }
    #[cfg(not(unix))]
    {
        Ok(())
    }
}

/// The image directory shared by every daemon directory: `<cache>/ace/daemon-bin`.
pub fn shared_images(cache: &Path) -> PathBuf {
    cache.join("ace").join("daemon-bin")
}

/// Waits up to `wait` for a daemon at `location` to accept a connection over `carriers`.
pub fn wait_for(
    location: &Location,
    carriers: endpoint::Carriers,
    connect: Duration,
    wait: Duration,
) -> Result<endpoint::Connection, endpoint::ConnectFailed> {
    let deadline = Instant::now() + wait;
    loop {
        match endpoint::connect(location, carriers, connect) {
            Ok(connection) => return Ok(connection),
            Err(failed) if Instant::now() >= deadline => return Err(failed),
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

#[cfg(test)]
mod tests;
