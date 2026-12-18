//! The Watcher rows of section 3 and its tests of section 12: an edit made just before a call is
//! always among the paths (the 1,000-run version with `ACE_TEST_WATCH_RUNS=1000`), and without
//! the barrier it is missed; each `Unknown` cause; overflow until a walk; nothing lost across
//! calls while writes go on.

use super::*;
use crate::test_support::Scratch;
use ace_engine::indexer::IndexSummary;
use notify::event::Flag;

/// A watched root (`src/` with a few files, a `.git` directory) and its index directory.
struct Fixture {
    _scratch: Scratch,
    root: PathBuf,
    watch: Watch,
    key: WalkKey,
}

fn settings() -> WatchSettings {
    WatchSettings {
        min_files: 1,
        // Generous: a loaded test machine must not turn a slow event into a failure.
        barrier_wait: Duration::from_secs(2),
        ..WatchSettings::default()
    }
}

fn fixture(name: &str, settings: WatchSettings) -> Fixture {
    let scratch = Scratch::new(name);
    let root = scratch.path.join("repo");
    std::fs::create_dir_all(root.join("src").join("sub")).unwrap();
    std::fs::create_dir_all(root.join(".git").join("info")).unwrap();
    std::fs::create_dir_all(scratch.path.join("index")).unwrap();
    for file in ["src/a.rs", "src/b.rs", "src/sub/c.rs"] {
        std::fs::write(root.join(file), "fn x() {}\n").unwrap();
    }
    let db_path = scratch.path.join("index").join("ace.db");
    let watch = Watch::start(&root, &db_path, settings).unwrap();
    Fixture {
        _scratch: scratch,
        root,
        watch,
        key: WalkKey::of(&IndexOptions::default()),
    }
}

impl Fixture {
    /// A call answered by a walk that committed.
    fn walk(&self) {
        let seen = self.watch.changed(&self.key);
        self.commit(&seen, true);
    }

    fn commit(&self, seen: &Seen, walked: bool) {
        self.commit_unreadable(seen, walked, 0);
    }

    /// A refresh that committed, with `unreadable` files it could not read.
    fn commit_unreadable(&self, seen: &Seen, walked: bool, unreadable: usize) {
        let refreshed = Refreshed {
            summary: IndexSummary::default(),
            walked,
            files: 10,
            unreadable,
        };
        self.watch.refreshed(seen, &refreshed, self.key.clone());
    }

    fn changed(&self) -> Changed {
        self.watch.changed(&self.key).changed
    }

    fn write(&self, relative: &str, text: &str) {
        std::fs::write(self.root.join(relative), text).unwrap();
    }
}

fn has_barrier() -> bool {
    BARRIER_PLACE != BarrierPlace::Nowhere
}

fn exactly(paths: &[&str]) -> Changed {
    Changed::Exactly(paths.iter().map(ToString::to_string).collect())
}

/// `ACE_TEST_WATCH_RUNS`, else `default`.
fn runs(default: usize) -> usize {
    ace_engine::commands::process_vars()
        .get("ACE_TEST_WATCH_RUNS")
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Row: watched, one file edited 1 ms ago: `Exactly([that file])`. Section 12: an edit made
/// immediately before the call is always seen.
#[test]
fn an_edit_made_just_before_the_call_is_always_seen() {
    let fixture = fixture("watch-edit", settings());
    fixture.walk();
    if !has_barrier() {
        assert_eq!(fixture.changed(), Changed::Unknown(Cause::NoBarrier));
        return;
    }
    assert_eq!(fixture.changed(), exactly(&[]));
    for run in 0..runs(100) {
        fixture.write("src/a.rs", &format!("fn edited_{run}() {{}}\n"));
        let seen = fixture.watch.changed(&fixture.key);
        assert_eq!(seen.changed, exactly(&["src/a.rs"]), "run {run}");
        fixture.commit(&seen, false);
    }
}

/// Section 12: removing the barrier makes the test above fail. Events held back, as a slow
/// delivery would: without the barrier the answer leaves the edit out; with it the answer is
/// `Unknown`, never a wrong `Exactly`.
#[test]
fn without_the_barrier_an_edit_made_just_before_the_call_is_missed() {
    let fixture = fixture(
        "watch-no-barrier",
        WatchSettings {
            barrier_wait: Duration::from_millis(200),
            ..settings()
        },
    );
    fixture.walk();
    let held = fixture.watch.intake.hold.lock().unwrap();
    fixture.write("src/a.rs", "fn edited() {}\n");
    let without = fixture.watch.changed_without_barrier(&fixture.key);
    assert_eq!(without.changed, exactly(&[]));
    let with = fixture.watch.changed(&fixture.key);
    assert!(
        matches!(
            with.changed,
            Changed::Unknown(Cause::BarrierMissed | Cause::NoBarrier)
        ),
        "{:?}",
        with.changed
    );
    drop(held);
    if has_barrier() {
        assert_eq!(fixture.changed(), exactly(&["src/a.rs"]));
    }
}

/// Row: a directory renamed: `Unknown`.
#[test]
fn a_directory_renamed_is_unknown() {
    let fixture = fixture("watch-rename-dir", settings());
    fixture.walk();
    std::fs::rename(fixture.root.join("src/sub"), fixture.root.join("src/moved")).unwrap();
    let changed = fixture.changed();
    assert!(
        matches!(
            changed,
            Changed::Unknown(Cause::Structure | Cause::NoBarrier)
        ),
        "{changed:?}"
    );
}

/// Row: no usable marker location: `Unknown`.
#[test]
fn no_usable_marker_location_is_unknown() {
    let nowhere = fixture(
        "watch-nowhere",
        WatchSettings {
            place: BarrierPlace::Nowhere,
            ..settings()
        },
    );
    nowhere.walk();
    assert_eq!(nowhere.changed(), Changed::Unknown(Cause::NoBarrier));

    // `.git` is a file (a worktree): no marker under it.
    let scratch = Scratch::new("watch-worktree");
    let root = scratch.path.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(".git"), "gitdir: elsewhere\n").unwrap();
    let watch = Watch::start(
        &root,
        &scratch.path.join("ace.db"),
        WatchSettings {
            place: BarrierPlace::GitDir,
            ..settings()
        },
    )
    .unwrap();
    assert_eq!(
        watch.changed(&nowhere.key).changed,
        Changed::Unknown(Cause::NoBarrier)
    );
}

