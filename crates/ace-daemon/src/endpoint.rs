//! Endpoint: the daemon directory and its files, the only contract between builds.
//!
//! Per daemon, `<name>` being its endpoint key:
//!
//! | File | Meaning |
//! |---|---|
//! | `<name>.lock` | Held exclusively by the live daemon (a std file lock): the proof of life. Never removed. |
//! | `<name>.sock` | The `AF_UNIX` socket. May be stale; only the lock holder removes and rebinds it. |
//! | `<name>.port` | `<port> <token>`: the loopback TCP carrier. Stale like the socket. |
//! | `<name>.json` | [`StatusFile`]: pid, build, source executable, carriers, start time, settings. |
//! | `<name>.stop` | [`StopFile`]: asks that daemon to exit. One older than a daemon's claim is removed. |
//! | `<name>.spawn` | [`SpawnMarker`]: created atomically by the one client that starts a daemon; the failed attempts in a row and the last error. Removed by the daemon once it listens. |
//! | `<name>.exit` | [`ExitRecord`]: written by a daemon that exits on purpose. |
//! | `<name>.misses` | [`Misses`]: per-kind counts of the requests clients ran without that daemon, and the last one. Written by clients. |
//! | `blocked` | What clients and commands found blocked (`ace_engine::blocked`): the last 20 lines. |
//!
//! The socket is bound and connected by its relative name (see [`crate::transport`]), so the
//! directory may be anywhere.

use crate::protocol::PROTOCOL;
use crate::transport::{self, CONNECT_LIMIT, Carrier, Stream, Unreachable};
use ace_engine::commands::EnvVars;
use ace_engine::location::{self, Env, sha256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long [`claim`] retries a lock that another process holds.
pub const CLAIM_WAIT: Duration = Duration::from_secs(2);
const CLAIM_STEP: Duration = Duration::from_millis(50);

/// One daemon's place: its directory and its name in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// The canonical daemon directory.
    pub dir: PathBuf,
    /// The endpoint key: 16 hex digits, 8 in repo-local mode.
    pub name: String,
}

impl Location {
    /// `<name>.<extension>`.
    pub fn file_name(&self, extension: &str) -> String {
        format!("{}.{extension}", self.name)
    }

    /// `<dir>/<name>.<extension>`.
    pub fn file(&self, extension: &str) -> PathBuf {
        self.dir.join(self.file_name(extension))
    }

    /// The location of another daemon (`name`) in the same directory.
    pub fn sibling(&self, name: &str) -> Location {
        Location {
            dir: self.dir.clone(),
            name: name.to_string(),
        }
    }
}

/// Why no daemon directory can be used: the command runs without a daemon.
#[derive(Debug)]
pub enum Unusable {
    /// It cannot be created or read.
    Missing { dir: PathBuf, error: std::io::Error },
    /// It belongs to another user.
    NotOwned { dir: PathBuf },
    /// It cannot be written.
    NotWritable { dir: PathBuf },
}

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::Missing { dir, error } => {
                write!(
                    f,
                    "the daemon directory {} is unusable: {error}",
                    dir.display()
                )
            }
            Unusable::NotOwned { dir } => write!(
                f,
                "the daemon directory {} belongs to another user",
                dir.display()
            ),
            Unusable::NotWritable { dir } => {
                write!(f, "the daemon directory {} is not writable", dir.display())
            }
        }
    }
}

/// The daemon directory before it is created: where, and whether it is a repository's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonDirectory {
    pub dir: PathBuf,
    /// `<root>/.ace/daemon/`: names use 8 hex digits of the key.
    pub repo_local: bool,
}

/// The daemon directory for a client in `cwd` with `vars` (and `--root`): `ACE_DAEMON_DIR`; in
/// repo-local mode `<root>/.ace/daemon/`; otherwise `<cache>/ace/daemon/`.
pub fn daemon_directory(cwd: &Path, vars: &EnvVars, root_arg: Option<&str>) -> DaemonDirectory {
    let env = Env::from_vars(vars);
    let root = location::resolve_root(cwd, &env, root_arg).ok();
    daemon_directory_for(cwd, vars, root.as_deref())
}

