//! Root resolution and index location.

use crate::discovery::resolve_path;
use crate::errors::usage;
use ace_core::envelope::{CliError, ErrorCode};
use ace_core::text::{compare_code_points, js_trim};
use ace_store::in_use::{self, DeleteLock, InUse, lock_for_delete};
use serde_json::{Map, Value};

use std::path::{Path, PathBuf};

/// The environment the resolution reads, passed in so tests need no process state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub ace_root: Option<String>,
    pub ace_index_dir: Option<String>,
    pub xdg_cache_home: Option<String>,
    pub home: Option<String>,
    /// The variables that change Git's repository discovery ([`GIT_DISCOVERY_VARS`]) that are
    /// set, with their values. Any of them defers the walk to `git rev-parse`, which is given
    /// exactly these (not the process's own), so a daemon finds the root its client would.
    pub git_discovery: std::collections::BTreeMap<String, String>,
}

impl Env {
    /// `ACE_ROOT`, `ACE_INDEX_DIR`, `XDG_CACHE_HOME`, `HOME` and the discovery `GIT_*` variables
    /// from `vars`: what root resolution and the index location read. Cheap, unlike the rest of
    /// [`crate::commands::RunEnv::from_vars`], which reads the git configuration's ignore file.
    pub fn from_vars(vars: &crate::commands::EnvVars) -> Env {
        let var = |name: &str| vars.get(name).cloned();
        Env {
            ace_root: var("ACE_ROOT"),
            ace_index_dir: var("ACE_INDEX_DIR"),
            xdg_cache_home: var("XDG_CACHE_HOME"),
            home: var("HOME"),
            git_discovery: vars
                .iter()
                .filter(|(name, _)| has_git_discovery_var([name.as_str()]))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
        }
    }
}

/// Where the index lives for one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexLocation {
    pub root: PathBuf,
    pub db_path: PathBuf,
    /// `true` for `<root>/.ace/ace.db`.
    pub repo_local: bool,
    /// One line for stderr from preparing the location (a repo-local index that could not be
    /// moved into `.ace/`, or one left behind beside it).
    pub notice: Option<String>,
}

/// What a walk up to a `.git` entry could say about the enclosing work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitProbe {
    /// The work tree (the real path of the directory that holds `.git`).
    Found(PathBuf),
    /// No `.git` entry up to the filesystem root.
    NotRepository,
    /// Git itself could answer differently (a discovery `GIT_*` variable, other owner, device boundary,
    /// unreadable marker): ask `git rev-parse`.
    Unknown,
}

/// Same-process one-hour window after which `root.json` is rewritten.
const METADATA_REFRESH_MS: i64 = 3_600_000;

fn internal(error: &std::io::Error) -> CliError {
    CliError {
        code: ErrorCode::Internal,
        message: error.to_string(),
    }
}

/// `resolve(cwd, path)`: absolute, `.` and `..` folded (no symlinks resolved).
pub(crate) fn resolve_against(cwd: &Path, path: &str) -> PathBuf {
    resolve_path(&cwd.join(path))
}

/// `realpath` of the resolved root, or the resolved path when that fails (`canonicalRoot`).
pub fn canonical_root(root: &Path) -> PathBuf {
    let absolute = resolve_path(root);
    crate::platform::canonicalize(&absolute).unwrap_or(absolute)
}

/// The resolved path must exist and be a directory.
fn ensure_directory(path: &str, source: &str, cwd: &Path) -> Result<PathBuf, CliError> {
    let root = resolve_against(cwd, path);
    match std::fs::metadata(&root) {
        Err(_) => Err(usage(format!(
            "{source} does not exist: {}",
            root.display()
        ))),
        Ok(info) if !info.is_dir() => Err(usage(format!(
            "{source} is not a directory: {}",
            root.display()
        ))),
        Ok(_) => Ok(root),
    }
}

