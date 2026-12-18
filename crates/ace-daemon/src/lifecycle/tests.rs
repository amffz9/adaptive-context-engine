//! The daemon inside the test process with a front end that plays commands, driven by a
//! hand-written client over `AF_UNIX` and over loopback TCP: the socket adapter's frames, the
//! control commands, and the lifecycle's rows (singleton, stale files, stop, idle, replaced).

use super::*;
use crate::CoreSettings;
use crate::control::{self, Printed};
use crate::protocol::{
    CancelRequest, ClientFrame, ClientRequest, DaemonFrame, Opening, Reason, Report,
};
use crate::test_support::{
    Client, Scratch, TCP, TestDaemon, UNIX, eventually, location_in, quick_settings, stderr_of,
};
use std::time::Instant;

fn start(scratch: &Scratch) -> TestDaemon {
    TestDaemon::start(
        scratch,
        quick_settings(Carriers::BOTH),
        CoreSettings::default(),
    )
}

/// `--root <scratch>` and the rest of a played long command.
fn played<'a>(scratch: &'a Scratch, words: &[&'a str]) -> Vec<&'a str> {
    let root = scratch.path.to_str().unwrap();
    let mut argv = words.to_vec();
    argv.extend(["--root", root]);
    argv
}

/// Both carriers, each test once per carrier.
const CARRIERS: [Carriers; 2] = [UNIX, TCP];

#[test]
fn a_run_is_accepted_streams_its_stderr_and_ends_with_its_outcome() {
    let scratch = Scratch::new("run");
    let daemon = start(&scratch);
    for carriers in CARRIERS {
        let client = Client::run(&daemon.location, carriers, &["echo", "hi"], &scratch.path);
        let (_, joined) = client.accept();
        assert!(!joined);
        let frames = client.rest();
        assert_eq!(stderr_of(&frames), "said hi\n", "{frames:?}");
        // A line the command does not print is progress, not stderr.
        assert!(frames.iter().any(|frame| matches!(
            frame,
            DaemonFrame::Progress { done: None, text, .. } if text == "quiet hi"
        )));
        assert_eq!(
            frames.last(),
            Some(&DaemonFrame::Outcome {
                stdout: "hi\n".into(),
                code: 0,
                parts: 0,
                hybrid: false,
            })
        );
        // Nothing after the final frame: the daemon ends the connection.
        assert!(matches!(
            client
                .stream
                .receive::<DaemonFrame>(Some(Duration::from_secs(5))),
            Ok(None)
        ));
    }
}

#[test]
fn stdout_larger_than_a_frame_arrives_in_numbered_parts() {
    let scratch = Scratch::new("big");
    let daemon = start(&scratch);
    let size = crate::protocol::STDOUT_PART + 1000;
    let size_text = size.to_string();
    let client = Client::run(&daemon.location, UNIX, &["big", &size_text], &scratch.path);
    client.accept();
    let frames = client.rest();
    let mut stdout = String::new();
    for frame in &frames {
        match frame {
            DaemonFrame::Stdout { part, text } => {
                assert_eq!(*part as usize, usize::from(!stdout.is_empty()));
                stdout.push_str(text);
            }
            DaemonFrame::Outcome {
                stdout: last,
                code,
                parts,
                ..
            } => {
                assert_eq!((last.as_str(), *code, *parts), ("", 0, 2));
            }
            _ => {}
        }
    }
    assert_eq!(stdout.len(), size);
}

/// Over loopback TCP the opening must carry the token from `<name>.port`; one that does not is
/// dropped unanswered.
#[test]
fn a_loopback_connection_without_the_token_is_dropped() {
    let scratch = Scratch::new("token");
    let daemon = start(&scratch);
    let port = PortFile::read(&daemon.location).unwrap();
    for token in [None, Some("0123".to_string())] {
        let stream = transport::connect_tcp(port.port, Duration::from_secs(1)).unwrap();
        stream
            .send(&Opening {
                token,
                request: ClientRequest::Status,
            })
            .unwrap();
        let answer = stream.receive::<DaemonFrame>(Some(Duration::from_secs(5)));
        assert!(matches!(answer, Ok(None) | Err(_)), "{answer:?}");
    }
    let client = Client::open(&daemon.location, TCP, ClientRequest::Status);
    assert!(matches!(
        client.frame(),
        DaemonFrame::Report(Report::Status(_))
    ));
}

/// Transport: a connection that sends nothing after connecting delays no one else.
#[test]
fn a_silent_connection_does_not_delay_other_requests() {
    let scratch = Scratch::new("silent");
    let daemon = start(&scratch);
    for carriers in CARRIERS {
        let _silent =
            endpoint::connect(&daemon.location, carriers, Duration::from_secs(1)).unwrap();
        let started = Instant::now();
        let client = Client::open(&daemon.location, carriers, ClientRequest::Status);
        assert!(matches!(
            client.frame(),
            DaemonFrame::Report(Report::Status(_))
        ));
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "{:?}",
            started.elapsed()
        );
    }
}