/// Row: queue overflow reported: `Unknown` until one walk has run.
#[test]
fn an_overflow_is_unknown_until_a_walk_has_run() {
    let fixture = fixture("watch-overflow", settings());
    fixture.walk();
    fixture
        .watch
        .intake
        .take(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
    let seen = fixture.watch.changed(&fixture.key);
    assert_eq!(seen.changed, Changed::Unknown(Cause::Lapse));
    // A refresh that did not walk (it cannot have been told `Exactly`) clears nothing.
    fixture.commit(&seen, false);
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::Lapse));
    fixture.walk();
    if has_barrier() {
        assert_eq!(fixture.changed(), exactly(&[]));
    }
    // An error from the watch counts the same.
    fixture
        .watch
        .intake
        .take(Err(notify::Error::generic("lost")));
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::Lapse));
}

/// Row: a write lands between the marker and its event: included, or the next call includes it;
/// never lost.
#[test]
fn writes_during_calls_are_never_lost() {
    let fixture = fixture("watch-race", settings());
    fixture.walk();
    if !has_barrier() {
        return;
    }
    let root = fixture.root.clone();
    let count = runs(100).max(50);
    let writer = std::thread::spawn(move || {
        for index in 0..count {
            std::fs::write(root.join(format!("src/w{index}.rs")), "fn w() {}\n").unwrap();
        }
    });
    let mut seen_paths = BTreeSet::new();
    loop {
        let finished = writer.is_finished();
        let seen = fixture.watch.changed(&fixture.key);
        let Changed::Exactly(paths) = &seen.changed else {
            panic!("{:?}", seen.changed);
        };
        seen_paths.extend(paths.iter().cloned());
        fixture.commit(&seen, false);
        if finished {
            break;
        }
    }
    writer.join().unwrap();
    for index in 0..count {
        assert!(
            seen_paths.contains(&format!("src/w{index}.rs")),
            "lost w{index}"
        );
    }
}