/// [`daemon_directory`] for a client whose root is already resolved (`None`: it could not be).
pub fn daemon_directory_for(cwd: &Path, vars: &EnvVars, root: Option<&Path>) -> DaemonDirectory {
    if let Some(dir) = vars.get("ACE_DAEMON_DIR").filter(|dir| !dir.is_empty()) {
        return DaemonDirectory {
            dir: cwd.join(dir),
            repo_local: false,
        };
    }
    let env = Env::from_vars(vars);
    let repo_local_root = root
        .and_then(|root| location::index_location(root, cwd, &env).ok())
        .filter(|found| found.repo_local)
        .map(|found| found.root);
    match repo_local_root {
        Some(root) => DaemonDirectory {
            dir: root.join(location::REPO_LOCAL_DIR_NAME).join("daemon"),
            repo_local: true,
        },
        None => DaemonDirectory {
            dir: location::user_cache_directory(cwd, &env)
                .join("ace")
                .join("daemon"),
            repo_local: false,
        },
    }
}

/// What identifies an executable: its length and modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    /// Nanoseconds since the Unix epoch.
    pub modified_ns: u128,
}

impl FileStamp {
    pub fn of(path: &Path) -> std::io::Result<FileStamp> {
        let metadata = std::fs::metadata(path)?;
        let modified_ns = metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        Ok(FileStamp {
            len: metadata.len(),
            modified_ns,
        })
    }
}

/// The build id of the executable at `exe`: `<version>-<file length>-<file mtime ns>`.
pub fn build_id(exe: &Path) -> std::io::Result<String> {
    let stamp = FileStamp::of(exe)?;
    Ok(format!(
        "{}-{}-{}",
        env!("CARGO_PKG_VERSION"),
        stamp.len,
        stamp.modified_ns
    ))
}

/// This machine's name (part of the key, so hosts sharing a home directory keep apart).
pub fn host_name(vars: &EnvVars) -> String {
    #[cfg(unix)]
    {
        let _ = vars;
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(not(unix))]
    {
        vars.get("COMPUTERNAME").cloned().unwrap_or_default()
    }
}

