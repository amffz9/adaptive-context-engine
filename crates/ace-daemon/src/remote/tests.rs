//! Remote's rows: the switch, the request's variables, a served command with its stderr and
//! stdout in parts, a joined long command, interrupts, someone else's cancel, a long command
//! that rejoins its job once, and the misses it records.

use super::*;
use crate::protocol::DaemonFrame;
use crate::test_support::{Scratch, TestDaemon, UNIX, eventually, quick_settings};
use crate::transport::{self, Listener};
use crate::{CoreSettings, JobState};
use std::sync::mpsc;

fn vars(pairs: &[(&str, &str)]) -> EnvVars {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn settings(silence: Duration) -> Settings {
    Settings {
        silence,
        connect: Duration::from_secs(1),
        carriers: UNIX,
        start_wait: Duration::from_millis(500),
        origin: None,
    }
}

fn call(argv: &[&str]) -> Call {
    let long = matches!(argv.first(), Some(&("embed" | "reindex")));
    Call {
        argv: argv.iter().map(|word| word.to_string()).collect(),
        cwd: std::env::temp_dir(),
        env: EnvVars::new(),
        long,
        quiet: false,
        announced: false,
    }
}

/// [`run`] with a sink that collects stderr.
fn run_collecting(
    location: &Location,
    settings: &Settings,
    call: &Call,
    interrupts: &Interrupts,
) -> (Answer, String) {
    let mut stderr = String::new();
    let answer = run(location, settings, call, interrupts, &mut |text: &str| {
        stderr.push_str(text);
    });
    (answer, stderr)
}

#[test]
fn the_first_switch_that_applies_wins() {
    let scratch = Scratch::new("switch");
    let root = scratch.path.as_path();
    let on = |flag, pairs: &[(&str, &str)]| switched_on(flag, &vars(pairs), Some(root));
    assert!(!on(false, &[]), "off by default");
    assert!(on(false, &[("ACE_DAEMON", "1")]));
    assert!(!on(true, &[("ACE_DAEMON", "1")]), "--no-daemon first");
    assert!(!on(false, &[("ACE_NO_DAEMON", "1"), ("ACE_DAEMON", "1")]));
    assert!(on(false, &[("ACE_NO_DAEMON", "0"), ("ACE_DAEMON", "1")]));
    std::fs::write(root.join(".ace.json"), "{\"daemon\": true}").unwrap();
    assert!(on(false, &[]));
    assert!(
        !on(false, &[("ACE_DAEMON", "0")]),
        "the variable before the file"
    );
    std::fs::write(root.join(".ace.json"), "{\"daemon\": false}").unwrap();
    assert!(!on(false, &[]));
    assert!(on(false, &[("ACE_DAEMON", "1")]));
    assert!(!switched_on(false, &EnvVars::new(), None));
}

#[test]
fn a_request_carries_the_variables_a_command_reads() {
    let kept = request_vars(&vars(&[
        ("ACE_INDEX_DIR", "i"),
        ("ACE_EMBEDDER", "fake"),
        ("HOME", "h"),
        ("Path", "p"),
        ("XDG_CACHE_HOME", "x"),
        ("GIT_DIR", "g"),
        ("https_proxy", "proxy"),
        ("NO_PROXY", "local"),
        ("GIT_EDITOR", "true"),
        ("SECRET_TOKEN", "s"),
        ("LANG", "C"),
    ]));
    let names: Vec<&str> = kept.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "ACE_EMBEDDER",
            "ACE_INDEX_DIR",
            "GIT_DIR",
            "HOME",
            "NO_PROXY",
            "Path",
            "XDG_CACHE_HOME",
            "https_proxy"
        ]
    );
}

