//! The server core with its embedding worker, this build's own `ace daemon worker`: outputs equal
//! one-shot, and an index stays deletable through the core while the worker lives (the worker,
//! started while the index was open, holds none of its files).

use super::*;
use ace_daemon::LinkEvent;
use ace_daemon::embed_link::process::ProcessWorker;
use std::sync::Mutex;

/// This build's `ace` binary: `target/<profile>/ace[.exe]`, in the nearest directory above this
/// test's own executable that holds one (Cargo builds it for the package's integration tests).
fn ace_binary() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let name = format!("ace{}", std::env::consts::EXE_SUFFIX);
    test.ancestors()
        .skip(1)
        .map(|dir| dir.join(&name))
        .find(|exe| exe.is_file())
        .unwrap_or_else(|| panic!("no ace binary above {}", test.display()))
}

/// A core whose models are in a worker process, and the worker's starts and ends.
fn worker_core() -> (Core, Arc<Mutex<Vec<LinkEvent>>>) {
    let events: Arc<Mutex<Vec<LinkEvent>>> = Arc::default();
    let record = Arc::clone(&events);
    let core = core().with_worker(
        Arc::new(ProcessWorker {
            exe: ace_binary(),
            on_stderr: Arc::new(|line: &str| eprintln!("{line}")),
        }),
        Some(Arc::new(move |event| record.lock().unwrap().push(event))),
    );
    (core, events)
}

fn started(events: &Mutex<Vec<LinkEvent>>) -> Option<u32> {
    events.lock().unwrap().iter().find_map(|event| match event {
        LinkEvent::Started { pid } => Some(*pid),
        LinkEvent::Ended { .. } => None,
    })
}

#[test]
fn an_index_is_deletable_through_the_core_while_the_worker_lives() {
    for words in [&["cache", "clear"][..], &["uninit"][..]] {
        let fixture = Fixture::new("worker-delete");
        assert_eq!(
            fixture.one_shot(&fixture.argv(&["embed", "--quiet"])).code,
            0
        );
        let (core, events) = worker_core();
        // The index is open when the worker starts.
        let search = fixture.argv(&["search", "alpha", "--quiet"]);
        assert_eq!(
            run(&core, &fixture.request(&search)).stdout,
            fixture.one_shot(&search).stdout
        );
        let query = fixture.argv(&["query", "open the store", "--quiet"]);
        let answered = run(&core, &fixture.request(&query));
        assert_eq!(answered, {
            let one_shot = fixture.one_shot(&query);
            ace_daemon::Outcome {
                stdout: one_shot.stdout,
                stderr: one_shot.stderr,
                code: one_shot.code,
            }
        });
        let begun = Instant::now();
        while started(&events).is_none() {
            assert!(begun.elapsed() < Duration::from_secs(30), "no worker");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(core.report().model_loads, 1);
        let directory = fixture.db_path().parent().unwrap().to_path_buf();
        assert!(directory.exists());
        let removed = run(&core, &fixture.request(&fixture.argv(words)));
        assert_eq!(removed.code, 0, "{words:?}: {removed:?}");
        assert!(!directory.exists(), "{words:?} removed the index");
        assert_eq!(
            events.lock().unwrap().len(),
            1,
            "the worker lives on: {:?}",
            events.lock().unwrap()
        );
        // The next hybrid query indexes afresh and is answered by the same worker.
        assert_eq!(
            fixture.one_shot(&fixture.argv(&["embed", "--quiet"])).code,
            0
        );
        assert_eq!(
            run(&core, &fixture.request(&query)).stdout,
            fixture.one_shot(&query).stdout
        );
        assert_eq!(events.lock().unwrap().len(), 1);
    }
}
