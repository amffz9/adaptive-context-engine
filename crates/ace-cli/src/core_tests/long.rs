//! Long and deleting commands in the server core: `embed` and `reindex` as jobs (joined,
//! refused, cancelled, detached, at most two bulk builds), the in-use mark that makes one-shot
//! deleting commands refuse, and `uninit` and `cache clear` through the core.

use super::*;
use ace_core::embedding::EmbedDtype;
use ace_daemon::Load;
use ace_embed::{EmbedError, Embedder, LoadRequest};
use serde_json::Value;

/// The fake embedder with each batch taking `delay`, so a test can act while `embed` runs.
struct Slow {
    inner: Box<dyn Embedder>,
    delay: Duration,
    batches: Arc<AtomicUsize>,
}

impl Embedder for Slow {
    fn model(&self) -> &str {
        self.inner.model()
    }
    fn dimension(&self) -> usize {
        self.inner.dimension()
    }
    fn max_chars(&self) -> usize {
        self.inner.max_chars()
    }
    fn dtype(&self) -> EmbedDtype {
        self.inner.dtype()
    }
    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        std::thread::sleep(self.delay);
        self.batches.fetch_add(1, Ordering::SeqCst);
        self.inner.embed_documents(texts)
    }
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        self.inner.embed_query(text)
    }
}

/// A core whose embedder takes `delay` per batch, and the count of batches embedded.
fn slow_core(delay: Duration) -> (Core, Arc<AtomicUsize>) {
    let batches = Arc::new(AtomicUsize::new(0));
    let load: Arc<Load> = {
        let batches = Arc::clone(&batches);
        Arc::new(move |request: &LoadRequest<'_>| {
            let inner = ace_embed::load(request)?;
            Ok(Box::new(Slow {
                inner,
                delay,
                batches: Arc::clone(&batches),
            }) as Box<dyn Embedder>)
        })
    };
    (core().with_loader(load), batches)
}

/// A fixture whose `embed` writes one vector per batch, each committed on its own.
fn one_per_batch(name: &str) -> Fixture {
    let mut fixture = Fixture::new(name);
    for key in ["ACE_EMBED_BATCH_SIZE", "ACE_EMBED_WRITE_BATCH_SIZE"] {
        fixture.vars.insert(key.to_string(), "1".to_string());
    }
    fixture
}

/// `stats --json`'s `vectors.embedded` and `vectors.total`, one-shot.
fn vectors(fixture: &Fixture) -> (u64, u64) {
    let stats = fixture.one_shot(&fixture.argv(&["stats", "--json", "--quiet"]));
    let value: Value = serde_json::from_str(&stats.stdout).unwrap();
    let field = |key: &str| value["data"]["vectors"][key].as_u64().unwrap();
    (field("embedded"), field("total"))
}

/// Listens to a request's stderr lines.
fn listen(request: &mut Request) -> Arc<std::sync::Mutex<Vec<String>>> {
    let heard = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    request.on_stderr = Some({
        let heard = Arc::clone(&heard);
        Arc::new(move |line: ace_daemon::JobLine<'_>| {
            heard.lock().unwrap().push(line.text.to_string())
        })
    });
    heard
}

/// `embed` and `reindex` run as jobs of the core: they print what one-shot prints (but the
/// timing), and the core then answers lookups from what they wrote.
#[test]
fn embed_and_reindex_run_as_jobs() {
    let fixture = Fixture::new("long-jobs");
    let core = core();
    let embedded = run(&core, &fixture.request(&fixture.argv(&["embed"])));
    assert_eq!(embedded.code, 0, "{embedded:?}");
    assert!(
        embedded
            .stdout
            .starts_with("Embedded 6 symbols (0 reused from cache) with fake"),
        "{}",
        embedded.stdout
    );
    assert_eq!(vectors(&fixture), (6, 6));
    let reindexed = run(&core, &fixture.request(&fixture.argv(&["reindex"])));
    assert_eq!(reindexed.code, 0, "{reindexed:?}");
    let argv = fixture.argv(&["query", "open the store", "--json", "--quiet"]);
    assert_eq!(
        untimed(&run(&core, &fixture.request(&argv)).stdout),
        untimed(&fixture.one_shot(&argv).stdout)
    );
    let kinds: Vec<&str> = core
        .jobs(true)
        .iter()
        .map(|job| job.kind.as_str())
        .collect();
    assert!(kinds.contains(&"long"), "{kinds:?}");
}