/// Section 12: each `Unknown` cause.
#[test]
fn each_unknown_cause() {
    let fixture = fixture("watch-causes", settings());
    // An unavailable barrier takes precedence over NoWalk in a real request.
    assert_eq!(
        fixture.watch.changed_without_barrier(&fixture.key).changed,
        Changed::Unknown(Cause::NoWalk)
    );
    fixture.walk();
    if !has_barrier() {
        assert_eq!(fixture.changed(), Changed::Unknown(Cause::NoBarrier));
        return;
    }
    let other = WalkKey::of(&IndexOptions {
        no_gitignore: true,
        ..IndexOptions::default()
    });
    assert_eq!(
        fixture.watch.changed(&other).changed,
        Changed::Unknown(Cause::OtherSettings)
    );
    for (file, text) in [
        (".gitignore", "target/\n"),
        ("src/.gitignore", "x\n"),
        (".ace.json", "{}\n"),
        (".git/info/exclude", "y\n"),
    ] {
        fixture.write(file, text);
        assert_eq!(
            fixture.changed(),
            Changed::Unknown(Cause::Structure),
            "{file}"
        );
        fixture.walk();
        assert_eq!(fixture.changed(), exactly(&[]), "{file}");
    }
    std::fs::create_dir(fixture.root.join("src/new")).unwrap();
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::Structure));
    fixture.walk();
    // A file in the new directory is seen (Linux gave it a watch of its own).
    fixture.write("src/new/d.rs", "fn d() {}\n");
    assert_eq!(fixture.changed(), exactly(&["src/new/d.rs"]));
    fixture.walk();

    // Hidden and ignored places are not changes at all.
    std::fs::create_dir_all(fixture.root.join("target")).unwrap();
    fixture.walk();
    fixture.write("target/out.rs", "x");
    fixture.write(".hidden.rs", "x");
    fixture.write(".git/HEAD", "ref: refs/heads/main\n");
    assert_eq!(fixture.changed(), exactly(&[]));

    fixture.watch.wrote_outside();
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::WroteOutside));
    fixture.walk();

    for index in 0..=MAX_PATHS {
        let mut event = Event::new(EventKind::Remove(RemoveKind::File));
        event = event.add_path(fixture.root.join(format!("gone{index}.rs")));
        fixture.watch.intake.take(Ok(event));
    }
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::TooMany));
    fixture.walk();

    let stale = Fixture {
        watch: Watch::start(
            &fixture.root,
            &fixture._scratch.path.join("index").join("ace.db"),
            WatchSettings {
                max_age: Duration::ZERO,
                ..settings()
            },
        )
        .unwrap(),
        ..fixture
    };
    stale.walk();
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(stale.changed(), Changed::Unknown(Cause::Stale));

    let few = Fixture {
        watch: Watch::start(
            &stale.root,
            &stale._scratch.path.join("index").join("ace.db"),
            WatchSettings {
                min_files: 11,
                ..settings()
            },
        )
        .unwrap(),
        ..stale
    };
    few.walk();
    assert_eq!(few.changed(), Changed::Unknown(Cause::FewFiles));
}

/// A symbolic link to a file (its target can change unseen) stops the watch from vouching.
#[test]
fn a_link_to_a_file_is_unknown() {
    let fixture = fixture("watch-link", settings());
    fixture.walk();
    let target = fixture._scratch.path.join("outside.rs");
    std::fs::write(&target, "fn outside() {}\n").unwrap();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, fixture.root.join("src/link.rs"));
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&target, fixture.root.join("src/link.rs"));
    if linked.is_err() {
        // Windows without the privilege to make links.
        return;
    }
    let changed = fixture.changed();
    if has_barrier() {
        assert_eq!(changed, Changed::Unknown(Cause::Links));
    } else {
        // Without ordered events the link notification may still be in flight.
        // The caller must walk, and that scan must detect the link.
        assert!(matches!(
            changed,
            Changed::Unknown(Cause::NoBarrier | Cause::Links)
        ));
        assert!(scan(&fixture.root).links);
    }
}

/// The files a full walk lists under `root`.
fn walk_set(root: &Path) -> BTreeSet<String> {
    let ignore_files = ace_engine::discovery::IgnoreFiles::default();
    ace_engine::discovery::discover_for(root, Some(&ignore_files), None)
        .unwrap()
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok())
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// Gap: a `.gitignore` in a directory above the root is outside the watch. It applies when the
/// root is a folder of a larger work tree (no `.git` of its own: git's rule, the walk's too).
/// The walk's listing changes, so the answer is `Unknown` until one walk has run.
#[test]
fn an_ignore_file_above_the_root_is_unknown_until_a_walk() {
    let mut fixture = fixture("watch-above", settings());
    let outer = fixture.root.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(outer.join(".git")).unwrap();
    std::fs::remove_dir_all(fixture.root.join(".git")).unwrap();
    fixture.watch = Watch::start(
        &fixture.root,
        &fixture._scratch.path.join("index").join("ace.db"),
        settings(),
    )
    .unwrap();
    fixture.walk();
    if !has_barrier() || BARRIER_PLACE == BarrierPlace::GitDir {
        // Windows puts the marker under the root's own `.git`: without one it never vouches.
        assert!(matches!(fixture.changed(), Changed::Unknown(_)));
        return;
    }
    let above = outer.join(".gitignore");
    let before = walk_set(&fixture.root);
    assert_eq!(fixture.changed(), exactly(&[]));
    for text in ["a.rs\n", "a.rs\nb.rs\n", "a.rs\n"] {
        std::fs::write(&above, text).unwrap();
        assert_ne!(walk_set(&fixture.root), before, "the walk sees {text:?}");
        assert_eq!(fixture.changed(), Changed::Unknown(Cause::IgnoreFile));
        fixture.walk();
        assert_eq!(fixture.changed(), exactly(&[]));
    }
    std::fs::remove_file(&above).unwrap();
    assert_eq!(walk_set(&fixture.root), before);
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::IgnoreFile));
}