#[test]
fn an_unreadable_opening_is_a_bad_request() {
    let scratch = Scratch::new("bad");
    let daemon = start(&scratch);
    let connect = || {
        endpoint::connect(&daemon.location, UNIX, Duration::from_secs(1))
            .unwrap()
            .stream
    };
    let garbage = connect();
    let mut bytes = 9u32.to_le_bytes().to_vec();
    bytes.extend_from_slice(b"not json!");
    garbage.send_bytes(&bytes).unwrap();
    let oversized = connect();
    oversized
        .send_bytes(&(17 * 1024 * 1024u32).to_le_bytes())
        .unwrap();
    for stream in [garbage, oversized] {
        match stream.receive::<DaemonFrame>(Some(Duration::from_secs(5))) {
            Ok(Some(DaemonFrame::Failed { reason, .. })) => assert_eq!(reason, Reason::BadRequest),
            other => panic!("{other:?}"),
        }
    }
}

/// Control: `jobs` shows an embed at 40% with its progress, detached once its client has gone;
/// `cancel` ends it.
#[test]
fn jobs_lists_a_detached_embed_at_40_percent_and_cancel_ends_it() {
    let scratch = Scratch::new("jobs");
    let daemon = start(&scratch);
    for carriers in CARRIERS {
        let target = daemon.target(carriers);
        let argv = played(
            &scratch,
            &[
                "embed",
                "--steps",
                "3600",
                "--total",
                "9000",
                "--step-ms",
                "0",
                "--hold",
            ],
        );
        let client = Client::run(&daemon.location, carriers, &argv, &scratch.path);
        let (job, _) = client.accept();
        // Read its 3600 progress lines: a client that stops reading is let go after 5 s.
        while !matches!(client.frame(), DaemonFrame::Stderr { text } if text.contains("3600/9000"))
        {
        }
        let core = Arc::clone(&daemon.core);
        eventually("the embed is at 3600/9000", || {
            core.job(job)
                .and_then(|job| job.progress())
                .is_some_and(|progress| progress.done == 3600)
        });
        let attached = control::jobs(&target, false, false);
        assert!(attached.stdout.contains(" 1 "), "{}", attached.stdout);
        drop(client);
        eventually("the embed is detached", || {
            core.job(job).is_some_and(|job| job.info().detached)
        });
        let listed = control::jobs(&target, false, false);
        assert_eq!(listed.code, 0);
        let row = listed.stdout.lines().nth(1).unwrap_or_default();
        let words: Vec<&str> = row.split_whitespace().collect();
        assert_eq!(
            &words[..6],
            [
                job.to_string().as_str(),
                "running",
                "3600/9000",
                "embedded",
                "detached",
                "ace"
            ],
            "{}",
            listed.stdout
        );
        assert!(row.contains("ace embed --steps 3600"), "{row}");
        let json: serde_json::Value =
            serde_json::from_str(&control::jobs(&target, false, true).stdout).unwrap();
        assert_eq!(json[0]["done"], 3600);
        assert_eq!(json[0]["total"], 9000);
        assert_eq!(json[0]["detached"], true);
        let cancelled = control::cancel(&target, CancelRequest::Job { job });
        assert_eq!(
            cancelled,
            Printed {
                stdout: format!("cancelled job {job}\n"),
                code: 0
            }
        );
        eventually("the embed has ended", || core.job(job).is_none());
        assert_eq!(control::jobs(&target, false, false).stdout, "no jobs\n");
        let missing = control::cancel(&target, CancelRequest::Job { job });
        assert_eq!(missing.stdout, format!("no running job {job}\n"));
        assert_eq!(missing.code, 1);
        let all = control::jobs(&target, true, false);
        assert!(all.stdout.contains("cancelled"), "{}", all.stdout);
    }
}