/// While `embed` runs, the same `embed` follows it to the same outcome (hearing its last
/// progress line at once); `embed --force` and `reindex` are refused with its job id.
#[test]
fn a_repeat_joins_and_another_long_command_is_refused() {
    let fixture = one_per_batch("long-join");
    let (core, batches) = slow_core(Duration::from_millis(150));
    let argv = fixture.argv(&["embed"]);
    let request = fixture.request(&argv);
    let ticket = new_job(&core, &request);
    std::thread::scope(|scope| {
        let first = {
            let (core, ticket, request) = (&core, &ticket, &request);
            scope.spawn(move || core.run(ticket, request))
        };
        eventually("embedding has begun", || {
            batches.load(Ordering::SeqCst) >= 1
        });
        let mut again = fixture.request(&argv);
        let heard = listen(&mut again);
        let joined = match core.register(&again).unwrap() {
            Registration::Joined(joined) => joined,
            other => panic!("not joined: {other:?}"),
        };
        assert_eq!(joined.job.id, ticket.job.id);
        assert!(!heard.lock().unwrap().is_empty(), "the last line replayed");
        for other in [
            fixture.argv(&["embed", "--force"]),
            fixture.argv(&["reindex"]),
        ] {
            let Registration::Refused(running) = core.register(&fixture.request(&other)).unwrap()
            else {
                panic!("{other:?} is not refused");
            };
            assert_eq!(running.id, ticket.job.id);
            assert_eq!(
                Core::refusal(&running).stderr,
                format!(
                    "[ace] error: ace embed is already running (job {})\n",
                    ticket.job.id
                )
            );
        }
        let followed = core.wait(&joined).expect("followed to the end");
        let ran = first.join().unwrap();
        assert_eq!(ran.code, 0, "{ran:?}");
        assert_eq!(followed, ran);
    });
    assert_eq!(vectors(&fixture), (6, 6));
    let after = run(
        &core,
        &fixture.request(&fixture.argv(&["embed", "--force"])),
    );
    assert_eq!(
        after.code, 0,
        "a long command runs again once the first has ended"
    );
}

/// Interrupting `embed` from its only client cancels it (exit 130); the batches it committed
/// stay, and the next `embed` resumes from them.
#[test]
fn cancelling_a_sole_client_embed_keeps_its_batches() {
    let fixture = one_per_batch("long-cancel");
    let (core, batches) = slow_core(Duration::from_millis(150));
    let request = fixture.request(&fixture.argv(&["embed"]));
    let ticket = new_job(&core, &request);
    let outcome = std::thread::scope(|scope| {
        let running = {
            let (core, ticket, request) = (&core, &ticket, &request);
            scope.spawn(move || core.run(ticket, request))
        };
        eventually("three batches embedded", || {
            batches.load(Ordering::SeqCst) >= 3
        });
        core.interrupt(&ticket);
        running.join().unwrap()
    });
    assert_eq!(outcome.code, 130, "{outcome:?}");
    assert_eq!(ticket.job.state(), JobState::Cancelled);
    let (embedded, total) = vectors(&fixture);
    assert!(embedded >= 2 && embedded < total, "{embedded} of {total}");
    let resumed = run(&core, &fixture.request(&fixture.argv(&["embed"])));
    assert_eq!(resumed.code, 0, "{resumed:?}");
    assert!(
        resumed
            .stdout
            .starts_with(&format!("Embedded {} symbols", total - embedded)),
        "{}",
        resumed.stdout
    );
}