/// The variables that change which work tree `git rev-parse --show-toplevel` reports, so the
/// walk must defer to Git when one is set. Others (`GIT_EDITOR`, `GIT_PAGER`, ...) do not.
/// `GIT_CONFIG_PARAMETERS` and `GIT_CONFIG_COUNT` carry `-c` settings such as `core.worktree`.
pub const GIT_DISCOVERY_VARS: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// True when any of `names` (environment variable names) is in [`GIT_DISCOVERY_VARS`].
pub fn has_git_discovery_var<N: AsRef<std::ffi::OsStr>>(
    names: impl IntoIterator<Item = N>,
) -> bool {
    names.into_iter().any(|name| {
        GIT_DISCOVERY_VARS
            .iter()
            .any(|known| name.as_ref() == *known)
    })
}

/// The enclosing Git work tree, found by walking up to a `.git` entry.
pub fn find_git_work_tree(cwd: &Path, env: &Env) -> GitProbe {
    if !env.git_discovery.is_empty() {
        return GitProbe::Unknown;
    }
    let Ok(mut directory) = crate::platform::canonicalize(&resolve_path(cwd)) else {
        return GitProbe::Unknown;
    };
    let Ok(start) = std::fs::metadata(&directory) else {
        return GitProbe::Unknown;
    };
    let device = crate::platform::device_id(&start);
    loop {
        let marker = directory.join(".git");
        if let Ok(info) = std::fs::metadata(&marker) {
            let valid = if info.is_dir() {
                std::fs::metadata(marker.join("HEAD"))
                    .map(|head| head.is_file())
                    .unwrap_or(false)
            } else {
                std::fs::read(&marker)
                    .map(|bytes| bytes.starts_with(b"gitdir:"))
                    .unwrap_or(false)
            };
            if !valid || !crate::platform::owned_by_current_user(&info) {
                return GitProbe::Unknown;
            }
            return GitProbe::Found(directory);
        }
        let Some(parent) = directory.parent().map(Path::to_path_buf) else {
            return GitProbe::NotRepository;
        };
        match std::fs::metadata(&parent) {
            Ok(info) if crate::platform::device_id(&info) == device => directory = parent,
            _ => return GitProbe::Unknown,
        }
    }
}

/// The walk, then `git rev-parse --show-toplevel` when the walk cannot decide.
fn detect_git_root(cwd: &Path, env: &Env) -> Option<PathBuf> {
    match find_git_work_tree(cwd, env) {
        GitProbe::Found(root) => Some(root),
        GitProbe::NotRepository => None,
        GitProbe::Unknown => {
            let mut git = std::process::Command::new("git");
            git.args(["rev-parse", "--show-toplevel"]).current_dir(cwd);
            for name in GIT_DISCOVERY_VARS {
                match env.git_discovery.get(name) {
                    Some(value) => git.env(name, value),
                    None => git.env_remove(name),
                };
            }
            let output = git.output().ok()?;
            if !output.status.success() {
                return None;
            }
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let root = js_trim(&stdout);
            if root.is_empty() {
                None
            } else {
                Some(resolve_against(cwd, root))
            }
        }
    }
}

/// `--root`, then `ACE_ROOT`, then the Git work tree, then `cwd`; returns the canonical root.
/// Usage errors read like `--root does not exist: <abs>`.
pub fn resolve_root(cwd: &Path, env: &Env, root_arg: Option<&str>) -> Result<PathBuf, CliError> {
    if let Some(flag) = root_arg.filter(|value| !value.is_empty()) {
        return ensure_directory(flag, "--root", cwd).map(|root| canonical_root(&root));
    }
    if let Some(variable) = env.ace_root.as_deref().filter(|value| !value.is_empty()) {
        return ensure_directory(variable, "ACE_ROOT", cwd).map(|root| canonical_root(&root));
    }
    let root = detect_git_root(cwd, env).unwrap_or_else(|| resolve_path(cwd));
    Ok(canonical_root(&root))
}