/// The endpoint key: the first 16 hex digits of SHA-256 over the canonical daemon directory, the
/// host name, the build id and the protocol version.
pub fn key(canonical_dir: &Path, host: &str, build: &str) -> String {
    let text = format!(
        "{}\n{host}\n{build}\n{PROTOCOL}",
        canonical_dir.to_string_lossy()
    );
    sha256::digest(text.as_bytes())[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Creates the daemon directory when missing (0700 on Unix) and checks it is the caller's own
/// and writable.
fn prepare(dir: &Path) -> Result<PathBuf, Unusable> {
    let missing = |error| Unusable::Missing {
        dir: dir.to_path_buf(),
        error,
    };
    if !dir.is_dir() {
        create_private_dir(dir).map_err(missing)?;
    }
    let canonical = ace_engine::platform::canonicalize(dir).map_err(missing)?;
    let metadata = std::fs::metadata(&canonical).map_err(missing)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != rustix::process::geteuid().as_raw() {
            return Err(Unusable::NotOwned { dir: canonical });
        }
        if metadata.mode() & 0o200 == 0 {
            return Err(Unusable::NotWritable { dir: canonical });
        }
        if metadata.mode() & 0o077 != 0 {
            let _ = std::fs::set_permissions(&canonical, std::fs::Permissions::from_mode(0o700));
        }
    }
    #[cfg(not(unix))]
    if metadata.permissions().readonly() {
        return Err(Unusable::NotWritable { dir: canonical });
    }
    Ok(canonical)
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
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

/// Where the daemon of `build` lives for `directory`: the directory is created when missing and
/// canonicalised before hashing.
pub fn locate(directory: &DaemonDirectory, host: &str, build: &str) -> Result<Location, Unusable> {
    let dir = prepare(&directory.dir)?;
    let mut name = key(&dir, host, build);
    if directory.repo_local {
        name.truncate(8);
    }
    Ok(Location { dir, name })
}

/// A daemon's hold on its name, released when dropped (or by the OS when the process dies).
#[derive(Debug)]
pub struct Claim {
    _lock: File,
    /// When it was taken.
    pub at: SystemTime,
}

fn open_lock(location: &Location) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(location.file("lock"))
}

/// Takes `location`'s lock, retrying for `wait` while another process holds it. `None` when it is
/// still held then.
pub fn claim(location: &Location, wait: Duration) -> std::io::Result<Option<Claim>> {
    let file = open_lock(location)?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => {
                return Ok(Some(Claim {
                    _lock: file,
                    at: SystemTime::now(),
                }));
            }
            Err(TryLockError::WouldBlock) if started.elapsed() < wait => {
                std::thread::sleep(CLAIM_STEP);
            }
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Whether some process holds `location`'s lock (it briefly takes and releases a free one).
/// The lock file is opened read-only, so the probe also works where the daemon directory can't
/// be written (a read-only sandbox looking at a daemon started outside it).
pub fn lock_held(location: &Location) -> bool {
    let Ok(file) = OpenOptions::new().read(true).open(location.file("lock")) else {
        return false;
    };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

/// Which carriers to use: both, in order, unless `ACE_DAEMON_CARRIER` names one (`unix` or
/// `tcp`; a test switch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Carriers {
    pub unix: bool,
    pub tcp: bool,
}

impl Carriers {
    pub const BOTH: Carriers = Carriers {
        unix: true,
        tcp: true,
    };

    pub fn from_vars(vars: &EnvVars) -> Carriers {
        match vars.get("ACE_DAEMON_CARRIER").map(String::as_str) {
            Some("unix") => Carriers {
                unix: true,
                tcp: false,
            },
            Some("tcp") => Carriers {
                unix: false,
                tcp: true,
            },
            _ => Carriers::BOTH,
        }
    }
}

/// `<name>.port`: the loopback carrier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortFile {
    pub port: u16,
    pub token: String,
}

impl PortFile {
    pub fn read(location: &Location) -> std::io::Result<PortFile> {
        let text = std::fs::read_to_string(location.file("port"))?;
        let mut words = text.split_whitespace();
        let port = words.next().and_then(|word| word.parse::<u16>().ok());
        let token = words.next();
        match (port, token) {
            (Some(port), Some(token)) => Ok(PortFile {
                port,
                token: token.to_string(),
            }),
            _ => Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "malformed port file",
            )),
        }
    }

    pub fn write(&self, location: &Location) -> std::io::Result<()> {
        write_atomically(
            &location.file("port"),
            format!("{} {}\n", self.port, self.token).as_bytes(),
        )
    }
}

/// A random token: 128 bits from the standard library's randomly seeded hashers.
pub fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut words = [0u64; 2];
    for (index, word) in words.iter_mut().enumerate() {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(now_ns());
        hasher.write_u32(std::process::id());
        hasher.write_usize(index);
        *word = hasher.finish();
    }
    format!("{:016x}{:016x}", words[0], words[1])
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos())
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    u64::try_from(now_ns() / 1_000_000).unwrap_or(u64::MAX)
}

/// Writes `bytes` to `path` through a temporary file and a rename, so readers never see half.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?;
    write_atomically(path, &bytes)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The settings a daemon took at start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartSettings {
    pub idle_ms: u64,
    pub gpu_idle_ms: u64,
    /// Absent in a status file an older daemon wrote: the default then.
    #[serde(default = "default_repo_idle_ms")]
    pub repo_idle_ms: u64,
    pub cache_mb: u64,
}

