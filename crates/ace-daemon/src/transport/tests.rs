//! Transport's rows: connects that cannot succeed are `Unreachable`, a stalled or oversized frame
//! is noticed on time without reading its body, and a client that stops reading costs only its
//! own connection.

use super::*;
use crate::protocol::DaemonFrame;
use crate::test_support::Scratch;

/// A connected pair over `carrier`: (the accepting side, the connecting side).
fn pair(scratch: &Scratch, carrier: Carrier) -> (Stream, Stream) {
    match carrier {
        Carrier::Unix => {
            let listener = listen_unix(&scratch.path, "t.sock").unwrap();
            let client = connect_unix(&scratch.path, "t.sock", Duration::from_secs(1)).unwrap();
            (listener.accept().unwrap(), client)
        }
        Carrier::Tcp => {
            let listener = listen_tcp().unwrap();
            let client = connect_tcp(listener.port().unwrap(), Duration::from_secs(1)).unwrap();
            (listener.accept().unwrap(), client)
        }
    }
}

/// Failed connects must allow the client to take its offline path.
#[test]
fn connects_that_cannot_succeed_are_unreachable() {
    let scratch = Scratch::new("unreachable");
    // No file at the path.
    let missing = connect_unix(&scratch.path, "missing.sock", CONNECT_LIMIT).unwrap_err();
    assert_eq!(missing.carrier, Carrier::Unix);
    // A stale socket file: its listener is gone.
    drop(listen_unix(&scratch.path, "stale.sock").unwrap());
    assert!(scratch.path.join("stale.sock").exists());
    assert!(connect_unix(&scratch.path, "stale.sock", CONNECT_LIMIT).is_err());
    // A full backlog: a listener that never accepts.
    let _full = listen_unix(&scratch.path, "full.sock").unwrap();
    let mut held = Vec::new();
    let refused =
        (0..2000).find_map(
            |_| match connect_unix(&scratch.path, "full.sock", CONNECT_LIMIT) {
                Ok(stream) => {
                    held.push(stream);
                    None
                }
                Err(error) => Some(error),
            },
        );
    assert!(
        refused.is_some(),
        "{} connects never filled the backlog",
        held.len()
    );
    // A loopback port nobody listens on.
    let port = listen_tcp().unwrap().port().unwrap();
    let error = connect_tcp(port, CONNECT_LIMIT).unwrap_err();
    assert_eq!(error.carrier, Carrier::Tcp);
}

/// A stalled header must respect the caller's deadline even when the peer stays connected.
#[test]
fn a_frame_cut_short_times_out_at_the_limit() {
    let scratch = Scratch::new("stall");
    const LIMIT: Duration = Duration::from_millis(100);
    std::thread::scope(|scope| {
        for carrier in [Carrier::Unix, Carrier::Tcp] {
            let scratch = &scratch;
            scope.spawn(move || {
                let (server, client) = pair(scratch, carrier);
                client.send_bytes(&[10, 0, 0]).unwrap();
                let started = Instant::now();
                let result = server.receive::<DaemonFrame>(Some(LIMIT));
                let elapsed = started.elapsed();
                assert!(matches!(result, Err(ReceiveError::TimedOut)), "{result:?}");
                assert!(
                    elapsed >= LIMIT && elapsed < LIMIT + Duration::from_secs(2),
                    "{carrier:?}: {elapsed:?}"
                );
            });
        }
    });
}