/// A followed job cancelled by `ace daemon cancel` ends with `cancelled` naming who did it.
#[test]
fn a_followed_job_cancelled_by_ace_daemon_cancel_gets_cancelled() {
    let scratch = Scratch::new("cancelled");
    let daemon = start(&scratch);
    for carriers in CARRIERS {
        let argv = played(&scratch, &["search", "--hold"]);
        let client = Client::run(&daemon.location, carriers, &argv, &scratch.path);
        let (job, _) = client.accept();
        let report = Client::open(
            &daemon.location,
            carriers,
            ClientRequest::Cancel(CancelRequest::Job { job }),
        )
        .frame();
        assert_eq!(
            report,
            DaemonFrame::Report(Report::Cancel {
                cancelled: vec![job],
                missing: vec![]
            })
        );
        assert_eq!(
            client.last(),
            DaemonFrame::Cancelled {
                job,
                by: "ace daemon cancel".into()
            }
        );
    }
}

/// An interrupt from one of two clients only detaches it; from the only client, it cancels.
#[test]
fn an_interrupt_cancels_only_from_the_only_client() {
    let scratch = Scratch::new("interrupt");
    let daemon = start(&scratch);
    let argv = played(&scratch, &["embed", "--hold"]);
    let first = Client::run(&daemon.location, UNIX, &argv, &scratch.path);
    let (job, _) = first.accept();
    let second = Client::run(&daemon.location, TCP, &argv, &scratch.path);
    assert_eq!(second.accept(), (job, true));
    second.send(ClientFrame::Cancel);
    let core = Arc::clone(&daemon.core);
    eventually("the second client left", || {
        core.job(job).is_some_and(|job| job.info().clients == 1)
    });
    assert_eq!(core.job(job).unwrap().state(), crate::JobState::Running);
    first.send(ClientFrame::Cancel);
    match first.last() {
        DaemonFrame::Outcome { code, .. } => assert_eq!(code, 130),
        other => panic!("{other:?}"),
    }
    eventually("the job has ended", || core.job(job).is_none());
}

/// A client that goes before its `ok` cancels its new job; one that goes from a lookup after it
/// cancels it too; a long command whose client goes runs on.
#[test]
fn a_client_that_goes_cancels_its_lookup_and_detaches_its_long_command() {
    let scratch = Scratch::new("gone");
    let daemon = start(&scratch);
    let core = Arc::clone(&daemon.core);
    let ended_as = |job: u64| {
        core.jobs(true)
            .into_iter()
            .find(|info| info.id == job)
            .map(|info| info.state)
    };
    let before_ok = Client::run(
        &daemon.location,
        UNIX,
        &played(&scratch, &["embed", "--hold"]),
        &scratch.path,
    );
    let job = match before_ok.frame() {
        DaemonFrame::Accepted { job, .. } => job,
        other => panic!("{other:?}"),
    };
    drop(before_ok);
    eventually("a job without its ok is cancelled", || {
        ended_as(job) == Some(crate::JobState::Cancelled)
    });
    let lookup = Client::run(
        &daemon.location,
        TCP,
        &played(&scratch, &["search", "--hold"]),
        &scratch.path,
    );
    let (job, _) = lookup.accept();
    drop(lookup);
    eventually("a lookup without its client is cancelled", || {
        ended_as(job) == Some(crate::JobState::Cancelled)
    });
    let long = Client::run(
        &daemon.location,
        UNIX,
        &played(&scratch, &["embed", "--steps", "30", "--step-ms", "20"]),
        &scratch.path,
    );
    let (job, _) = long.accept();
    drop(long);
    eventually("a detached long command runs to its end", || {
        ended_as(job) == Some(crate::JobState::Done)
    });
}