fn default_repo_idle_ms() -> u64 {
    u64::try_from(crate::repos::IDLE_RELEASE.as_millis()).unwrap_or(u64::MAX)
}

/// `<name>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusFile {
    pub pid: u32,
    pub role: String,
    pub build: String,
    /// The executable the daemon was started from (its source; it watches it for changes).
    pub source: PathBuf,
    /// `<name>.sock` when listening on `AF_UNIX`.
    pub socket: Option<String>,
    /// The loopback port when listening on TCP.
    pub port: Option<u16>,
    pub started_ms: u64,
    pub settings: StartSettings,
    /// Failed start attempts in a row before this daemon started (from its start marker), so a
    /// daemon that is killed soon after it started adds to them (see `launcher`).
    #[serde(default)]
    pub start_failures: u32,
}

impl StatusFile {
    pub fn read(location: &Location) -> Option<StatusFile> {
        read_json(&location.file("json"))
    }

    pub fn write(&self, location: &Location) -> std::io::Result<()> {
        write_json(&location.file("json"), self)
    }
}

/// `<name>.stop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopFile {
    /// `ace daemon stop --now`: bulk builds are cancelled too.
    pub now: bool,
    pub time_ms: u64,
}

impl StopFile {
    /// The stop request for `location`, when there is one.
    pub fn read(location: &Location) -> Option<StopFile> {
        let path = location.file("stop");
        // An unreadable or empty file still asks for a stop.
        std::fs::metadata(&path).ok()?;
        Some(read_json(&path).unwrap_or(StopFile {
            now: false,
            time_ms: 0,
        }))
    }

    /// When the stop file was last written, by its modification time.
    pub fn written(location: &Location) -> Option<SystemTime> {
        std::fs::metadata(location.file("stop"))
            .ok()?
            .modified()
            .ok()
    }
}

/// Asks the daemon at `location` to exit (`now`: without waiting for bulk builds).
pub fn request_stop(location: &Location, now: bool) -> std::io::Result<()> {
    write_json(
        &location.file("stop"),
        &StopFile {
            now,
            time_ms: now_ms(),
        },
    )
}

/// `<name>.exit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitRecord {
    pub pid: u32,
    /// `stop`, `replaced`, `idle`, `unhealthy`.
    pub cause: String,
    pub time_ms: u64,
}

impl ExitRecord {
    pub fn read(location: &Location) -> Option<ExitRecord> {
        read_json(&location.file("exit"))
    }

    pub fn write(&self, location: &Location) -> std::io::Result<()> {
        write_json(&location.file("exit"), self)
    }
}

/// Connects to the daemon at `location` over the first of `carriers` that works: `AF_UNIX`, then
/// loopback TCP. The token to send over TCP comes with the stream. The error holds every
/// carrier's.
pub fn connect(
    location: &Location,
    carriers: Carriers,
    limit: Duration,
) -> Result<Connection, ConnectFailed> {
    let mut attempts = Vec::new();
    // No socket file, no daemon behind it: said without creating a socket, which on Windows
    // alone costs about a millisecond (the common case of a command that finds no daemon).
    let socket_missing = std::fs::symlink_metadata(location.file("sock"))
        .is_err_and(|error| error.kind() == ErrorKind::NotFound);
    if carriers.unix && socket_missing {
        attempts.push(Unreachable {
            carrier: Carrier::Unix,
            error: std::io::Error::new(ErrorKind::NotFound, "no socket file"),
        });
    } else if carriers.unix {
        match transport::connect_unix(&location.dir, &location.file_name("sock"), limit) {
            Ok(stream) => {
                return Ok(Connection {
                    stream,
                    token: None,
                });
            }
            Err(error) => attempts.push(error),
        }
    }
    if carriers.tcp {
        let connected = PortFile::read(location)
            .map_err(|error| Unreachable {
                carrier: Carrier::Tcp,
                error,
            })
            .and_then(|port| Ok((transport::connect_tcp(port.port, limit)?, port.token)));
        match connected {
            Ok((stream, token)) => {
                return Ok(Connection {
                    stream,
                    token: Some(token),
                });
            }
            Err(error) => attempts.push(error),
        }
    }
    Err(ConnectFailed { attempts })
}