/// Gap: `.git/info` did not exist when the watch began (on Linux the folder then has no watch),
/// and is created later with an `exclude` file in it.
#[test]
fn an_exclude_file_in_a_folder_created_after_the_watch_began_is_unknown() {
    let mut fixture = fixture("watch-info", settings());
    let info = fixture.root.join(".git").join("info");
    std::fs::remove_dir_all(&info).unwrap();
    fixture.watch = Watch::start(
        &fixture.root,
        &fixture._scratch.path.join("index").join("ace.db"),
        settings(),
    )
    .unwrap();
    fixture.walk();
    if !has_barrier() {
        return;
    }
    let before = walk_set(&fixture.root);
    assert_eq!(fixture.changed(), exactly(&[]));
    std::fs::create_dir(&info).unwrap();
    std::fs::write(info.join("exclude"), "a.rs\n").unwrap();
    assert_ne!(
        walk_set(&fixture.root),
        before,
        "the walk sees the exclude file"
    );
    assert!(matches!(fixture.changed(), Changed::Unknown(_)));
    fixture.walk();
    assert_eq!(fixture.changed(), exactly(&[]));
    // Edited again after the walk, in the folder that had no watch at the start.
    std::fs::write(info.join("exclude"), "a.rs\nb.rs\n").unwrap();
    assert!(matches!(fixture.changed(), Changed::Unknown(_)));
}

/// Gap: a file unreadable at the last walk or refresh may become readable with no event the
/// watch asked for. The watcher does not vouch until a walk has read every file.
#[test]
fn a_file_unreadable_at_the_last_refresh_is_unknown_until_a_walk_reads_all() {
    let fixture = fixture("watch-unreadable", settings());
    fixture.walk();
    if !has_barrier() {
        return;
    }
    assert_eq!(fixture.changed(), exactly(&[]));
    // An incremental refresh that could not read a file it was told of.
    fixture.write("src/a.rs", "fn edited() {}\n");
    let seen = fixture.watch.changed(&fixture.key);
    assert_eq!(seen.changed, exactly(&["src/a.rs"]));
    fixture.commit_unreadable(&seen, false, 1);
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::Unreadable));
    // The walk it causes still finds one: the answer stays `Unknown`.
    let seen = fixture.watch.changed(&fixture.key);
    fixture.commit_unreadable(&seen, true, 1);
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::Unreadable));
    let seen = fixture.watch.changed(&fixture.key);
    fixture.commit_unreadable(&seen, true, 0);
    assert_eq!(fixture.changed(), exactly(&[]));
}

/// Two refreshes can commit out of order: a walk that began before the refresh that could not
/// read a file does not clear what that refresh found.
#[test]
fn a_walk_that_began_before_an_unreadable_refresh_does_not_clear_it() {
    let fixture = fixture("watch-unreadable-order", settings());
    fixture.walk();
    if !has_barrier() {
        return;
    }
    let walk = fixture.watch.changed(&fixture.key);
    fixture.write("src/a.rs", "fn edited() {}\n");
    let later = fixture.watch.changed(&fixture.key);
    fixture.commit_unreadable(&later, false, 1);
    fixture.commit_unreadable(&walk, true, 0);
    assert_eq!(fixture.changed(), Changed::Unknown(Cause::Unreadable));
    let seen = fixture.watch.changed(&fixture.key);
    fixture.commit_unreadable(&seen, true, 0);
    assert_eq!(fixture.changed(), exactly(&[]));
}

/// The same with a real refresh and a real unreadable file (Linux; not as root, which reads it).
#[cfg(target_os = "linux")]
#[test]
fn a_refresh_that_could_not_read_a_file_reports_it_to_the_watch() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = fixture("watch-unreadable-real", settings());
    let path = fixture.root.join("src").join("a.rs");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&path).is_ok() {
        return;
    }
    let mut store =
        ace_store::Store::open(&fixture._scratch.path.join("index").join("ace.db")).unwrap();
    let options = IndexOptions::default();
    let seen = fixture.watch.changed(&fixture.key);
    let refreshed = ace_engine::indexer::refresh_index(
        &fixture.root,
        &mut store,
        &mut ace_engine::indexer::NoHooks,
        &options,
        seen.changed.paths(),
    )
    .unwrap();
    assert_eq!(refreshed.unreadable, 1);
    fixture
        .watch
        .refreshed(&seen, &refreshed, fixture.key.clone());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(fixture.changed(), Changed::Unknown(_)));
    let seen = fixture.watch.changed(&fixture.key);
    let refreshed = ace_engine::indexer::refresh_index(
        &fixture.root,
        &mut store,
        &mut ace_engine::indexer::NoHooks,
        &options,
        seen.changed.paths(),
    )
    .unwrap();
    assert_eq!(refreshed.unreadable, 0);
}
