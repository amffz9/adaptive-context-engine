use super::*;
use crate::endpoint::StartSettings;
use crate::test_support::{Scratch, location_in};

fn origin(scratch: &Scratch) -> Origin {
    let source = scratch
        .path
        .join(format!("ace{}", std::env::consts::EXE_SUFFIX));
    if !source.exists() {
        std::fs::write(&source, b"the source executable").unwrap();
    }
    Origin {
        build: "1.0.0-21-7".to_string(),
        source,
        images: scratch.path.join("cache").join("ace").join("daemon-bin"),
    }
}

fn launch(scratch: &Scratch) -> Launch {
    Launch {
        location: location_in(&scratch.path.join("daemon")),
        origin: origin(scratch),
    }
}

fn marker(failures: u32, attempt_ms: u64, error: Option<&str>) -> SpawnMarker {
    SpawnMarker {
        failures,
        attempt_ms,
        error: error.map(str::to_string),
        pid: 1,
    }
}

/// An image that can never start, asked for a start 20 times over an hour: attempts at 0 s,
/// 30 s, 2.5 min, 10.5 min and 42.5 min.
#[test]
fn failed_starts_back_off_30_s_then_2_8_and_32_min_then_hourly() {
    let mut attempts = Vec::new();
    let mut last: Option<SpawnMarker> = None;
    // A command every 15 s for an hour.
    for tick in 0..=240u64 {
        let now = tick * 15_000;
        let due = last
            .as_ref()
            .is_none_or(|marker| now >= next_attempt_ms(marker));
        if due {
            attempts.push(now / 1000);
            let failures = last.as_ref().map_or(0, |marker| marker.failures) + 1;
            last = Some(marker(failures, now, Some("cannot execute")));
        }
    }
    assert_eq!(attempts, [0, 30, 150, 630, 2550]);
    assert_eq!(back_off(6), Duration::from_secs(3600));
    assert_eq!(back_off(0), Duration::from_secs(30));
}

#[test]
fn a_marker_without_an_error_is_under_way_for_a_few_seconds() {
    assert!(under_way(&marker(1, 10_000, None), 12_000));
    assert!(!under_way(&marker(1, 10_000, None), 16_000));
    assert!(!under_way(&marker(1, 10_000, Some("x")), 10_001));
}

#[test]
fn a_launch_survives_its_arguments() {
    let scratch = Scratch::new("launch-args");
    let launch = launch(&scratch);
    let args: Vec<String> = launch
        .args("spawn")
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args[..2], ["daemon", "spawn"]);
    assert_eq!(Launch::parse(&args[2..]).unwrap(), launch);
    assert!(Launch::parse(&args[2..4]).is_err());
    assert!(Launch::parse(&["--bogus".to_string()]).is_err());
}

/// The first placement copies; the next ones use the copy; leftovers of a dead trampoline go.
#[test]
fn the_image_is_copied_once_and_reused() {
    let scratch = Scratch::new("launch-image");
    let launch = launch(&scratch);
    std::fs::create_dir_all(&launch.location.dir).unwrap();
    let first = place_image(&launch.location, &launch.origin).unwrap();
    assert!(first.copied);
    assert_eq!(
        first.path,
        launch
            .origin
            .images
            .join(&launch.origin.build)
            .join(launch.origin.source.file_name().unwrap())
    );
    assert_eq!(
        std::fs::read(&first.path).unwrap(),
        b"the source executable"
    );
    let stale = first.path.with_file_name(format!(
        "{}.4242-0.tmp",
        launch.origin.source.file_name().unwrap().to_string_lossy()
    ));
    std::fs::write(&stale, b"half").unwrap();
    File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(120))
        .unwrap();
    let second = place_image(&launch.location, &launch.origin).unwrap();
    assert_eq!(second.path, first.path);
    assert!(!second.copied);
    assert!(!stale.exists(), "a stale copy is removed");
}

/// Eight trampolines placing the same image at once: one image, no temporary file left.
#[test]
fn concurrent_placements_leave_one_complete_image() {
    let scratch = Scratch::new("launch-race");
    let launch = launch(&scratch);
    std::fs::create_dir_all(&launch.location.dir).unwrap();
    let placed: Vec<Image> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| place_image(&launch.location, &launch.origin).unwrap()))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    assert!(placed.iter().all(|image| image.path == placed[0].path));
    let names: Vec<String> = std::fs::read_dir(placed[0].path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().all(|name| !name.ends_with(".tmp")),
        "{names:?}"
    );
}