/// A joined client hears the job's latest line first; another long command on the repository is
/// refused with the running job's id; heartbeats bring progress.
#[test]
fn long_commands_join_are_refused_and_carry_progress() {
    let scratch = Scratch::new("join");
    let daemon = start(&scratch);
    let argv = played(&scratch, &["embed", "--steps", "40", "--step-ms", "25"]);
    let first = Client::run(&daemon.location, UNIX, &argv, &scratch.path);
    let (job, _) = first.accept();
    std::thread::sleep(Duration::from_millis(200));
    let joined = Client::run(&daemon.location, TCP, &argv, &scratch.path);
    assert_eq!(joined.accept(), (job, true));
    let refused = Client::run(
        &daemon.location,
        UNIX,
        &played(&scratch, &["embed", "--force"]),
        &scratch.path,
    );
    let frames = refused.rest();
    assert_eq!(
        stderr_of(&frames),
        format!("[ace] error: ace embed is already running (job {job})\n")
    );
    assert!(matches!(
        frames.last(),
        Some(DaemonFrame::Outcome { code: 1, .. })
    ));
    let heard = joined.rest();
    assert!(
        matches!(heard.first(), Some(DaemonFrame::Progress { done: None, text, .. }) if text.starts_with("Embedding")),
        "{heard:?}"
    );
    assert!(heard.iter().any(|frame| matches!(
        frame,
        DaemonFrame::Progress {
            done: Some(_),
            total: Some(40),
            ..
        }
    )));
    let mine = first.rest();
    assert!(matches!(
        mine.last(),
        Some(DaemonFrame::Outcome { code: 0, .. })
    ));
    assert!(matches!(
        heard.last(),
        Some(DaemonFrame::Outcome { code: 0, .. })
    ));
}

#[test]
fn a_full_daemon_answers_busy() {
    let scratch = Scratch::new("busy");
    let daemon = TestDaemon::start(
        &scratch,
        quick_settings(Carriers::BOTH),
        CoreSettings {
            max_jobs: 1,
            ..CoreSettings::default()
        },
    );
    let holding = Client::run(
        &daemon.location,
        UNIX,
        &played(&scratch, &["search", "--hold"]),
        &scratch.path,
    );
    holding.accept();
    let refused = Client::run(&daemon.location, TCP, &["echo", "x"], &scratch.path);
    assert!(matches!(
        refused.frame(),
        DaemonFrame::Failed {
            reason: Reason::Busy,
            ..
        }
    ));
    let status = control::status(&daemon.target(Carriers::BOTH), false);
    assert!(
        status.stdout.contains("failed: busy 1"),
        "{}",
        status.stdout
    );
}

/// Lifecycle: a second daemon for the name gives up after the claim wait; the first serves on.
#[test]
fn a_second_daemon_for_the_name_exits_after_two_seconds() {
    let scratch = Scratch::new("second");
    let daemon = start(&scratch);
    let started = Instant::now();
    let ended = run(
        &daemon.location,
        &Identity {
            build: crate::test_support::BUILD.into(),
            source: daemon.source.clone(),
        },
        Arc::new(Core::new(
            CoreSettings::default(),
            Arc::new(crate::test_support::Playback),
        )),
        &quick_settings(Carriers::BOTH),
        &|_| {},
    )
    .unwrap();
    assert_eq!(ended, RunEnd::AlreadyRunning);
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(endpoint::is_live(&daemon.location, Carriers::BOTH));
}