/// A long command whose last client leaves runs on detached, and a later client joins it.
#[test]
fn a_long_command_left_by_its_client_runs_on_detached() {
    let fixture = one_per_batch("long-detach");
    let (core, batches) = slow_core(Duration::from_millis(100));
    let argv = fixture.argv(&["embed"]);
    let request = fixture.request(&argv);
    let ticket = new_job(&core, &request);
    std::thread::scope(|scope| {
        let running = {
            let (core, ticket, request) = (&core, &ticket, &request);
            scope.spawn(move || core.run(ticket, request))
        };
        eventually("embedding has begun", || {
            batches.load(Ordering::SeqCst) >= 1
        });
        core.leave(&ticket);
        let info = ticket.job.info();
        assert!(info.detached && info.clients == 0, "{info:?}");
        assert!(!ticket.job.token.is_cancelled());
        let Registration::Joined(joined) = core.register(&fixture.request(&argv)).unwrap() else {
            panic!("the detached job is not joined");
        };
        let followed = core.wait(&joined).expect("followed to the end");
        assert_eq!(followed.code, 0, "{followed:?}");
        assert_eq!(running.join().unwrap().code, 0);
    });
    assert_eq!(ticket.job.state(), JobState::Done);
    assert_eq!(vectors(&fixture), (6, 6));
}

/// Writes `count` small TypeScript files under `<root>/many/`.
fn add_files(fixture: &Fixture, count: usize) {
    let dir = fixture.root.join("many");
    std::fs::create_dir_all(&dir).unwrap();
    for n in 0..count {
        std::fs::write(
            dir.join(format!("f{n}.ts")),
            format!(
                "export function one{n}(x: number) {{ return x + {n}; }}\n\
                 export class Two{n} {{\n  three() {{ return one{n}(1); }}\n}}\n"
            ),
        )
        .unwrap();
    }
}

/// Three `reindex` jobs on three repositories: never more than two bulk builds at once, and
/// the third says whom it waits for.
#[test]
fn at_most_two_bulk_builds_run_at_once() {
    let fixtures: Vec<Fixture> = (0..3)
        .map(|n| {
            let fixture = Fixture::new(&format!("bulk-slots-{n}"));
            add_files(&fixture, 1500);
            fixture
        })
        .collect();
    let core = core();
    let requests: Vec<Request> = fixtures
        .iter()
        .map(|fixture| fixture.request(&fixture.argv(&["reindex"])))
        .collect();
    let tickets: Vec<Ticket> = requests
        .iter()
        .map(|request| new_job(&core, request))
        .collect();
    let (most, outcomes) = std::thread::scope(|scope| {
        let running: Vec<_> = tickets
            .iter()
            .zip(&requests)
            .map(|(ticket, request)| {
                let core = &core;
                scope.spawn(move || core.run(ticket, request))
            })
            .collect();
        let mut most = 0;
        while !running.iter().all(|handle| handle.is_finished()) {
            let building = tickets
                .iter()
                .filter(|ticket| ticket.job.holds_bulk_slot())
                .count();
            most = most.max(building);
            std::thread::sleep(Duration::from_millis(2));
        }
        let outcomes: Vec<ace_daemon::Outcome> = running
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        (most, outcomes)
    });
    for outcome in &outcomes {
        assert_eq!(outcome.code, 0, "{outcome:?}");
    }
    assert!(most <= 2, "{most} bulk builds at once");
    let waited = outcomes
        .iter()
        .filter(|outcome| outcome.stderr.contains("[ace] waiting for job "))
        .count();
    assert!(waited >= 1, "a third build waits visibly: {outcomes:?}");
}

/// A fixture in repo-local mode: the index lives in `<root>/.ace/`.
fn repo_local(name: &str) -> Fixture {
    let mut fixture = Fixture::new(name);
    fixture.vars.remove("ACE_INDEX_DIR");
    let xdg = fixture.base.join("xdg").to_string_lossy().into_owned();
    fixture.vars.insert("XDG_CACHE_HOME".to_string(), xdg);
    std::fs::write(fixture.root.join(".ace.json"), "{\"indexDir\": \".\"}\n").unwrap();
    fixture
}

/// The refusal of a one-shot deleting command while this process's core holds the index.
fn in_use_line(fixture: &Fixture) -> String {
    format!(
        "index in use by the ace daemon (ace mcp, pid {}): {}; nothing was deleted",
        std::process::id(),
        fixture.db_path().display()
    )
}

