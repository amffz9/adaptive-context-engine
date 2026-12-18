//! The server core running the front end's own body: what a job prints equals one-shot, each
//! request keeps its own environment, and the core's sharing (kept connections, kept matrix,
//! writer gate) never shows in the output.

use super::*;
use ace_daemon::{JobState, Registration, Request, Ticket, WaitsFor};
use std::fs::OpenOptions;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// A project root with two TypeScript files, inside a scratch directory removed on drop.
struct Fixture {
    base: PathBuf,
    root: PathBuf,
    vars: EnvVars,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "ace-core-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("root")).unwrap();
        let base = ace_engine::platform::canonicalize(&base).unwrap();
        let root = base.join("root");
        std::fs::write(
            root.join("a.ts"),
            "/** Opens the store. */\nexport function alpha(x: number) { return beta(x) + 1; }\n\
             export class Store {\n  open() { return alpha(1); }\n  decodeMatrix() { return 2; }\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("b.ts"),
            "import { alpha } from \"./a\";\nexport function beta(y: number) { return y * 2; }\n\
             // the vector matrix is decoded once\nexport const gamma = alpha(3);\n",
        )
        .unwrap();
        let vars: EnvVars = [
            (
                "ACE_INDEX_DIR",
                base.join("idx").to_string_lossy().into_owned(),
            ),
            ("ACE_EMBEDDER", "fake".to_string()),
            (
                "ACE_MODEL_CACHE",
                base.join("models").to_string_lossy().into_owned(),
            ),
            ("HOME", base.join("home").to_string_lossy().into_owned()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
        Fixture { base, root, vars }
    }

    fn root_text(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    /// `words` then `--root <root>`.
    fn argv(&self, words: &[&str]) -> Vec<String> {
        let mut argv: Vec<String> = words.iter().map(|word| word.to_string()).collect();
        argv.push("--root".into());
        argv.push(self.root_text());
        argv
    }

    fn one_shot(&self, argv: &[String]) -> Outcome {
        execute(argv, &self.base, &self.vars)
    }

    fn request(&self, argv: &[String]) -> Request {
        Request {
            argv: argv.to_vec(),
            cwd: self.base.clone(),
            vars: self.vars.clone(),
            on_stderr: None,
        }
    }

    /// The index file of this fixture's root.
    fn db_path(&self) -> PathBuf {
        let env = ace_engine::commands::RunEnv::from_vars(&self.base, &self.vars);
        let root =
            ace_engine::location::resolve_root(&self.base, &env.env, Some(&self.root_text()))
                .unwrap();
        ace_engine::location::locate_index(&root, &self.base, &env.env)
            .unwrap()
            .db_path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// `stdout` with the one timing a command prints (`stats --json`'s `cacheElapsedMs`) zeroed.
fn untimed(stdout: &str) -> String {
    const KEY: &str = "\"cacheElapsedMs\": ";
    let Some(start) = stdout.find(KEY).map(|at| at + KEY.len()) else {
        return stdout.to_string();
    };
    let digits = stdout[start..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    format!("{}0{}", &stdout[..start], &stdout[start + digits..])
}

fn core() -> Core {
    new_core(CoreSettings::default())
}

fn run(core: &Core, request: &Request) -> ace_daemon::Outcome {
    core.execute(request).expect("not busy")
}

/// Registers `request` as a new job.
fn new_job(core: &Core, request: &Request) -> Ticket {
    match core.register(request).expect("not busy") {
        Registration::New(ticket) => ticket,
        other => panic!("not a new job: {other:?}"),
    }
}

/// The other process holding the writer lock of `db_path` (a bulk build), as it names itself.
struct HeldLock {
    _file: std::fs::File,
}

fn hold_writer_lock(db_path: &Path) -> HeldLock {
    let mut lock = db_path.as_os_str().to_os_string();
    lock.push("-lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(PathBuf::from(lock))
        .unwrap();
    file.lock().unwrap();
    let mut holder = db_path.as_os_str().to_os_string();
    holder.push("-holder");
    std::fs::write(PathBuf::from(holder), "4242\nace reindex\n").unwrap();
    HeldLock { _file: file }
}

/// Polls `check` every 20 ms for up to 30 s.
fn eventually(what: &str, check: impl Fn() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Every lookup the MCP tools and the CLI offer, in text and JSON: the core's stdout and exit
/// code equal one-shot's, on the first job (new connection, matrix decoded, model loaded) and
/// on a repeat (kept connection, kept matrix, kept model).
#[test]
fn every_lookup_through_the_core_prints_what_one_shot_prints() {
    let fixture = Fixture::new("parity");
    let embedded = fixture.one_shot(&fixture.argv(&["embed", "--quiet"]));
    assert_eq!(embedded.code, 0, "{embedded:?}");
    let core = core();
    let lookups: &[&[&str]] = &[
        &["search", "alpha", "--quiet"],
        &["search", "Store::open", "--max", "1", "--quiet"],
        &["search", "nothing_here", "--quiet"],
        &["refs", "alpha", "--quiet"],
        &["refs", "alpha", "beta", "unused_name", "--quiet"],
        &["grep", "matrix", "--quiet"],
        &["grep", "ALPHA", "--ignore-case", "-C", "1", "--quiet"],
        &["inspect", "a.ts", "--quiet"],
        &[
            "inspect", "a.ts", "--level", "L2", "--symbol", "alpha", "--quiet",
        ],
        &["query", "decode the vector matrix", "--quiet"],
        &["query", "decode the vector matrix", "--no-embed", "--quiet"],
        &["query", "open the store", "--embed-only", "--quiet"],
        &["locate", "b.ts", "--quiet"],
        &["ls", "--quiet"],
        &["stats", "--quiet"],
        &["search", "alpha", "--max=", "--quiet"],
    ];
    for words in lookups {
        for json in [false, true] {
            let mut argv = fixture.argv(words);
            if json {
                argv.push("--json".into());
            }
            let expected = fixture.one_shot(&argv);
            for pass in ["first", "repeat"] {
                let got = run(&core, &fixture.request(&argv));
                assert_eq!(
                    (untimed(&got.stdout), got.code),
                    (untimed(&expected.stdout), expected.code),
                    "{pass} run of {argv:?}"
                );
            }
        }
    }
    let report = core.report();
    assert_eq!(report.model_loads, 1, "{report}");
    assert_eq!(report.repos.repos_opened, 1, "{report}");
    assert!(report.repos.matrix_reuses >= 1, "{report}");
}

/// Two requests in one core with different `ACE_INDEX_DIR`: each gets its own index and the
/// output its own one-shot run gives.
#[test]
fn each_request_keeps_its_own_index_directory() {
    let fixture = Fixture::new("envs");
    let core = core();
    let argv = fixture.argv(&["search", "alpha", "--json", "--quiet"]);
    let mut outputs = Vec::new();
    for name in ["idx-one", "idx-two"] {
        let mut request = fixture.request(&argv);
        let dir = fixture.base.join(name);
        request
            .vars
            .insert("ACE_INDEX_DIR".into(), dir.to_string_lossy().into_owned());
        let got = run(&core, &request);
        let mut vars = fixture.vars.clone();
        vars.insert("ACE_INDEX_DIR".into(), dir.to_string_lossy().into_owned());
        let expected = execute(&argv, &fixture.base, &vars);
        assert_eq!(got.stdout, expected.stdout);
        assert_eq!(got.code, 0);
        assert!(dir.is_dir(), "{name} was not created");
        outputs.push(got.stdout);
    }
    let mut opened: Vec<PathBuf> = core.repos().into_iter().map(|repo| repo.db_path).collect();
    opened.sort();
    assert_eq!(opened.len(), 2);
    assert!(opened[0].starts_with(fixture.base.join("idx-one")));
    assert!(opened[1].starts_with(fixture.base.join("idx-two")));
}

/// Many lookups at once on one repository, some needing the refresh's write: every one prints
/// what one-shot prints, and the pool never keeps more than its share of connections.
#[test]
fn concurrent_lookups_on_one_repository_agree_with_one_shot() {
    let fixture = Fixture::new("concurrent");
    let core = core();
    let argvs: Vec<Vec<String>> = [
        &["search", "alpha", "--quiet"][..],
        &["refs", "beta", "--quiet"],
        &["query", "open the store", "--quiet"],
        &["grep", "matrix", "--quiet"],
    ]
    .iter()
    .map(|words| fixture.argv(words))
    .collect();
    // The first wave starts on an unindexed root: the jobs race to build it.
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..12)
            .map(|i| {
                let (core, fixture, argv) = (&core, &fixture, &argvs[i % argvs.len()]);
                scope.spawn(move || (argv.clone(), run(core, &fixture.request(argv))))
            })
            .collect();
        for thread in threads {
            let (argv, got) = thread.join().unwrap();
            let expected = fixture.one_shot(&argv);
            assert_eq!(
                (got.stdout, got.code),
                (expected.stdout, expected.code),
                "{argv:?}"
            );
        }
    });
    let repos = core.repos();
    assert_eq!(repos.len(), 1);
    assert!(repos[0].idle <= ace_daemon::repos::POOLED);
    assert_eq!(repos[0].out, 0);
}

/// An edit between two lookups: the second refreshes inside the core (today's "indexed 1 files"
/// line) and finds the new symbol.
#[test]
fn a_lookup_after_an_edit_refreshes_and_sees_it() {
    let fixture = Fixture::new("edit");
    let core = core();
    let argv = fixture.argv(&["search", "freshlyAdded"]);
    let before = run(&core, &fixture.request(&argv));
    assert_ne!(before.code, 0, "{before:?}");
    std::fs::write(
        fixture.root.join("c.ts"),
        "export function freshlyAdded() { return 1; }\n",
    )
    .unwrap();
    let after = run(&core, &fixture.request(&argv));
    assert_eq!(after.code, 0, "{after:?}");
    assert!(after.stdout.contains("c.ts:1"), "{}", after.stdout);
    assert!(
        after.stderr.contains("[ace] indexed 1 files"),
        "{}",
        after.stderr
    );
    assert_eq!(after.stdout, fixture.one_shot(&argv).stdout);
}

/// A repository released after its idle time (its watch, connections and mark with it) is opened
/// anew by the next lookup, which sees an edit made while it was closed.
#[test]
fn an_edit_made_while_the_repository_was_released_is_seen_on_reopen() {
    let fixture = Fixture::new("released");
    let core = new_core(CoreSettings {
        watch: ace_daemon::watcher::WatchSettings {
            min_files: 1,
            ..Default::default()
        },
        ..CoreSettings::default()
    });
    let argv = fixture.argv(&["search", "freshlyAdded"]);
    let before = run(&core, &fixture.request(&argv));
    assert_ne!(before.code, 0, "{before:?}");
    assert_eq!(core.repos().len(), 1);
    let later = Instant::now() + Duration::from_secs(3600);
    assert_eq!(core.release_idle_repos(later), 1);
    assert!(core.repos().is_empty());

    std::fs::write(
        fixture.root.join("c.ts"),
        "export function freshlyAdded() { return 1; }\n",
    )
    .unwrap();
    let after = run(&core, &fixture.request(&argv));
    assert_eq!(after.code, 0, "{after:?}");
    assert!(after.stdout.contains("c.ts:1"), "{}", after.stdout);
    assert_eq!(after.stdout, fixture.one_shot(&argv).stdout);
    let stats = core.report().repos;
    assert_eq!((stats.idle_releases, stats.repos_opened), (1, 2));
}

/// Another process holds repository X's writer lock (a bulk build). A lookup on X that needs a
/// write waits visibly (job `waiting` on that process, today's wait line); a lookup on Y meanwhile
/// answers at once; when the lock is released X answers with the edit.
#[test]
fn a_bulk_build_elsewhere_stalls_only_its_own_repository() {
    let x = Fixture::new("bulk-x");
    let y = Fixture::new("bulk-y");
    let core = core();
    for fixture in [&x, &y] {
        let warm = run(
            &core,
            &fixture.request(&fixture.argv(&["stats", "--quiet"])),
        );
        assert_eq!(warm.code, 0, "{warm:?}");
    }
    let held = hold_writer_lock(&x.db_path());
    std::fs::write(
        x.root.join("c.ts"),
        "export function onlyInX() { return 1; }\n",
    )
    .unwrap();
    let argv = x.argv(&["search", "onlyInX"]);
    let request = x.request(&argv);
    let ticket = new_job(&core, &request);
    let job = &ticket.job;
    std::thread::scope(|scope| {
        let waiting = {
            let (core, ticket, request) = (&core, &ticket, &request);
            scope.spawn(move || core.run(ticket, request))
        };
        eventually("the lookup on X waits for the other process", || {
            job.state() == JobState::Waiting
                && job.info().waits_for
                    == Some(WaitsFor::Process {
                        pid: Some(4242),
                        command: Some("ace reindex".into()),
                    })
        });
        let started = Instant::now();
        let other = run(&core, &y.request(&y.argv(&["search", "alpha", "--quiet"])));
        assert_eq!(other.code, 0, "{other:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(job.state(), JobState::Waiting, "X still waits");
        drop(held);
        let answered = waiting.join().unwrap();
        assert_eq!(answered.code, 0, "{answered:?}");
        assert!(answered.stdout.contains("c.ts:1"), "{}", answered.stdout);
        assert!(
            answered.stderr.contains(
                "[ace] another ace process (pid 4242, ace reindex) is updating this index; \
                 waiting for it to finish"
            ),
            "{}",
            answered.stderr
        );
    });
}

/// Cancelling a job that waits for the writer lock ends it at once with one-shot's cancelled
/// error (exit 130), and the core keeps serving. Under `--quiet` the wait line is not printed,
/// as one-shot, but the request's listener (MCP progress) still gets it.
#[test]
fn cancelling_a_job_stops_it() {
    let fixture = Fixture::new("cancel");
    let core = core();
    assert_eq!(
        run(
            &core,
            &fixture.request(&fixture.argv(&["stats", "--quiet"]))
        )
        .code,
        0
    );
    let held = hold_writer_lock(&fixture.db_path());
    std::fs::write(fixture.root.join("c.ts"), "export const late = 1;\n").unwrap();
    let argv = fixture.argv(&["search", "late", "--quiet"]);
    let heard = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mut request = fixture.request(&argv);
    request.on_stderr = Some({
        let heard = Arc::clone(&heard);
        Arc::new(move |line: ace_daemon::JobLine<'_>| {
            heard.lock().unwrap().push(line.text.to_string())
        })
    });
    let ticket = new_job(&core, &request);
    let job = &ticket.job;
    std::thread::scope(|scope| {
        let running = {
            let (core, ticket, request) = (&core, &ticket, &request);
            scope.spawn(move || core.run(ticket, request))
        };
        eventually("the job waits", || job.state() == JobState::Waiting);
        let started = Instant::now();
        assert!(core.cancel(job.id));
        let outcome = running.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(outcome.code, 130, "{outcome:?}");
        assert_eq!(outcome.stderr, "", "--quiet prints no wait line");
        assert_eq!(job.state(), JobState::Cancelled);
    });
    assert_eq!(
        heard.lock().unwrap().first().map(String::as_str),
        Some(
            "[ace] another ace process (pid 4242, ace reindex) is updating this index; \
             waiting for it to finish"
        )
    );
    drop(held);
    let after = run(&core, &fixture.request(&argv));
    assert_eq!(after.code, 0, "{after:?}");
}

/// The kept matrix is reused while the generation is unchanged and decoded again after
/// `embed --force` on another connection; the hybrid answer always equals one-shot's.
#[test]
fn the_kept_matrix_follows_the_vector_generation() {
    let fixture = Fixture::new("matrix");
    assert_eq!(
        fixture.one_shot(&fixture.argv(&["embed", "--quiet"])).code,
        0
    );
    let core = core();
    let argv = fixture.argv(&["query", "decode the vector matrix", "--json", "--quiet"]);
    for _ in 0..3 {
        let got = run(&core, &fixture.request(&argv));
        assert_eq!(got.stdout, fixture.one_shot(&argv).stdout);
    }
    let stats = core.report().repos;
    assert_eq!((stats.matrix_decodes, stats.matrix_reuses), (1, 2));
    let forced = fixture.one_shot(&fixture.argv(&["embed", "--force", "--quiet"]));
    assert_eq!(forced.code, 0, "{forced:?}");
    let got = run(&core, &fixture.request(&argv));
    assert_eq!(got.stdout, fixture.one_shot(&argv).stdout);
    let stats = core.report().repos;
    assert_eq!((stats.matrix_decodes, stats.matrix_reuses), (2, 2));
}

/// With `ACE_DAEMON_CACHE_MB=0` nothing extra is kept: the matrix is decoded per query, and the
/// output is unchanged.
#[test]
fn a_zero_memory_total_keeps_no_matrix() {
    let fixture = Fixture::new("nocache");
    assert_eq!(
        fixture.one_shot(&fixture.argv(&["embed", "--quiet"])).code,
        0
    );
    let core = new_core(CoreSettings::from_vars(
        &[("ACE_DAEMON_CACHE_MB".to_string(), "0".to_string())]
            .into_iter()
            .collect(),
    ));
    let argv = fixture.argv(&["query", "open the store", "--quiet"]);
    for _ in 0..2 {
        assert_eq!(
            run(&core, &fixture.request(&argv)).stdout,
            fixture.one_shot(&argv).stdout
        );
    }
    let stats = core.report().repos;
    assert_eq!((stats.matrix_decodes, stats.matrix_reuses), (2, 0));
}

mod long;
mod worker;