#[test]
fn a_served_command_relays_stderr_and_reassembles_stdout() {
    let scratch = Scratch::new("served");
    let daemon = TestDaemon::start(&scratch, quick_settings(UNIX), CoreSettings::default());
    let interrupts = Interrupts::default();
    let quick = settings(SILENCE);
    let (answer, stderr) = run_collecting(
        &daemon.location,
        &quick,
        &call(&["echo", "hi"]),
        &interrupts,
    );
    assert!(
        matches!(&answer, Answer::Outcome { stdout, code: 0, job: Some(_), .. } if stdout == "hi\n"),
        "{answer:?}"
    );
    assert_eq!(stderr, "said hi\n", "the announced line is not printed");
    let size = crate::protocol::STDOUT_PART + 10;
    let (answer, _) = run_collecting(
        &daemon.location,
        &quick,
        &call(&["big", &size.to_string()]),
        &interrupts,
    );
    let Answer::Outcome { stdout, .. } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(stdout.len(), size);
    assert!(Misses::read(&daemon.location).is_none(), "no miss recorded");
}

#[test]
fn a_joined_long_command_shows_the_latest_line_and_ends_with_the_job() {
    let scratch = Scratch::new("joined");
    let daemon = TestDaemon::start(&scratch, quick_settings(UNIX), CoreSettings::default());
    let argv = ["embed", "--steps", "30", "--step-ms", "50"];
    let first = {
        let location = daemon.location.clone();
        std::thread::spawn(move || {
            run_collecting(
                &location,
                &settings(SILENCE),
                &call(&argv),
                &Interrupts::default(),
            )
        })
    };
    let core = Arc::clone(&daemon.core);
    eventually("the embed runs", || {
        core.jobs(false)
            .first()
            .is_some_and(|job| job.progress.is_some())
    });
    let (second, stderr) = run_collecting(
        &daemon.location,
        &settings(SILENCE),
        &call(&argv),
        &Interrupts::default(),
    );
    let (first, _) = first.join().unwrap();
    assert_eq!(first, second, "both clients end with the same outcome");
    assert!(
        stderr.starts_with("Embedding "),
        "the latest line is shown first: {stderr:?}"
    );
    assert_eq!(
        core.report().served.len(),
        1,
        "one job: {:?}",
        core.report()
    );
}

#[test]
fn an_interrupt_cancels_a_long_command_whose_only_client_it_is() {
    let scratch = Scratch::new("interrupt-long");
    let daemon = TestDaemon::start(&scratch, quick_settings(UNIX), CoreSettings::default());
    let interrupts = Arc::new(Interrupts::default());
    assert_eq!(
        interrupts.interrupt(),
        Interruption::Exit,
        "between requests"
    );
    let client = {
        let (location, interrupts) = (daemon.location.clone(), Arc::clone(&interrupts));
        std::thread::spawn(move || {
            run_collecting(
                &location,
                &settings(SILENCE),
                &call(&["embed", "--hold"]),
                &interrupts,
            )
        })
    };
    let core = Arc::clone(&daemon.core);
    eventually("the embed is followed", || {
        core.jobs(false).first().is_some_and(|job| job.clients == 1)
    });
    // `follow` registers the stream just after `ok`: retry until the interrupt finds it.
    eventually("the interrupt sends cancel", || {
        interrupts.interrupt() == Interruption::Wait
    });
    let (answer, _) = client.join().unwrap();
    assert_eq!(answer, Answer::Interrupted);
    eventually("the job is cancelled", || core.jobs(false).is_empty());
    let finished = core.jobs(true);
    assert_eq!(finished[0].state, JobState::Cancelled);
}

#[test]
fn an_interrupt_ends_a_lookup_and_the_daemon_cancels_it() {
    let scratch = Scratch::new("interrupt-lookup");
    let daemon = TestDaemon::start(&scratch, quick_settings(UNIX), CoreSettings::default());
    let interrupts = Arc::new(Interrupts::default());
    let client = {
        let (location, interrupts) = (daemon.location.clone(), Arc::clone(&interrupts));
        std::thread::spawn(move || {
            run_collecting(
                &location,
                &settings(SILENCE),
                &call(&["search", "--hold"]),
                &interrupts,
            )
        })
    };
    let core = Arc::clone(&daemon.core);
    eventually("the lookup is followed", || {
        core.jobs(false).first().is_some_and(|job| job.clients == 1)
    });
    eventually("the interrupt closes the connection", || {
        matches!(*interrupts.state(), Following::Lookup(_)) && {
            interrupts.interrupt();
            true
        }
    });
    // The client process exits here; the thread's request just ends.
    let _ = client.join().unwrap();
    eventually("the lookup is cancelled", || core.jobs(false).is_empty());
}