/// A peer that announces 17 MiB: `Malformed` at once, without reading the body.
#[test]
fn an_oversized_frame_is_malformed_without_reading_its_body() {
    let scratch = Scratch::new("oversized");
    for carrier in [Carrier::Unix, Carrier::Tcp] {
        let (server, client) = pair(&scratch, carrier);
        client
            .send_bytes(&(17u32 * 1024 * 1024).to_le_bytes())
            .unwrap();
        let started = Instant::now();
        let result = server.receive::<DaemonFrame>(Some(SILENCE));
        assert!(
            matches!(result, Err(ReceiveError::Malformed(_))),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}

/// A close can race timeout setup. Drain the queued reply before reporting clean EOF.
#[test]
fn buffered_reply_survives_peer_shutdown_before_receive() {
    let scratch = Scratch::new("buffered-reply");
    for carrier in [Carrier::Unix, Carrier::Tcp] {
        let (server, client) = pair(&scratch, carrier);
        let reply = DaemonFrame::Stderr {
            text: "final reply".into(),
        };
        server.send(&reply).unwrap();
        drop(server);
        assert_eq!(
            client.receive::<DaemonFrame>(Some(SILENCE)).unwrap(),
            Some(reply)
        );
        assert_eq!(client.receive::<DaemonFrame>(Some(SILENCE)).unwrap(), None);
    }
}

/// A truncated header or body must never look like a clean end between replies.
#[test]
fn close_inside_a_frame_is_unexpected_eof() {
    for bytes in [&[10, 0, 0][..], &[10, 0, 0, 0, 1]] {
        let scratch = Scratch::new("truncated");
        for carrier in [Carrier::Unix, Carrier::Tcp] {
            let (server, client) = pair(&scratch, carrier);
            server.send_bytes(bytes).unwrap();
            drop(server);
            let result = client.receive::<DaemonFrame>(Some(SILENCE));
            assert!(
                matches!(&result, Err(ReceiveError::Io(e)) if e.kind() == ErrorKind::UnexpectedEof),
                "{carrier:?}: {result:?}"
            );
        }
    }
}

/// Backpressure must close only the blocked connection while another client receives heartbeats.
#[test]
fn a_client_that_stops_reading_costs_only_its_own_connection() {
    let scratch = Scratch::new("suspended");
    for carrier in [Carrier::Unix, Carrier::Tcp] {
        let (stuck_server, _stuck_client) = pair(&scratch, carrier);
        let (live_server, live_client) = pair(&scratch, carrier);
        let limit = Duration::from_millis(500);
        let stuck = Outbox::new(
            Arc::new(stuck_server),
            OutboxTiming {
                put_wait: limit,
                write_stall: limit,
            },
        );
        let live = Outbox::new(Arc::new(live_server), OutboxTiming::default());
        let big = DaemonFrame::Stderr {
            text: "x".repeat(64 * 1024),
        };
        let filling = std::thread::spawn(move || {
            let started = Instant::now();
            while stuck.put(&big, Urgency::Kept) {
                assert!(started.elapsed() < Duration::from_secs(60), "never closed");
            }
            (stuck.is_closed(), started.elapsed())
        });
        let started = Instant::now();
        let mut beats = 0;
        while !filling.is_finished() {
            assert!(live.put(&DaemonFrame::Alive, Urgency::Droppable));
            let beat = live_client
                .receive::<DaemonFrame>(Some(Duration::from_millis(500)))
                .unwrap();
            assert_eq!(beat, Some(DaemonFrame::Alive));
            beats += 1;
            std::thread::sleep(Duration::from_millis(25));
            assert!(started.elapsed() < Duration::from_secs(60));
        }
        let (closed, after) = filling.join().unwrap();
        assert!(closed);
        assert!(after >= limit, "{carrier:?} closed after {after:?}");
        assert!(beats >= 2, "{carrier:?}: {beats} heartbeats");
        live.finish();
        assert_eq!(
            live_client.receive::<DaemonFrame>(Some(SILENCE)).unwrap(),
            None
        );
    }
}

/// `alive` is dropped and `progress` replaced while the queue is full; neither blocks.
#[test]
fn droppable_frames_never_block_a_full_outbox() {
    let scratch = Scratch::new("full");
    let (server, _client) = pair(&scratch, Carrier::Unix);
    // Keep the queue full by omitting the writer. A kept frame would close the
    // outbox immediately when full because there is no time budget to wait.
    let outbox = Outbox {
        shared: Arc::new(OutboxShared {
            stream: Arc::new(server),
            queue: Mutex::default(),
            changed: Condvar::new(),
            timing: OutboxTiming {
                put_wait: Duration::ZERO,
                ..OutboxTiming::default()
            },
        }),
    };
    assert!(outbox.put(&DaemonFrame::Alive, Urgency::Replaceable));
    for _ in 1..OUTBOX_FRAMES {
        assert!(outbox.put(&DaemonFrame::Alive, Urgency::Kept));
    }
    let progress = DaemonFrame::Progress {
        done: Some(1),
        total: Some(2),
        text: "1/2".into(),
    };
    assert!(outbox.put(&progress, Urgency::Replaceable));
    assert!(outbox.put(&DaemonFrame::Alive, Urgency::Droppable));
    let queue = outbox.shared.queue();
    assert_eq!(queue.frames.len(), OUTBOX_FRAMES);
    assert_eq!(
        queue.frames[0].bytes,
        frame::encode(crate::protocol::PROTOCOL, &progress).unwrap()
    );
}

/// The working directory is set back after a connect by relative name, whether it succeeds or
/// not, so a client that then runs one-shot resolves relative arguments where it started.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the test checks the process working directory"
)]
fn a_connect_by_relative_name_leaves_the_working_directory_as_it_was() {
    let scratch = Scratch::new("cwd");
    let _listener = listen_unix(&scratch.path, "c.sock").unwrap();
    // Other tests change the working directory too, under the same lock.
    let _held = working_directory();
    let before = std::env::current_dir().unwrap();
    for file in ["c.sock", "none.sock"] {
        let inside = in_directory_held(&scratch.path, file, |relative| {
            let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
            let connected = socket.connect_timeout(&SockAddr::unix(relative)?, CONNECT_LIMIT);
            Ok((std::env::current_dir()?, connected.is_ok()))
        })
        .unwrap();
        assert_eq!(inside, (scratch.path.clone(), file == "c.sock"));
        assert_eq!(std::env::current_dir().unwrap(), before);
    }
}