/// The Rust index file in a per-root cache directory.
pub const INDEX_FILE_NAME: &str = "ace.db";
/// The directory at the root that holds every ace file in repo-local mode (the index as
/// [`INDEX_FILE_NAME`], models, the daemon directory). It ignores itself in git.
pub const REPO_LOCAL_DIR_NAME: &str = ".ace";
/// The repo-local index file of earlier builds, moved into [`REPO_LOCAL_DIR_NAME`] on first use.
pub const LEGACY_REPO_LOCAL_FILE_NAME: &str = ".ace.db";
/// The `index.db` file name that cache listing counts and cache directories are recognised by.
pub const NODE_INDEX_FILE_NAME: &str = "index.db";
/// Siblings SQLite and the writer lock keep beside an index file (the file itself is `""`): the
/// WAL, the shared-memory file, the lock file, the holder file the lock's holder names itself
/// in, the in-use mark a host holds while it has the index open, and the file it names itself in.
const INDEX_FILE_SUFFIXES: [&str; 7] = ["", "-wal", "-shm", "-lock", "-holder", "-open", "-host"];
/// The siblings that hold the index's data, which a cache listing's size counts: the file, the
/// WAL and the shared-memory file. The others only say who holds the index, and a host that
/// keeps it open (the daemon) leaves its name behind.
const INDEX_DATA_SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];

/// The directory that holds every per-root index directory.
///
/// A relative `XDG_CACHE_HOME` is ignored (XDG Base Directory spec).
pub fn cache_directory(cwd: &Path, env: &Env) -> PathBuf {
    if let Some(dir) = &env.ace_index_dir {
        return resolve_against(cwd, dir);
    }
    user_cache_directory(cwd, env).join("ace").join("indexes")
}

/// The user's cache directory (`<cache>`): `XDG_CACHE_HOME` when absolute, else `<home>/.cache`.
/// The index cache is `<cache>/ace/indexes`; the daemon directory is `<cache>/ace/daemon`.
pub fn user_cache_directory(cwd: &Path, env: &Env) -> PathBuf {
    let base = match env
        .xdg_cache_home
        .as_deref()
        .filter(|value| !value.is_empty())
        .filter(|value| Path::new(value).is_absolute())
    {
        Some(xdg) => PathBuf::from(xdg),
        None => {
            // `options.home ?? os.homedir()`: the request's HOME, else the process's HOME, else
            // the account's home directory from the password database.
            let home = env
                .home
                .clone()
                .or_else(password_database_home)
                .unwrap_or_else(|| "/".to_string());
            Path::new(&home).join(".cache")
        }
    };
    resolve_path(&cwd.join(base))
}

/// The current user's home directory from the account database (see
/// [`crate::platform::password_database_home`]).
pub fn password_database_home() -> Option<String> {
    crate::platform::password_database_home()
}