/// `ace mcp`'s cancellation: one before the request is sent sends nothing; one while a lookup is
/// followed ends it `Interrupted` (no miss, nothing to run one-shot) and the daemon cancels it;
/// one for a long command whose only client it is cancels the job.
#[test]
fn a_cancel_from_a_client_that_stays_ends_the_request_and_records_no_miss() {
    let scratch = Scratch::new("cancel-stays");
    let daemon = TestDaemon::start(&scratch, quick_settings(UNIX), CoreSettings::default());
    let core = Arc::clone(&daemon.core);

    let early = Interrupts::default();
    early.cancel();
    let (answer, _) = run_collecting(
        &daemon.location,
        &settings(SILENCE),
        &call(&["search", "x"]),
        &early,
    );
    assert_eq!(answer, Answer::Interrupted);
    assert!(core.jobs(true).is_empty(), "nothing was sent");

    for (argv, kind) in [
        (["search", "--hold"], "lookup"),
        (["embed", "--hold"], "long"),
    ] {
        let interrupts = Arc::new(Interrupts::default());
        let client = {
            let (location, interrupts) = (daemon.location.clone(), Arc::clone(&interrupts));
            std::thread::spawn(move || {
                run_collecting(&location, &settings(SILENCE), &call(&argv), &interrupts)
            })
        };
        eventually("the job is followed", || {
            core.jobs(false).first().is_some_and(|job| job.clients == 1)
        });
        interrupts.cancel();
        let (answer, _) = client.join().unwrap();
        assert_eq!(answer, Answer::Interrupted, "{kind}");
        eventually("the job is cancelled", || core.jobs(false).is_empty());
    }
    let finished = core.jobs(true);
    assert!(
        finished.iter().all(|job| job.state == JobState::Cancelled),
        "{finished:?}"
    );
    assert_eq!(finished.len(), 2);
    assert!(Misses::read(&daemon.location).is_none(), "no miss recorded");
}

#[test]
fn a_job_cancelled_by_someone_else_is_cancelled_for_the_client() {
    let scratch = Scratch::new("cancelled");
    let daemon = TestDaemon::start(&scratch, quick_settings(UNIX), CoreSettings::default());
    let client = {
        let location = daemon.location.clone();
        std::thread::spawn(move || {
            run_collecting(
                &location,
                &settings(SILENCE),
                &call(&["search", "--hold"]),
                &Interrupts::default(),
            )
        })
    };
    let core = Arc::clone(&daemon.core);
    eventually("the lookup runs", || !core.jobs(false).is_empty());
    let id = core.jobs(false)[0].id;
    assert!(core.cancel(id));
    let (answer, _) = client.join().unwrap();
    assert!(
        matches!(&answer, Answer::Cancelled { job, .. } if *job == id),
        "{answer:?}"
    );
}

/// A daemon played by the test: each accepted connection is handed to `play` in turn.
fn fake_daemon(
    location: &Location,
    plays: Vec<Box<dyn FnOnce(Stream) + Send>>,
) -> std::thread::JoinHandle<Listener> {
    let listener = transport::listen_unix(&location.dir, &location.file_name("sock")).unwrap();
    std::thread::spawn(move || {
        for play in plays {
            let stream = listener.accept().unwrap();
            play(stream);
        }
        listener
    })
}

/// Reads the opening, answers `accepted`, reads `ok`.
fn accept(stream: &Stream, job: JobId, joined: bool) {
    let _: Opening = stream.receive(Some(SILENCE)).unwrap().unwrap();
    stream.send(&DaemonFrame::Accepted { job, joined }).unwrap();
    let ok: ClientFrame = stream.receive(Some(SILENCE)).unwrap().unwrap();
    assert_eq!(ok, ClientFrame::Ok);
}