/// Lifecycle and Endpoint: a stale socket, status file, port file and stop file left by a crash
/// are replaced; the daemon keeps running.
#[test]
fn stale_files_from_a_crash_are_replaced() {
    let scratch = Scratch::new("stale");
    let location = location_in(&scratch.path.join("daemon"));
    drop(transport::listen_unix(&location.dir, &location.file_name("sock")).unwrap());
    assert!(location.file("sock").exists());
    std::fs::write(location.file("json"), "{ not json").unwrap();
    std::fs::write(location.file("port"), "1 nope\n").unwrap();
    endpoint::request_stop(&location, false).unwrap();
    std::thread::sleep(Duration::from_millis(30));
    let daemon = start(&scratch);
    assert!(!location.file("stop").exists());
    assert_eq!(StatusFile::read(&location).unwrap().pid, std::process::id());
    assert_ne!(PortFile::read(&location).unwrap().port, 1);
    std::thread::sleep(Duration::from_millis(300));
    for carriers in CARRIERS {
        let client = Client::open(&daemon.location, carriers, ClientRequest::Status);
        assert!(matches!(
            client.frame(),
            DaemonFrame::Report(Report::Status(_))
        ));
    }
}

/// Endpoint: a probe that holds the lock while the daemon claims does not leave no daemon.
#[test]
fn a_daemon_claiming_while_a_probe_holds_the_lock_ends_up_serving() {
    let scratch = Scratch::new("probe");
    let location = location_in(&scratch.path.join("daemon"));
    let probe = endpoint::claim(&location, Duration::ZERO).unwrap().unwrap();
    let mut daemon = TestDaemon::spawn(
        &scratch,
        quick_settings(Carriers::BOTH),
        CoreSettings::default(),
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        endpoint::is_live(&location, Carriers::BOTH),
        "the lock says live"
    );
    drop(probe);
    eventually("the daemon serves", || {
        StatusFile::read(&location).is_some() && endpoint::is_live(&location, Carriers::BOTH)
    });
    endpoint::request_stop(&location, false).unwrap();
    assert_eq!(
        daemon.join(),
        RunEnd::Exited(ExitCause::Stop { now: false })
    );
}

#[test]
fn no_job_and_no_connection_for_the_idle_time_ends_the_daemon() {
    let scratch = Scratch::new("idle");
    let mut daemon = TestDaemon::start(
        &scratch,
        DaemonSettings {
            idle: Duration::from_millis(400),
            ..quick_settings(Carriers::BOTH)
        },
        CoreSettings::default(),
    );
    let started = Instant::now();
    assert_eq!(daemon.join(), RunEnd::Exited(ExitCause::Idle));
    assert!(started.elapsed() < Duration::from_secs(5));
    let location = &daemon.location;
    assert_eq!(ExitRecord::read(location).unwrap().cause, "idle");
    for gone in ["sock", "port", "json"] {
        assert!(!location.file(gone).exists(), "{gone} removed");
    }
    assert!(!endpoint::is_live(location, Carriers::BOTH));
}

/// Lifecycle: a bulk build running when the source executable is replaced completes and answers;
/// then the daemon exits. Its client hears the heartbeat all along (a client that heard nothing
/// for the silence limit would give the build up and run it again one-shot).
#[test]
fn a_replaced_source_ends_the_daemon_after_its_bulk_build() {
    let scratch = Scratch::new("replaced");
    let mut daemon = start(&scratch);
    let client = Client::run(
        &daemon.location,
        UNIX,
        &played(&scratch, &["reindex", "--steps", "60", "--step-ms", "20"]),
        &scratch.path,
    );
    client.accept();
    std::fs::write(&daemon.source, b"a rebuilt executable, longer than before").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        endpoint::is_live(&daemon.location, Carriers::BOTH),
        "waits for the build"
    );
    let frames = client.rest();
    assert_eq!(
        frames.last(),
        Some(&DaemonFrame::Outcome {
            stdout: "reindex done\n".into(),
            code: 0,
            parts: 0,
            hybrid: false,
        })
    );
    // 1.2 s of build while draining, a heartbeat every 100 ms.
    let heartbeats = frames
        .iter()
        .filter(|frame| {
            matches!(
                frame,
                DaemonFrame::Alive | DaemonFrame::Progress { done: Some(_), .. }
            )
        })
        .count();
    assert!(heartbeats >= 5, "{heartbeats} heartbeats: {frames:?}");
    assert_eq!(daemon.join(), RunEnd::Exited(ExitCause::Replaced));
}