/// The image directory cannot be created: the image goes under the daemon directory.
#[test]
fn an_unusable_image_directory_falls_back_to_the_daemon_directory() {
    let scratch = Scratch::new("launch-fallback");
    let mut launch = launch(&scratch);
    std::fs::create_dir_all(&launch.location.dir).unwrap();
    let blocker = scratch.path.join("not-a-directory");
    std::fs::write(&blocker, b"").unwrap();
    launch.origin.images = blocker.join("daemon-bin");
    let image = place_image(&launch.location, &launch.origin).unwrap();
    assert!(image.path.starts_with(launch.location.dir.join("bin")));
    // Neither usable: the error names both.
    std::fs::remove_dir_all(launch.location.dir.join("bin")).unwrap();
    std::fs::write(launch.location.dir.join("bin"), b"").unwrap();
    let error = place_image(&launch.location, &launch.origin).unwrap_err();
    assert!(
        error.contains("daemon-bin") && error.contains("bin"),
        "{error}"
    );
}

/// Another build's image directory goes once nobody holds it and nobody touched it for long; a
/// held or recently touched one stays.
#[test]
fn other_builds_images_go_when_unused() {
    let scratch = Scratch::new("launch-clean");
    let base = scratch.path.join("daemon-bin");
    let make = |build: &str, age: Duration| {
        let dir = base.join(build);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ace"), b"x").unwrap();
        let lock = File::create(dir.join(IMAGE_LOCK)).unwrap();
        lock.set_modified(SystemTime::now() - age).unwrap();
        lock
    };
    let _own = make("own", Duration::from_secs(7200));
    let _old = make("old", Duration::from_secs(7200));
    let _fresh = make("fresh", Duration::from_secs(5));
    let held = make("held", Duration::from_secs(7200));
    held.lock_shared().unwrap();
    assert_eq!(remove_other_images(&base, "own"), 1);
    assert!(!base.join("old").exists());
    for kept in ["own", "fresh", "held"] {
        assert!(base.join(kept).exists(), "{kept}");
    }
}

/// A status file left by a daemon killed soon after it started counts as one failed start, made
/// when it started, and only once; one that lived its idle time, or exited on purpose, does not.
#[test]
fn a_daemon_gone_without_an_exit_record_counts_once() {
    let scratch = Scratch::new("launch-dead");
    let location = location_in(&scratch.path.join("daemon"));
    let status = |started_ms: u64, failures: u32| StatusFile {
        pid: 4242,
        role: crate::DAEMON_ROLE.to_string(),
        build: "b".to_string(),
        source: PathBuf::from("ace"),
        socket: None,
        port: None,
        started_ms,
        settings: StartSettings {
            idle_ms: 600_000,
            gpu_idle_ms: 180_000,
            repo_idle_ms: 300_000,
            cache_mb: 1,
        },
        start_failures: failures,
    };
    let started = endpoint::now_ms() - 3_000;
    status(started, 1).write(&location).unwrap();
    let death = account_for_dead(&location).unwrap();
    assert_eq!((death.pid, death.failures), (4242, 2));
    let marker = SpawnMarker::read(&location).unwrap();
    assert_eq!((marker.failures, marker.attempt_ms), (2, started));
    assert!(marker.error.unwrap().contains("pid 4242"));
    assert!(!location.file("json").exists());
    assert_eq!(account_for_dead(&location), None, "counted once");

    SpawnMarker::remove(&location);
    status(endpoint::now_ms() - 700_000, 0)
        .write(&location)
        .unwrap();
    assert_eq!(account_for_dead(&location), None, "lived its idle time");
    status(started, 0).write(&location).unwrap();
    ExitRecord {
        pid: 4242,
        cause: "stop".into(),
        time_ms: endpoint::now_ms(),
    }
    .write(&location)
    .unwrap();
    assert_eq!(account_for_dead(&location), None, "exited on purpose");
    assert!(SpawnMarker::read(&location).is_none());
}

