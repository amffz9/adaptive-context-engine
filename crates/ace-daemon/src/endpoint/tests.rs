//! Endpoint's rows: the key follows the build and the canonical directory, the directory is
//! found by the documented order and refused when unusable, a killed daemon is not live though
//! its socket file stays, and a repository's own daemon is reached by relative name however long
//! its path.

use super::*;
use crate::CoreSettings;
use crate::test_support::{Scratch, TCP, TestDaemon, UNIX, quick_settings};

fn vars(pairs: &[(&str, &Path)]) -> EnvVars {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string_lossy().into_owned()))
        .collect()
}

fn plain(dir: &Path) -> DaemonDirectory {
    DaemonDirectory {
        dir: dir.to_path_buf(),
        repo_local: false,
    }
}

/// An executable replaced by a rebuild has a new build id, and so a new key.
#[test]
fn a_rebuilt_executable_gets_a_new_key() {
    let scratch = Scratch::new("rebuild");
    let exe = scratch.path.join("ace.exe");
    std::fs::write(&exe, b"first build").unwrap();
    let first = build_id(&exe).unwrap();
    assert!(
        first.starts_with(&format!("{}-11-", env!("CARGO_PKG_VERSION"))),
        "{first}"
    );
    std::fs::write(&exe, b"the second build").unwrap();
    let second = build_id(&exe).unwrap();
    assert_ne!(first, second);
    let dir = plain(&scratch.path.join("d"));
    let one = locate(&dir, "h", &first).unwrap();
    let two = locate(&dir, "h", &second).unwrap();
    assert_ne!(one.name, two.name);
    assert_eq!(one.name.len(), 16);
    assert_eq!(locate(&dir, "h", &first).unwrap(), one, "stable");
    assert_ne!(
        locate(&dir, "other", &first).unwrap().name,
        one.name,
        "host"
    );
}

/// `C:\Users\X` and `c:\users\x`, or an 8.3 short name: one key.
#[cfg(windows)]
#[test]
fn spellings_of_one_directory_give_one_key() {
    let scratch = Scratch::new("Spelling-Long-Directory-Name");
    let dir = scratch.path.join("DaemonDir");
    std::fs::create_dir_all(&dir).unwrap();
    let key_of = |path: &Path| locate(&plain(path), "h", "b").unwrap().name;
    let lower = PathBuf::from(dir.to_string_lossy().to_lowercase());
    let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());
    assert_eq!(key_of(&dir), key_of(&lower));
    assert_eq!(key_of(&dir), key_of(&upper));
    // The 8.3 short name, where the volume has them.
    let short = std::process::Command::new("cmd")
        .args(["/c", "for %I in (.) do @echo %~sI"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let short = PathBuf::from(String::from_utf8_lossy(&short.stdout).trim());
    if short != dir && short.is_dir() {
        assert_eq!(key_of(&short), key_of(&dir), "{}", short.display());
    }
}

/// `ACE_DAEMON_DIR`; then a repo-local root's `.ace/daemon/` (8 hex digits); then
/// `<cache>/ace/daemon/`.
#[test]
fn the_daemon_directory_follows_the_documented_order() {
    let scratch = Scratch::new("order");
    let root = scratch.path.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let cache = scratch.path.join("cache");
    let base = vars(&[("XDG_CACHE_HOME", &cache), ("HOME", &scratch.path)]);
    let root_arg = root.to_str();
    assert_eq!(
        daemon_directory(&scratch.path, &base, root_arg),
        plain(&cache.join("ace").join("daemon"))
    );
    std::fs::write(root.join(".ace.json"), r#"{"indexDir": "."}"#).unwrap();
    let local = daemon_directory(&scratch.path, &base, root_arg);
    assert_eq!(
        local,
        DaemonDirectory {
            dir: root.join(".ace").join("daemon"),
            repo_local: true
        }
    );
    assert_eq!(locate(&local, "h", "b").unwrap().name.len(), 8);
    let mut chosen = base.clone();
    chosen.insert("ACE_DAEMON_DIR".into(), "mine".into());
    assert_eq!(
        daemon_directory(&scratch.path, &chosen, root_arg),
        plain(&scratch.path.join("mine"))
    );
}

/// A daemon directory that cannot be written is `Unusable`, and says which.
#[test]
fn an_unwritable_daemon_directory_is_unusable() {
    let scratch = Scratch::new("unwritable");
    let dir = scratch.path.join("ro");
    std::fs::create_dir_all(&dir).unwrap();
    let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o500);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(true);
    std::fs::set_permissions(&dir, permissions).unwrap();
    let result = locate(&plain(&dir), "h", "b");
    let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o700);
    }
    #[cfg(not(unix))]
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "restores the directory"
    )]
    permissions.set_readonly(false);
    std::fs::set_permissions(&dir, permissions).unwrap();
    match result {
        Err(error @ Unusable::NotWritable { .. }) => {
            assert!(
                error
                    .to_string()
                    .contains(&dir.to_string_lossy().into_owned())
            );
        }
        other => panic!("{other:?}"),
    }
    // A file where the directory should be cannot be created.
    std::fs::write(scratch.path.join("file"), b"x").unwrap();
    assert!(matches!(
        locate(&plain(&scratch.path.join("file").join("d")), "h", "b"),
        Err(Unusable::Missing { .. })
    ));
}