/// Control and Lifecycle: `stop` waits for a bulk build and names it, then the daemon exits;
/// meanwhile lookups are refused as draining. A later `stop --now` discards a build.
#[test]
fn stop_waits_for_a_bulk_build_and_stop_now_discards_it() {
    let scratch = Scratch::new("stop");
    for carriers in CARRIERS {
        let mut daemon = start(&scratch);
        let target = daemon.target(carriers);
        let build = Client::run(
            &daemon.location,
            carriers,
            &played(&scratch, &["reindex", "--steps", "100", "--step-ms", "20"]),
            &scratch.path,
        );
        let (job, _) = build.accept();
        let said = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let stopping = {
            let (target, said) = (target.clone(), Arc::clone(&said));
            std::thread::spawn(move || {
                control::stop(&target, false, &mut |line: &str| {
                    said.lock().unwrap().push(line.to_string());
                })
            })
        };
        let location = daemon.location.clone();
        eventually("the daemon drains: its carriers are closed", || {
            !location.file("sock").exists() && !location.file("port").exists()
        });
        assert!(endpoint::lock_held(&location), "waits for the build");
        let frames = build.rest();
        assert!(
            matches!(frames.last(), Some(DaemonFrame::Outcome { code: 0, .. })),
            "{frames:?}"
        );
        let stopped = stopping.join().unwrap();
        assert_eq!(stopped.stdout, "stopped 1 daemon\n");
        let said = said.lock().unwrap().join("\n");
        assert!(
            said.contains("to finish its bulk build: ace reindex")
                && said.contains(&format!("(job {job}"))
                && said.contains("\"ace daemon stop --now\" discards it"),
            "{said}"
        );
        assert_eq!(
            daemon.join(),
            RunEnd::Exited(ExitCause::Stop { now: false })
        );

        let mut daemon = start(&scratch);
        let target = daemon.target(carriers);
        let build = Client::run(
            &daemon.location,
            carriers,
            &played(&scratch, &["reindex", "--hold"]),
            &scratch.path,
        );
        let (job, _) = build.accept();
        endpoint::request_stop(&daemon.location, false).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(endpoint::lock_held(&daemon.location), "waits for the build");
        let started = Instant::now();
        let stopped = control::stop(&target, true, &mut |_| {});
        assert_eq!(stopped.stdout, "stopped 1 daemon\n");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            build.last(),
            DaemonFrame::Cancelled {
                job,
                by: "ace daemon stop".into()
            }
        );
        assert_eq!(
            daemon.join(),
            RunEnd::Exited(ExitCause::Stop { now: false })
        );
    }
}

/// A stop cancels lookups (their clients get `failed(draining)` and run them one-shot) and
/// `embed` (`cancelled`), and refuses new requests.
#[test]
fn a_stop_cancels_lookups_and_embeds() {
    let scratch = Scratch::new("drain");
    let mut daemon = start(&scratch);
    let lookup = Client::run(
        &daemon.location,
        UNIX,
        &played(&scratch, &["search", "--hold"]),
        &scratch.path,
    );
    lookup.accept();
    let embed = Client::run(
        &daemon.location,
        TCP,
        &played(&scratch, &["embed", "--hold"]),
        &scratch.path,
    );
    let (embed_job, _) = embed.accept();
    let stopped = control::stop(&daemon.target(Carriers::BOTH), false, &mut |_| {});
    assert_eq!(stopped.stdout, "stopped 1 daemon\n");
    assert!(matches!(
        lookup.last(),
        DaemonFrame::Failed {
            reason: Reason::Draining,
            ..
        }
    ));
    assert_eq!(
        embed.last(),
        DaemonFrame::Cancelled {
            job: embed_job,
            by: "ace daemon stop".into()
        }
    );
    assert_eq!(
        daemon.join(),
        RunEnd::Exited(ExitCause::Stop { now: false })
    );
    assert_eq!(
        control::status(&daemon.target(Carriers::BOTH), false)
            .stdout
            .lines()
            .next(),
        Some("no daemon running")
    );
}