/// While the core holds an index, one-shot `cache clear` and `uninit` refuse, naming the host,
/// and delete nothing; `cache clear` through the core closes the index and removes it, and the
/// next lookup builds it again.
#[test]
fn one_shot_deleting_refuses_while_the_core_holds_the_index() {
    let fixture = Fixture::new("in-use");
    let core = core();
    let stats = fixture.argv(&["stats", "--quiet"]);
    assert_eq!(run(&core, &fixture.request(&stats)).code, 0);
    let db = fixture.db_path();
    for words in [&["cache", "clear"][..], &["uninit"][..]] {
        let refused = fixture.one_shot(&fixture.argv(words));
        assert_eq!(refused.code, 1, "{words:?}: {refused:?}");
        let text = format!("{}{}", refused.stdout, refused.stderr);
        assert!(text.contains(&in_use_line(&fixture)), "{words:?}: {text}");
        assert!(db.exists(), "{words:?} deleted nothing");
    }
    let cleared = run(&core, &fixture.request(&fixture.argv(&["cache", "clear"])));
    assert_eq!(cleared.code, 0, "{cleared:?}");
    assert!(!db.exists());
    assert!(core.repos().is_empty(), "{:?}", core.repos());
    assert_eq!(run(&core, &fixture.request(&stats)).code, 0);
    assert!(db.exists(), "rebuilt");
    drop(core);
    let cleared = fixture.one_shot(&fixture.argv(&["cache", "clear"]));
    assert_eq!(cleared.code, 0, "after the host ends: {cleared:?}");
    assert!(!db.exists());
}

/// `uninit` through the core closes the repository and removes its index directory.
#[test]
fn uninit_through_the_core_removes_the_index() {
    let fixture = Fixture::new("uninit");
    let core = core();
    assert_eq!(
        run(
            &core,
            &fixture.request(&fixture.argv(&["embed", "--quiet"]))
        )
        .code,
        0
    );
    let directory = fixture.db_path().parent().unwrap().to_path_buf();
    let removed = run(&core, &fixture.request(&fixture.argv(&["uninit"])));
    assert_eq!(removed.code, 0, "{removed:?}");
    assert_eq!(
        removed.stdout.trim_end(),
        format!("Removed {}.", directory.display())
    );
    assert!(!directory.exists());
    assert!(core.repos().is_empty());
    let again = run(&core, &fixture.request(&fixture.argv(&["uninit"])));
    assert_eq!(again.stdout.trim_end(), "No index to remove.");
}

/// In repo-local mode `uninit` through the core removes `<root>/.ace/`, after which the
/// repository's files can be deleted.
#[test]
fn uninit_removes_a_repo_local_index() {
    let fixture = repo_local("uninit-local");
    let core = core();
    assert_eq!(
        run(
            &core,
            &fixture.request(&fixture.argv(&["stats", "--quiet"]))
        )
        .code,
        0
    );
    let local = fixture.root.join(".ace");
    assert!(local.join("ace.db").exists());
    assert_eq!(fixture.db_path(), local.join("ace.db"));
    let removed = run(&core, &fixture.request(&fixture.argv(&["uninit"])));
    assert_eq!(removed.code, 0, "{removed:?}");
    assert!(!local.exists());
    std::fs::remove_dir_all(&fixture.root).expect("the repository can be deleted");
}

/// `uninit` refuses while `embed` runs on the index, naming the job; with `--force` it cancels
/// the embed and removes the index.
#[test]
fn uninit_refuses_a_running_embed_unless_forced() {
    let fixture = one_per_batch("uninit-embed");
    let (core, batches) = slow_core(Duration::from_millis(100));
    let request = fixture.request(&fixture.argv(&["embed"]));
    let ticket = new_job(&core, &request);
    std::thread::scope(|scope| {
        let running = {
            let (core, ticket, request) = (&core, &ticket, &request);
            scope.spawn(move || core.run(ticket, request))
        };
        eventually("embedding has begun", || {
            batches.load(Ordering::SeqCst) >= 1
        });
        let refused = run(&core, &fixture.request(&fixture.argv(&["uninit"])));
        assert_eq!(refused.code, 1, "{refused:?}");
        let text = format!("{}{}", refused.stdout, refused.stderr);
        assert!(
            text.contains(&format!(
                "ace embed is running on this index (job {}",
                ticket.job.id
            )) && text.contains("`ace uninit --force` cancels it"),
            "{text}"
        );
        assert!(fixture.db_path().exists());
        let forced = run(
            &core,
            &fixture.request(&fixture.argv(&["uninit", "--force"])),
        );
        assert_eq!(forced.code, 0, "{forced:?}");
        assert_eq!(running.join().unwrap().code, 130);
    });
    assert!(!fixture.db_path().exists());
}