/// The daemon directory is created private to its owner.
#[cfg(unix)]
#[test]
fn a_new_daemon_directory_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("private");
    let location = locate(&plain(&scratch.path.join("a").join("b")), "h", "b").unwrap();
    let mode = std::fs::metadata(&location.dir)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

/// The lock is the proof of life: a second claim waits, then gives up; a released lock is free.
#[test]
fn one_claim_at_a_time() {
    let scratch = Scratch::new("claim");
    let location = locate(&plain(&scratch.path), "h", "b").unwrap();
    assert!(!lock_held(&location));
    let held = claim(&location, Duration::ZERO).unwrap().unwrap();
    assert!(lock_held(&location));
    let started = Instant::now();
    assert!(
        claim(&location, Duration::from_millis(300))
            .unwrap()
            .is_none()
    );
    assert!(started.elapsed() >= Duration::from_millis(300));
    drop(held);
    assert!(!lock_held(&location));
    assert!(claim(&location, Duration::ZERO).unwrap().is_some());
}

/// A daemon gone without cleaning up (its lock released by the OS, its files left): not live,
/// though its socket file still exists.
#[test]
fn a_daemon_gone_without_cleaning_up_is_not_live() {
    let scratch = Scratch::new("gone");
    let location = locate(&plain(&scratch.path), "h", "b").unwrap();
    let held = claim(&location, Duration::ZERO).unwrap().unwrap();
    let listener = transport::listen_unix(&location.dir, &location.file_name("sock")).unwrap();
    assert!(is_live(&location, Carriers::BOTH));
    drop(listener);
    drop(held);
    assert!(location.file("sock").exists());
    assert!(!is_live(&location, Carriers::BOTH));
    clear(&location);
    assert!(!location.file("sock").exists());
    assert!(
        location.file("lock").exists(),
        "the lock file is never removed"
    );
}

/// A repository whose root path is 300 bytes: its daemon's socket is inside
/// `<root>/.ace/daemon/` and is connected by relative name.
#[test]
fn a_daemon_in_a_deep_repository_is_reached_by_relative_name() {
    let scratch = Scratch::new("deep");
    let mut root = scratch.path.clone();
    while root.as_os_str().len() < 300 {
        root.push("a-long-directory-name-for-a-deep-root");
    }
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".ace.json"), r#"{"indexDir": "."}"#).unwrap();
    let directory = daemon_directory(&scratch.path, &EnvVars::new(), root.to_str());
    assert!(directory.repo_local);
    let location = locate(&directory, "h", "b").unwrap();
    assert!(location.dir.as_os_str().len() > 300);
    match transport::listen_unix(&location.dir, &location.file_name("sock")) {
        Ok(_listener) => {
            assert!(location.file("sock").exists());
            assert!(
                transport::connect_unix(&location.dir, &location.file_name("sock"), CONNECT_LIMIT)
                    .is_ok()
            );
        }
        // Windows refuses an `AF_UNIX` path over 260 characters unless long paths are enabled
        // (error 206); the daemon serves over loopback TCP there (next test).
        Err(error) if cfg!(windows) => assert_eq!(error.raw_os_error(), Some(206), "{error}"),
        Err(error) => panic!("{error}"),
    }
}

/// A whole daemon in that deep repository, reached over both carriers.
#[test]
fn a_whole_daemon_serves_from_a_deep_directory() {
    let scratch = Scratch::new("deep-daemon");
    let mut deep = scratch.path.clone();
    while deep.as_os_str().len() < 300 {
        deep.push("another-long-directory-name");
    }
    std::fs::create_dir_all(&deep).unwrap();
    let inner = Scratch { path: deep.clone() };
    let daemon = TestDaemon::start(
        &inner,
        quick_settings(Carriers::BOTH),
        CoreSettings::default(),
    );
    let unix = daemon.location.file("sock").exists();
    assert!(
        unix || cfg!(windows),
        "AF_UNIX serves from a deep directory"
    );
    let carriers: &[Carriers] = if unix { &[UNIX, TCP] } else { &[TCP] };
    for &carriers in carriers {
        let client = crate::test_support::Client::open(
            &daemon.location,
            carriers,
            crate::protocol::ClientRequest::Status,
        );
        assert!(matches!(
            client.frame(),
            crate::protocol::DaemonFrame::Report(crate::protocol::Report::Status(_))
        ));
    }
    drop(daemon);
}