/// The TCP carrier alone: a daemon that offers only loopback, reached by a client that tries
/// `AF_UNIX` first and falls back.
#[test]
fn a_client_falls_back_to_tcp_when_there_is_no_socket() {
    let scratch = Scratch::new("tcp-only");
    let daemon = TestDaemon::start(&scratch, quick_settings(TCP), CoreSettings::default());
    assert!(!daemon.location.file("sock").exists());
    let client = Client::run(
        &daemon.location,
        Carriers::BOTH,
        &["echo", "over tcp"],
        &scratch.path,
    );
    assert_eq!(client.stream.carrier(), transport::Carrier::Tcp);
    client.accept();
    assert!(matches!(
        client.last(),
        DaemonFrame::Outcome { code: 0, .. }
    ));
    let status = control::status(&daemon.target(Carriers::BOTH), false);
    assert!(
        status.stdout.contains("carriers: tcp 127.0.0.1:"),
        "{}",
        status.stdout
    );
}

#[test]
fn status_shows_the_live_daemon_and_clears_stale_ones() {
    let scratch = Scratch::new("status");
    let daemon = start(&scratch);
    let stale = daemon.location.sibling("00000000deadbeef");
    std::fs::write(stale.file("json"), "{}").unwrap();
    ExitRecord {
        pid: 1,
        cause: "idle".into(),
        time_ms: endpoint::now_ms(),
    }
    .write(&stale)
    .unwrap();
    let client = Client::run(&daemon.location, UNIX, &["echo", "x"], &scratch.path);
    client.accept();
    client.rest();
    let status = control::status(&daemon.target(Carriers::BOTH), false);
    assert!(
        status
            .stdout
            .contains("daemon 00000000deadbeef: not running (another build), exited (idle)"),
        "{}",
        status.stdout
    );
    assert!(
        status.stdout.contains(&format!(
            "daemon {}: live (this build), ace daemon, pid {}",
            daemon.location.name,
            std::process::id()
        )),
        "{}",
        status.stdout
    );
    assert!(
        status.stdout.contains("served: other done 1"),
        "{}",
        status.stdout
    );
    assert!(!stale.file("json").exists() && !stale.file("exit").exists());
    let json: serde_json::Value =
        serde_json::from_str(&control::status(&daemon.target(Carriers::BOTH), true).stdout)
            .unwrap();
    assert_eq!(json["daemons"][0]["live"], true);
    assert_eq!(json["daemons"][0]["report"]["pid"], std::process::id());
}

#[test]
fn control_commands_without_a_daemon() {
    let scratch = Scratch::new("none");
    let target = control::Target {
        directory: endpoint::DaemonDirectory {
            dir: scratch.path.join("never"),
            repo_local: false,
        },
        host: "h".into(),
        build: "b".into(),
        carriers: Carriers::BOTH,
    };
    let none = |code| Printed {
        stdout: "no daemon running\n".into(),
        code,
    };
    assert_eq!(control::status(&target, false), none(0));
    assert_eq!(control::stop(&target, false, &mut |_| {}), none(0));
    assert_eq!(control::jobs(&target, false, false), none(0));
    assert_eq!(
        control::cancel(&target, CancelRequest::Job { job: 1 }),
        none(1)
    );
    assert_eq!(control::cancel(&target, CancelRequest::All), none(0));
    assert!(
        !scratch.path.join("never").exists(),
        "status creates nothing"
    );
}