/// No carrier connected: each one's error, in the order tried.
#[derive(Debug)]
pub struct ConnectFailed {
    pub attempts: Vec<Unreachable>,
}

impl ConnectFailed {
    /// A carrier the system refused (a sandbox, a policy), rather than one with no daemon behind.
    pub fn refused(&self) -> Option<&Unreachable> {
        self.attempts
            .iter()
            .find(|attempt| attempt.error.kind() == ErrorKind::PermissionDenied)
    }
}

impl std::fmt::Display for ConnectFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.attempts.is_empty() {
            return write!(f, "no carrier to try");
        }
        let attempts: Vec<String> = self.attempts.iter().map(ToString::to_string).collect();
        write!(f, "{}", attempts.join("; "))
    }
}

/// A connection to a daemon and the token its first frame carries.
#[derive(Debug)]
pub struct Connection {
    pub stream: Stream,
    pub token: Option<String>,
}

/// Whether a daemon serves at `location`: a successful connect says so; failing that, a held lock
/// (a daemon claiming, or one whose carriers this caller cannot reach).
pub fn is_live(location: &Location, carriers: Carriers) -> bool {
    if let Ok(connection) = connect(location, carriers, CONNECT_LIMIT) {
        connection.stream.close();
        return true;
    }
    lock_held(location)
}

/// The files of a daemon that is not running (never its lock, which a starting daemon may be
/// about to take).
const STALE_FILES: [&str; 5] = ["sock", "port", "json", "stop", "exit"];

/// Removes the files of a daemon that is not running.
pub fn clear(location: &Location) {
    for extension in STALE_FILES {
        let _ = std::fs::remove_file(location.file(extension));
    }
}

/// `<name>.misses`: the requests clients ran without that daemon (all but those with the daemon
/// switched off), counted by kind (`unreachable`, `timed-out`, `failed(<reason>)`), and the last.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Misses {
    pub counts: BTreeMap<String, u64>,
    pub last: Option<LastMiss>,
}

/// The latest miss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastMiss {
    pub kind: String,
    pub detail: String,
    pub time_ms: u64,
}

impl Misses {
    pub fn read(location: &Location) -> Option<Misses> {
        read_json(&location.file("misses"))
    }

    /// Adds one miss of `kind`, which becomes the last. Clients record under the file's lock, so
    /// none is lost to another client recording at the same moment.
    pub fn record(location: &Location, kind: &str, detail: &str) -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(location.file("misses"))?;
        file.lock()?;
        let mut text = Vec::new();
        file.read_to_end(&mut text)?;
        let mut misses: Misses = serde_json::from_slice(&text).unwrap_or_default();
        *misses.counts.entry(kind.to_string()).or_default() += 1;
        misses.last = Some(LastMiss {
            kind: kind.to_string(),
            detail: detail.to_string(),
            time_ms: now_ms(),
        });
        let bytes = serde_json::to_vec_pretty(&misses)
            .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?;
        file.set_len(0)?;
        file.rewind()?;
        file.write_all(&bytes)
    }
}

/// `<name>.spawn`: a start of that daemon under way or failed. Every attempt counts as failed
/// until its daemon listens and removes the marker, so a marker that outlives its back-off with
/// no daemon is one more failure without anyone writing it down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnMarker {
    /// Start attempts in a row that have not (yet) given a listening daemon, the latest included.
    pub failures: u32,
    /// When the latest attempt began.
    pub attempt_ms: u64,
    /// Why the latest attempt failed, when that is known.
    pub error: Option<String>,
    /// The process that made the latest attempt.
    pub pid: u32,
}