/// Where clients start daemons (Unix; Windows built with Rust 1.101 or newer).
#[cfg(any(unix, all(windows, ace_inherit_handles)))]
mod startable {
    use super::*;

    fn run_start(launch: &Launch) -> (Start, Vec<String>) {
        let mut said = Vec::new();
        let started = start(launch, &mut |line: &str| said.push(line.to_string()));
        (started, said)
    }

    /// In the back-off, an attempt under way, or a held lock: nothing is run and the marker is
    /// left as it was.
    #[test]
    fn nothing_runs_in_the_back_off_or_while_a_start_is_under_way() {
        let scratch = Scratch::new("launch-quiet");
        let launch = launch(&scratch);
        std::fs::create_dir_all(&launch.location.dir).unwrap();
        let now = endpoint::now_ms();
        marker(2, now - 60_000, Some("cannot execute"))
            .create(&launch.location)
            .unwrap();
        let (started, said) = run_start(&launch);
        let Start::NotStarted(NotStarted::BackingOff {
            failures, next_ms, ..
        }) = started
        else {
            panic!("{started:?}");
        };
        assert_eq!((failures, next_ms), (2, now - 60_000 + 120_000));
        assert!(said.is_empty());
        assert_eq!(SpawnMarker::read(&launch.location).unwrap().failures, 2);

        SpawnMarker::remove(&launch.location);
        marker(1, now, None).create(&launch.location).unwrap();
        assert_eq!(run_start(&launch).0, Start::UnderWay);

        let claim = endpoint::claim(&launch.location, Duration::ZERO)
            .unwrap()
            .unwrap();
        assert_eq!(run_start(&launch).0, Start::NotStarted(NotStarted::Live));
        drop(claim);
    }

    /// Past the back-off the next attempt is made and counted; a source that cannot run fails
    /// it at once with the error in the marker.
    #[test]
    fn an_attempt_past_the_back_off_is_counted_and_its_error_kept() {
        let scratch = Scratch::new("launch-retry");
        let mut launch = launch(&scratch);
        std::fs::create_dir_all(&launch.location.dir).unwrap();
        launch.origin.source = scratch.path.join("missing-ace");
        let now = endpoint::now_ms();
        marker(1, now - 31_000, Some("cannot execute"))
            .create(&launch.location)
            .unwrap();
        let (started, _) = run_start(&launch);
        assert!(
            matches!(&started, Start::NotStarted(NotStarted::Failed(error)) if error.contains("missing-ace")),
            "{started:?}"
        );
        let marker = SpawnMarker::read(&launch.location).unwrap();
        assert_eq!(marker.failures, 2);
        assert!(marker.attempt_ms >= now);
        assert!(marker.error.unwrap().contains("missing-ace"));
        // Now in the back-off of two failures.
        assert!(matches!(
            run_start(&launch).0,
            Start::NotStarted(NotStarted::BackingOff { failures: 2, .. })
        ));
    }

    /// The second death in a row of a daemon soon after its start is reported as blocked.
    #[test]
    fn daemons_that_keep_dying_are_reported_as_blocked() {
        let scratch = Scratch::new("launch-deaths");
        let launch = launch(&scratch);
        let location = &launch.location;
        std::fs::create_dir_all(&location.dir).unwrap();
        StatusFile {
            pid: 77,
            role: crate::DAEMON_ROLE.to_string(),
            build: "b".to_string(),
            source: PathBuf::from("ace"),
            socket: None,
            port: None,
            started_ms: endpoint::now_ms() - 1_000,
            settings: StartSettings {
                idle_ms: 600_000,
                gpu_idle_ms: 1,
                repo_idle_ms: 300_000,
                cache_mb: 1,
            },
            start_failures: 1,
        }
        .write(location)
        .unwrap();
        let (started, said) = run_start(&launch);
        assert!(
            matches!(
                started,
                Start::NotStarted(NotStarted::BackingOff { failures: 2, .. })
            ),
            "{started:?}"
        );
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("[ace] blocked: keeping a daemon alive"));
        assert!(said[0].contains("Daemons cannot outlive a command here"));
        assert_eq!(endpoint::blocked_entries(&location.dir).len(), 1);
    }
}