/// First 16 hex digits of the SHA-256 of the canonical root path.
pub fn root_key(root: &Path) -> String {
    let canonical = canonical_root(root);
    let digest = sha256::digest(canonical.to_string_lossy().as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `<base>/<root_key(root)>`: the per-user cache directory for `root` (whatever `.ace.json` says).
pub fn index_directory(root: &Path, cwd: &Path, env: &Env) -> PathBuf {
    cache_directory(cwd, env).join(root_key(root))
}

/// Computes where the index for `root` lives, touching nothing.
///
/// `.ace.json` missing, unreadable or invalid JSON means no setting (the macro loader reports bad
/// JSON); a present `indexDir` other than the string `"."` (including `null`) is a usage error.
/// Repo-local mode (`<root>/.ace/ace.db`) needs `indexDir: "."` and `ACE_INDEX_DIR` unset.
pub fn index_location(root: &Path, cwd: &Path, env: &Env) -> Result<IndexLocation, CliError> {
    let root = canonical_root(root);
    let config = std::fs::read(root.join(".ace.json"))
        .ok()
        .and_then(|bytes| serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok());
    let index_dir = config
        .as_ref()
        .and_then(|value| value.as_object())
        .and_then(|map| map.get("indexDir"));
    if let Some(value) = index_dir
        && value.as_str() != Some(".")
    {
        return Err(usage(
            ".ace.json: indexDir must be \".\" (repo-local mode)".to_string(),
        ));
    }
    let repo_local = env.ace_index_dir.is_none() && index_dir.is_some();
    if repo_local {
        return Ok(IndexLocation {
            db_path: root.join(REPO_LOCAL_DIR_NAME).join(INDEX_FILE_NAME),
            root,
            repo_local,
            notice: None,
        });
    }
    let directory = index_directory(&root, cwd, env);
    Ok(IndexLocation {
        db_path: directory.join(INDEX_FILE_NAME),
        root,
        repo_local,
        notice: None,
    })
}

/// Creates `<root>/.ace/` with its `.gitignore` (`*`, so git ignores the directory and the file
/// itself with no edit elsewhere). The `.gitignore` is restored when missing.
pub fn ensure_repo_local_dir(root: &Path) -> std::io::Result<PathBuf> {
    let directory = root.join(REPO_LOCAL_DIR_NAME);
    std::fs::create_dir_all(&directory)?;
    let ignore = directory.join(".gitignore");
    if std::fs::symlink_metadata(&ignore).is_err() {
        std::fs::write(
            &ignore, "*
",
        )?;
    }
    Ok(directory)
}

/// The files of the index at `db_path`: the file and the `-wal`, `-shm`, `-lock`, `-holder`,
/// `-open` and `-host` siblings.
pub fn index_files(db_path: &Path) -> Vec<PathBuf> {
    INDEX_FILE_SUFFIXES
        .iter()
        .map(|suffix| {
            let mut name = db_path.as_os_str().to_owned();
            name.push(suffix);
            PathBuf::from(name)
        })
        .collect()
}

/// Moves an earlier build's `<root>/.ace.db` to `<root>/.ace/ace.db`, keeping its vectors: under
/// the old writer lock, checkpoints the WAL into the file, renames it and removes the old
/// siblings. Returns the location to use and an optional line for stderr:
/// - nothing to move: `location` unchanged, no line;
/// - both files exist: the new one wins, the line names the leftover (`ace cache clear` removes
///   it);
/// - the move fails (an older build holds the file open on Windows): the old file is used for
///   this run and the line says so; the next run tries again.
pub fn migrate_repo_local(location: &IndexLocation) -> IndexLocation {
    let legacy = location.root.join(LEGACY_REPO_LOCAL_FILE_NAME);
    if !location.repo_local || std::fs::symlink_metadata(&legacy).is_err() {
        return location.clone();
    }
    let mut moved = location.clone();
    if std::fs::symlink_metadata(&location.db_path).is_ok() {
        moved.notice = Some(format!(
            "[ace] leftover index from an earlier ace: {} (this build uses {}); `ace cache clear` removes it.",
            legacy.display(),
            location.db_path.display()
        ));
        return moved;
    }
    match move_legacy_index(&legacy, &location.db_path) {
        Ok(()) => moved,
        Err(error) => {
            moved.db_path = legacy.clone();
            moved.notice = Some(format!(
                "[ace] could not move {} to {} ({error}); using it where it is, the next run tries again.",
                legacy.display(),
                location.db_path.display()
            ));
            moved
        }
    }
}

fn move_legacy_index(legacy: &Path, target: &Path) -> Result<(), String> {
    let store = ace_store::Store::open(legacy).map_err(|error| error.to_string())?;
    let lock = store
        .lock_writer(&mut |_: &ace_store::LockWaitReport| {})
        .map_err(|error| error.to_string())?;
    store.checkpoint().map_err(|error| error.to_string())?;
    // Windows cannot rename a file this process still has open.
    drop(store);
    std::fs::rename(legacy, target).map_err(|error| error.to_string())?;
    let old_files = index_files(legacy);
    for sibling in &old_files[1..3] {
        let _ = std::fs::remove_file(sibling);
    }
    drop(lock);
    for sibling in &old_files[3..] {
        let _ = std::fs::remove_file(sibling);
    }
    Ok(())
}

/// Repo-local mode: creates `<root>/.ace/` and moves an earlier build's index into it.
/// Otherwise: creates the index directory (recursively, mode 0700) and keeps `root.json`.
pub fn prepare_index_location(
    location: &IndexLocation,
    now_ms: i64,
) -> std::io::Result<IndexLocation> {
    if location.repo_local {
        ensure_repo_local_dir(&location.root)?;
        return Ok(migrate_repo_local(location));
    }
    let Some(directory) = location.db_path.parent() else {
        return Ok(location.clone());
    };
    crate::platform::create_private_dir(directory)?;
    touch_root_metadata(location, now_ms)?;
    Ok(location.clone())
}

/// [`index_location`] then [`prepare_index_location`]: what every command but `cache` does.
pub fn locate_index(root: &Path, cwd: &Path, env: &Env) -> Result<IndexLocation, CliError> {
    let location = index_location(root, cwd, env)?;
    prepare_index_location(&location, now_ms()).map_err(|e| internal(&e))
}

/// One per-root cache directory `cache list` shows (`CacheEntry`).
#[derive(Debug, Clone, PartialEq)]
pub struct CacheEntry {
    /// `<base>/<16 hex>`.
    pub directory: PathBuf,
    /// `root.json` as parsed, keys in file order.
    pub metadata: Map<String, Value>,
    pub root: String,
    pub created_at: String,
    pub last_used_at: String,
    /// `<directory>/ace.db`.
    pub index_path: PathBuf,
    /// Bytes of the `index.db` and `ace.db` files and their `-wal`, `-shm` and `-lock` siblings.
    pub size_bytes: u64,
    /// The `root` path exists (any file type, symlinks followed).
    pub root_exists: bool,
}

impl CacheEntry {
    /// `{...metadata, indexPath, sizeBytes, rootExists}`: every `root.json` key in file order,
    /// then the three computed fields (a `root.json` key with one of those names keeps its place
    /// and takes the computed value).
    pub fn to_json(&self) -> Value {
        let mut map = self.metadata.clone();
        map.insert(
            "indexPath".to_string(),
            Value::String(self.index_path.to_string_lossy().into_owned()),
        );
        map.insert("sizeBytes".to_string(), Value::from(self.size_bytes));
        map.insert("rootExists".to_string(), Value::Bool(self.root_exists));
        Value::Object(map)
    }
}

/// A base-directory entry ACE may own: itself (not following symlinks) a directory named by 16
/// lower-case hex digits.
fn is_cache_directory_entry(entry: &std::fs::DirEntry) -> bool {
    let name = entry.file_name();
    let Some(name) = name.to_str() else {
        return false;
    };
    name.len() == 16
        && name
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && entry.file_type().is_ok_and(|kind| kind.is_dir())
}

/// The base directory's entries, or none when it does not exist.
fn read_base(base: &Path) -> std::io::Result<Vec<std::fs::DirEntry>> {
    match std::fs::read_dir(base) {
        Ok(entries) => entries.collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Whether `path` exists: follows symlinks; a relative path is taken from `cwd`; `""` is false.
fn path_exists(cwd: &Path, path: &str) -> bool {
    !path.is_empty() && cwd.join(path).exists()
}

/// One cache directory's listing entry, or `None` when it is not a complete ACE cache directory
/// (no `root.json` with string `root`, `createdAt`, `lastUsedAt`, or neither index file).
fn cache_entry(directory: PathBuf, cwd: &Path) -> Option<CacheEntry> {
    let bytes = std::fs::read(directory.join("root.json")).ok()?;
    let Value::Object(metadata) =
        serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok()?
    else {
        return None;
    };
    let text = |key: &str| {
        metadata
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let (root, created_at, last_used_at) = (text("root")?, text("createdAt")?, text("lastUsedAt")?);
    let size = |name: String| {
        std::fs::metadata(directory.join(name))
            .ok()
            .map(|m| m.len())
    };
    let mut listed = false;
    let mut size_bytes = 0u64;
    for file in [NODE_INDEX_FILE_NAME, INDEX_FILE_NAME] {
        for suffix in INDEX_DATA_SUFFIXES {
            if let Some(bytes) = size(format!("{file}{suffix}")) {
                listed |= suffix.is_empty();
                size_bytes = size_bytes.saturating_add(bytes);
            }
        }
    }
    if !listed {
        return None;
    }
    Some(CacheEntry {
        index_path: directory.join(INDEX_FILE_NAME),
        root_exists: path_exists(cwd, &root),
        directory,
        metadata,
        root,
        created_at,
        last_used_at,
        size_bytes,
    })
}

/// Every complete ACE cache directory in `base`, sorted by `root` in code-point order, ties by
/// directory name. A missing base gives no entries; a base that cannot be read as a directory is an
/// error. `cwd` resolves relative `root` values for `rootExists`.
pub fn list_cached_indexes(base: &Path, cwd: &Path) -> std::io::Result<Vec<CacheEntry>> {
    let mut entries: Vec<CacheEntry> = read_base(base)?
        .iter()
        .filter(|entry| is_cache_directory_entry(entry))
        .filter_map(|entry| cache_entry(base.join(entry.file_name()), cwd))
        .collect();
    entries.sort_by(|a, b| {
        compare_code_points(&a.root, &b.root).then_with(|| a.directory.cmp(&b.directory))
    });
    Ok(entries)
}

/// Removes a directory recursively; a missing directory is not an error.
fn remove_directory(directory: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(directory) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The delete lock of every index in `db_paths`, in order (`None` where no lock file can exist).
/// When a host holds any of them, none is kept and the refusal comes back as an I/O error
/// ([`InUse::into_io`]): a deleting command deletes everything or nothing.
pub fn lock_indexes_for_delete(db_paths: &[PathBuf]) -> std::io::Result<Vec<Option<DeleteLock>>> {
    db_paths
        .iter()
        .map(|db_path| lock_for_delete(db_path).map_err(InUse::into_io))
        .collect()
}

/// Removes `directory` and everything in it under the delete lock of the index inside it: every
/// entry but the lock file first, then the lock file once it is unlocked, then the directory.
pub fn remove_locked_directory(directory: &Path, lock: Option<DeleteLock>) -> std::io::Result<()> {
    if let Some(lock) = &lock {
        let keep = lock.path().file_name();
        for entry in read_base(directory)? {
            if Some(entry.file_name().as_os_str()) == keep {
                continue;
            }
            let path = entry.path();
            let removed = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match removed {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    if let Some(lock) = lock {
        lock.remove();
    }
    remove_directory(directory)
}

/// Removes the files of the index at `db_path` ([`index_files`]) under its delete lock, the lock
/// file last; missing files are not an error.
pub fn remove_locked_index_files(db_path: &Path, lock: Option<DeleteLock>) -> std::io::Result<()> {
    let mark = in_use::mark_path(db_path);
    for file in index_files(db_path) {
        if file == mark {
            continue;
        }
        match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    match lock {
        Some(lock) => lock.remove(),
        None => {
            let _ = std::fs::remove_file(mark);
        }
    }
    Ok(())
}

/// Removes per-root cache directories, each with everything in it, after taking the delete lock
/// of every index among them (a host holding one refuses them all).
fn remove_index_directories(directories: &[PathBuf]) -> std::io::Result<()> {
    let db_paths: Vec<PathBuf> = directories
        .iter()
        .map(|directory| directory.join(INDEX_FILE_NAME))
        .collect();
    let locks = lock_indexes_for_delete(&db_paths)?;
    for (directory, lock) in directories.iter().zip(locks) {
        remove_locked_directory(directory, lock)?;
    }
    Ok(())
}

/// Removes each entry's directory with everything in it. Nothing is removed when a host holds
/// any of their indexes (the error is [`InUse::into_io`]); otherwise stops at the first failure,
/// and directories already removed stay removed.
pub fn remove_cached_indexes(entries: &[CacheEntry]) -> std::io::Result<()> {
    let directories: Vec<PathBuf> = entries
        .iter()
        .map(|entry| entry.directory.clone())
        .collect();
    remove_index_directories(&directories)
}

/// Removes every 16-lower-hex directory in `base` (complete or not) and
/// returns `<dir>/ace.db` for each, in code-point order. Symlinks and other names are left alone.
/// Nothing is removed when a host holds any of their indexes (as [`remove_cached_indexes`]).
///
/// A hex directory holding none of `root.json`, `ace.db` and `index.db` (any file
/// type, not following symlinks) is not identifiable as a cache directory and is left alone.
pub fn clear_all_cached_indexes(base: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut directories: Vec<PathBuf> = read_base(base)?
        .iter()
        .filter(|entry| is_cache_directory_entry(entry))
        .map(|entry| base.join(entry.file_name()))
        .filter(|directory| holds_cache_marker(directory))
        .collect();
    directories.sort();
    remove_index_directories(&directories)?;
    Ok(directories
        .iter()
        .map(|directory| directory.join(INDEX_FILE_NAME))
        .collect())
}

/// Whether `directory` holds (lstat) `root.json`, `ace.db` or `index.db`.
fn holds_cache_marker(directory: &Path) -> bool {
    ["root.json", INDEX_FILE_NAME, NODE_INDEX_FILE_NAME]
        .iter()
        .any(|name| std::fs::symlink_metadata(directory.join(name)).is_ok())
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Keeps `root.json`: written only when missing or unreadable, for another
/// root, or when `lastUsedAt` is an hour old or unparseable. Repo-local mode writes nothing.
///
/// When rewritten for another root (stored `root` absent or different), `createdAt` is `now` too.
pub fn touch_root_metadata(location: &IndexLocation, now_ms: i64) -> std::io::Result<()> {
    if location.repo_local {
        return Ok(());
    }
    let Some(directory) = location.db_path.parent() else {
        return Ok(());
    };
    let path = directory.join("root.json");
    let root = location.root.to_string_lossy().into_owned();
    let previous = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok());
    let previous_object = previous.as_ref().and_then(Value::as_object);
    let same_root = previous_object
        .and_then(|map| map.get("root"))
        .and_then(Value::as_str)
        == Some(root.as_str());
    if same_root
        && let Some(last_used) = previous_object
            .and_then(|map| map.get("lastUsedAt"))
            .and_then(Value::as_str)
            .and_then(parse_date_ms)
        && now_ms - last_used < METADATA_REFRESH_MS
    {
        return Ok(());
    }
    let timestamp = Value::String(iso_timestamp(now_ms));
    let mut previous_created = previous_object
        .and_then(|map| map.get("createdAt"))
        .filter(|value| !value.is_null());
    if !same_root && previous_created.is_some() {
        previous_created = None;
    }
    let created_at = previous_created
        .cloned()
        .unwrap_or_else(|| timestamp.clone());
    let mut body = Map::new();
    body.insert("root".to_string(), Value::String(root));
    body.insert("createdAt".to_string(), created_at);
    body.insert("lastUsedAt".to_string(), timestamp);
    let mut text =
        serde_json::to_string_pretty(&Value::Object(body)).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::write(path, text)
}

/// `ACE_THREADS`: a positive integer, else all cores.
pub fn worker_count(ace_threads: Option<&str>) -> usize {
    ace_threads
        .map(js_trim)
        .and_then(|text| text.parse::<usize>().ok())
        .filter(|count| *count > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1)
        })
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_shifted + 2) / 5 + 1;
    let month = if month_shifted < 10 {
        month_shifted + 3
    } else {
        month_shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `new Date(ms).toISOString()` for years 0000..=9999.
fn iso_timestamp(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let in_day = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1000 % 60,
        in_day % 1000
    )
}

/// `Date.parse` for the ISO forms this module writes (`YYYY-MM-DD`, optional time with `Z` or a
/// numeric offset). Anything else is `None` (JavaScript would give NaN or a local-time guess), which
/// makes the caller rewrite the file.
pub(crate) fn parse_date_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        if part.bytes().all(|byte| byte.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut ms = days_from_civil(year, month, day) * 86_400_000;
    if bytes.len() == 10 {
        return Some(ms);
    }
    if bytes[10] != b'T' || bytes.len() < 17 || bytes[13] != b':' {
        return None;
    }
    let (hour, minute) = (number(11, 13)?, number(14, 16)?);
    let mut index = 16;
    let mut second = 0;
    let mut millis = 0;
    if bytes.get(index) == Some(&b':') {
        second = number(index + 1, index + 3)?;
        index += 3;
        if bytes.get(index) == Some(&b'.') {
            let digits = text[index + 1..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            if digits == 0 {
                return None;
            }
            let fraction = &text[index + 1..index + 1 + digits];
            let leading = format!("{:0<3}", &fraction[..digits.min(3)]);
            millis = leading.parse::<i64>().ok()?;
            index += 1 + digits;
        }
    }
    if hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    ms += ((hour * 60 + minute) * 60 + second) * 1000 + millis;
    match &text[index..] {
        "Z" => Some(ms),
        zone if zone.len() == 6
            && (zone.starts_with('+') || zone.starts_with('-'))
            && &zone[3..4] == ":" =>
        {
            let hours = zone.get(1..3)?.parse::<i64>().ok()?;
            let minutes = zone.get(4..6)?.parse::<i64>().ok()?;
            let offset = (hours * 60 + minutes) * 60_000;
            Some(if zone.starts_with('+') {
                ms - offset
            } else {
                ms + offset
            })
        }
        _ => None,
    }
}

/// SHA-256 (FIPS 180-4) for the index directory name and the daemon's endpoint key, written
/// here so no dependency is needed.
pub mod sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (index, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[index] = u32::from_be_bytes(*chunk);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }

    /// The digest of `data`.
    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut state: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut padded = data.to_vec();
        padded.push(0x80);
        while padded.len() % 64 != 56 {
            padded.push(0);
        }
        padded.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
        for block in padded.as_chunks::<64>().0 {
            compress(&mut state, block);
        }
        let mut out = [0u8; 32];
        for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
            *chunk = word.to_be_bytes();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            hex(&sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let long = "a".repeat(1000);
        assert_eq!(
            hex(&sha256::digest(long.as_bytes())),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    #[test]
    fn home_comes_from_the_matching_passwd_line() {
        let passwd = "# comment\nroot:x:0:0:root:/root:/bin/bash\nu:x:1000:1000:U,,,:/home/u:/bin/sh\nempty:x:7:7::\nshort:x:8\n";
        assert_eq!(
            crate::platform::home_for_uid(passwd, "0"),
            Some("/root".to_string())
        );
        assert_eq!(
            crate::platform::home_for_uid(passwd, "1000"),
            Some("/home/u".to_string())
        );
        assert_eq!(crate::platform::home_for_uid(passwd, "7"), None);
        assert_eq!(crate::platform::home_for_uid(passwd, "8"), None);
        assert_eq!(crate::platform::home_for_uid(passwd, "42"), None);
        // The real database has an entry for the user running the tests (or none at all).
        if let Some(home) = password_database_home() {
            assert!(Path::new(&home).is_absolute(), "{home}");
        }
    }

    #[test]
    fn unset_home_falls_back_to_the_password_database() {
        let env = Env {
            home: None,
            ..Env::default()
        };
        let base = cache_directory(Path::new("/w"), &env);
        let expected = password_database_home().unwrap_or_else(|| "/".to_string());
        assert_eq!(
            base,
            resolve_path(&Path::new("/w").join(expected).join(".cache/ace/indexes"))
        );
    }

    #[test]
    fn iso_round_trip() {
        let ms = 1_794_314_096_789;
        let text = iso_timestamp(ms);
        assert_eq!(text, "2026-11-10T12:34:56.789Z");
        assert_eq!(parse_date_ms(&text), Some(ms));
        assert_eq!(parse_date_ms("2024-02-29"), Some(1_709_164_800_000));
        assert_eq!(
            parse_date_ms("2024-02-29T01:00:00+01:00"),
            Some(1_709_164_800_000)
        );
        assert_eq!(parse_date_ms("garbage"), None);
    }
}