impl SpawnMarker {
    /// The marker of `location`. One that exists but cannot be read yet (its creator is writing
    /// it) is an attempt that began at the file's modification time.
    pub fn read(location: &Location) -> Option<SpawnMarker> {
        let path = location.file("spawn");
        let bytes = std::fs::read(&path).ok()?;
        serde_json::from_slice(&bytes).ok().or_else(|| {
            let written = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some(SpawnMarker {
                failures: 1,
                attempt_ms: u64::try_from(
                    written
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |since| since.as_millis()),
                )
                .unwrap_or(u64::MAX),
                error: None,
                pid: 0,
            })
        })
    }

    /// Creates the marker only when there is none: `false` when another process has one.
    pub fn create(&self, location: &Location) -> std::io::Result<bool> {
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(location.file("spawn"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => return Err(error),
        };
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?;
        file.write_all(&bytes)?;
        Ok(true)
    }

    /// Takes the marker away from every other process (an atomic rename) and returns it: the
    /// caller may then make the next attempt. `None` when another process took it first.
    pub fn take(location: &Location) -> Option<SpawnMarker> {
        let taken = location.dir.join(format!(
            "{}.{}.taken",
            location.file_name("spawn"),
            std::process::id()
        ));
        std::fs::rename(location.file("spawn"), &taken).ok()?;
        let marker = serde_json::from_slice(&std::fs::read(&taken).ok()?).ok();
        let _ = std::fs::remove_file(&taken);
        Some(marker.unwrap_or(SpawnMarker {
            failures: 1,
            attempt_ms: 0,
            error: None,
            pid: 0,
        }))
    }

    /// Writes why the latest attempt failed into the marker, when it is still there.
    pub fn record_error(location: &Location, error: &str) -> std::io::Result<()> {
        let Some(mut marker) = SpawnMarker::read(location) else {
            return Ok(());
        };
        marker.error = Some(error.to_string());
        write_json(&location.file("spawn"), &marker)
    }

    /// Removes the marker (a daemon that listens).
    pub fn remove(location: &Location) {
        let _ = std::fs::remove_file(location.file("spawn"));
    }
}

/// One line of the daemon directory's `blocked` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedEntry {
    pub time_ms: u64,
    pub text: String,
}

/// The `blocked` file of `dir`, oldest first.
pub fn blocked_entries(dir: &Path) -> Vec<BlockedEntry> {
    let Ok(text) = std::fs::read_to_string(dir.join(ace_engine::blocked::FILE_NAME)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let (time, text) = line.split_once(' ')?;
            Some(BlockedEntry {
                time_ms: time.parse().ok()?,
                text: text.to_string(),
            })
        })
        .collect()
}

/// The files a daemon name may have in the directory.
pub const DAEMON_FILES: [&str; 8] = [
    "lock", "sock", "port", "json", "stop", "exit", "misses", "spawn",
];

/// Every daemon name with files in `dir`, sorted.
pub fn names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let (stem, extension) = file.rsplit_once('.')?;
            (DAEMON_FILES.contains(&extension)
                && !stem.is_empty()
                && stem.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| stem.to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// One daemon found in the directory.
#[derive(Debug, Clone)]
pub struct Listed {
    pub location: Location,
    pub status: Option<StatusFile>,
    pub live: bool,
    pub exit: Option<ExitRecord>,
    pub misses: Option<Misses>,
}

/// Every daemon in `dir` (which [`locate`] canonicalised), live or stale.
pub fn list(dir: &Path, carriers: Carriers) -> Vec<Listed> {
    names(dir)
        .into_iter()
        .map(|name| {
            let location = Location {
                dir: dir.to_path_buf(),
                name,
            };
            Listed {
                status: StatusFile::read(&location),
                live: is_live(&location, carriers),
                exit: ExitRecord::read(&location),
                misses: Misses::read(&location),
                location,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