#[test]
fn a_long_command_rejoins_its_job_once_when_its_daemon_goes_silent() {
    let scratch = Scratch::new("rejoin");
    let location = crate::test_support::location_in(&scratch.path.join("daemon"));
    let (silent_tx, silent_rx) = mpsc::channel::<()>();
    let fake = fake_daemon(
        &location,
        vec![
            Box::new(move |stream: Stream| {
                accept(&stream, 7, false);
                // Silent until the client has given up on this connection.
                let _ = stream.receive::<ClientFrame>(None);
                let _ = silent_tx.send(());
            }),
            Box::new(|stream: Stream| {
                accept(&stream, 7, true);
                stream
                    .send(&DaemonFrame::Stderr {
                        text: "Embedding 5/9\n".to_string(),
                    })
                    .unwrap();
                stream
                    .send(&DaemonFrame::Outcome {
                        stdout: "embedded\n".to_string(),
                        code: 0,
                        parts: 0,
                        hybrid: false,
                    })
                    .unwrap();
            }),
        ],
    );
    let started = Instant::now();
    let (answer, stderr) = run_collecting(
        &location,
        &settings(Duration::from_millis(300)),
        &call(&["embed"]),
        &Interrupts::default(),
    );
    assert_eq!(
        answer,
        Answer::Outcome {
            stdout: "embedded\n".to_string(),
            code: 0,
            job: Some(7),
            hybrid: false,
        }
    );
    assert_eq!(stderr, "Embedding 5/9\n");
    assert!(started.elapsed() < Duration::from_secs(5));
    silent_rx.recv().unwrap();
    drop(fake.join().unwrap());
    assert!(Misses::read(&location).is_none(), "rejoined: no miss");
}

#[test]
fn a_long_command_whose_daemon_is_gone_is_a_miss_after_one_rejoin() {
    let scratch = Scratch::new("gone");
    let location = crate::test_support::location_in(&scratch.path.join("daemon"));
    let fake = fake_daemon(
        &location,
        vec![Box::new(|stream: Stream| {
            accept(&stream, 3, false);
            stream.close();
        })],
    );
    // The listener goes away with the fake: the second connection finds no daemon.
    let fake = std::thread::spawn(move || drop(fake.join().unwrap()));
    let (answer, _) = run_collecting(
        &location,
        &settings(Duration::from_millis(300)),
        &call(&["embed"]),
        &Interrupts::default(),
    );
    fake.join().unwrap();
    let Answer::Miss(miss) = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(miss.kind(), "failed(internal)");
    assert!(miss.detail().contains("rejoining"), "{}", miss.detail());
    let misses = Misses::read(&location).unwrap();
    assert_eq!(misses.counts.get("failed(internal)"), Some(&1));
}

#[test]
fn a_lookup_misses_on_silence_and_on_failed_and_each_is_counted() {
    let scratch = Scratch::new("lookup-miss");
    let location = crate::test_support::location_in(&scratch.path.join("daemon"));
    let fake = fake_daemon(
        &location,
        vec![
            Box::new(|stream: Stream| {
                accept(&stream, 1, false);
                let _ = stream.receive::<ClientFrame>(None);
            }),
            Box::new(|stream: Stream| {
                let _: Opening = stream.receive(Some(SILENCE)).unwrap().unwrap();
                stream
                    .send(&DaemonFrame::Failed {
                        reason: Reason::Busy,
                        detail: "16 jobs are running".to_string(),
                    })
                    .unwrap();
            }),
        ],
    );
    let quick = settings(Duration::from_millis(300));
    let interrupts = Interrupts::default();
    let started = Instant::now();
    let (silent, _) = run_collecting(&location, &quick, &call(&["search", "x"]), &interrupts);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(
        matches!(&silent, Answer::Miss(Miss::TimedOut { .. })),
        "{silent:?}"
    );
    let (busy, _) = run_collecting(&location, &quick, &call(&["search", "x"]), &interrupts);
    assert_eq!(
        busy.describe(),
        "miss failed(busy): 16 jobs are running; ran without the daemon"
    );
    drop(fake.join().unwrap());
    let (unreachable, _) = run_collecting(&location, &quick, &call(&["search", "x"]), &interrupts);
    assert!(matches!(
        unreachable,
        Answer::Miss(Miss::Unreachable { .. })
    ));
    let misses = Misses::read(&location).unwrap();
    assert_eq!(
        misses.counts,
        [("failed(busy)", 1), ("timed-out", 1), ("unreachable", 1)]
            .into_iter()
            .map(|(kind, count)| (kind.to_string(), count))
            .collect()
    );
    assert_eq!(misses.last.unwrap().kind, "unreachable");
}
