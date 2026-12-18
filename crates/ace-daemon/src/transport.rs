//! Transport: carries one request and its stream of frames between two local processes, over an
//! `AF_UNIX` stream socket (bound and connected by its relative name inside the daemon directory)
//! or, when that fails, loopback TCP. Both are `socket2` sockets, so the code is one path on every
//! system and every carrier: blocking I/O with per-call deadlines.
//!
//! - Client side: [`connect_unix`], [`connect_tcp`], [`Stream::send`], [`Stream::receive`]. Any
//!   connect error, whatever its kind, is [`Unreachable`].
//! - Daemon side: [`listen_unix`] (removes an existing file first; the caller holds the claim),
//!   [`listen_tcp`], [`Listener::accept`] (reads nothing), and [`Outbox`]: a queue of frames that a
//!   writer thread of its own drains, so putting a frame never blocks the job.

use crate::frame::{self, FrameError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long a connect may take (the daemon accepts within a fraction of it).
pub const CONNECT_LIMIT: Duration = Duration::from_millis(50);
/// The longest gap between frames before a side gives up on the other.
pub const SILENCE: Duration = Duration::from_secs(5);
/// Frames an outbox holds.
pub const OUTBOX_FRAMES: usize = 256;
/// Pending connections a listener queues.
const BACKLOG: i32 = 128;

/// Which carrier a connection uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carrier {
    /// `AF_UNIX`, `<name>.sock` in the daemon directory.
    Unix,
    /// Loopback TCP, port and token in `<name>.port`.
    Tcp,
}

impl Carrier {
    pub fn as_str(self) -> &'static str {
        match self {
            Carrier::Unix => "unix",
            Carrier::Tcp => "tcp",
        }
    }
}

/// A connect failed (no file, a stale socket file, a full backlog, refused, timed out, blocked).
#[derive(Debug)]
pub struct Unreachable {
    pub carrier: Carrier,
    pub error: std::io::Error,
}

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} connect failed: {}",
            self.carrier.as_str(),
            self.error
        )
    }
}

/// Why no frame was received.
#[derive(Debug)]
pub enum ReceiveError {
    /// Nothing complete arrived within the limit.
    TimedOut,
    /// Too long, not the expected shape, or another protocol version.
    Malformed(String),
    /// The connection broke (including the peer closing inside a frame).
    Io(std::io::Error),
}

impl std::fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReceiveError::TimedOut => write!(f, "timed out"),
            ReceiveError::Malformed(detail) => write!(f, "malformed frame: {detail}"),
            ReceiveError::Io(error) => write!(f, "{error}"),
        }
    }
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

/// The process working directory is changed only here, one caller at a time.
static WORKING_DIRECTORY: Mutex<()> = Mutex::new(());

/// Runs `op` with the relative name `file` and the working directory set to `dir`, then sets it
/// back. Sockets are bound and connected by relative name so that the socket path limit (about
/// 100 bytes) does not apply to where the daemon directory is. A daemon's working directory is its
/// daemon directory for its whole life; a client changes into it only around the connect.
/// (Windows still refuses an `AF_UNIX` socket whose absolute path exceeds 260 characters, with
/// error 206, unless long paths are enabled; the loopback carrier serves there.)
fn in_directory<T>(
    dir: &Path,
    file: &str,
    op: impl FnOnce(&Path) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let _only = working_directory();
    in_directory_held(dir, file, op)
}

/// The right to change the working directory.
fn working_directory() -> MutexGuard<'static, ()> {
    WORKING_DIRECTORY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// [`in_directory`] for a caller that holds [`working_directory`].
#[expect(
    clippy::disallowed_methods,
    reason = "the working directory is read only to be restored after a relative-name socket call"
)]
fn in_directory_held<T>(
    dir: &Path,
    file: &str,
    op: impl FnOnce(&Path) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let back = std::env::current_dir()?;
    if back == dir {
        return op(Path::new(file));
    }
    std::env::set_current_dir(dir)?;
    let result = op(Path::new(file));
    let restored = std::env::set_current_dir(&back);
    let value = result?;
    restored?;
    Ok(value)
}

/// One connection.
#[derive(Debug)]
pub struct Stream {
    socket: Socket,
    carrier: Carrier,
}

/// Reads with a deadline: each read waits at most the time left.
struct Deadline<'a> {
    socket: &'a Socket,
    until: Option<Instant>,
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let left = match self.until {
                None => None,
                Some(until) => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(ErrorKind::TimedOut.into());
                    }
                    Some(left.max(Duration::from_millis(1)))
                }
            };
            if let Err(error) = self.socket.set_read_timeout(left) {
                // Darwin rejects setsockopt with EINVAL after shutdown, even when
                // a final frame is still buffered. Drain it before reporting EOF.
                if !cfg!(target_os = "macos") || error.kind() != ErrorKind::InvalidInput {
                    return Err(error);
                }
            }
            match Read::read(&mut &*self.socket, buf) {
                // A socket timeout may fire a little early: wait out the rest.
                Err(error) if is_timeout(&error) => {}
                other => return other,
            }
        }
    }
}

impl Stream {
    fn new(socket: Socket, carrier: Carrier) -> std::io::Result<Stream> {
        if carrier == Carrier::Tcp {
            socket.set_tcp_nodelay(true)?;
        }
        Ok(Stream { socket, carrier })
    }

    pub fn carrier(&self) -> Carrier {
        self.carrier
    }

    /// Writes one frame (waiting at most [`SILENCE`] for room).
    pub fn send<T: Serialize>(&self, msg: &T) -> std::io::Result<()> {
        self.socket.set_write_timeout(Some(SILENCE))?;
        let bytes = frame::encode(crate::protocol::PROTOCOL, msg)?;
        (&self.socket).write_all(&bytes)
    }

    /// Writes raw bytes (tests play a misbehaving peer with it).
    pub fn send_bytes(&self, bytes: &[u8]) -> std::io::Result<()> {
        (&self.socket).write_all(bytes)
    }

    /// Reads one frame within `limit` (`None` waits as long as it takes). `Ok(None)` when the
    /// peer closed between frames.
    pub fn receive<T: DeserializeOwned>(
        &self,
        limit: Option<Duration>,
    ) -> Result<Option<T>, ReceiveError> {
        let mut reader = Deadline {
            socket: &self.socket,
            until: limit.map(|limit| Instant::now() + limit),
        };
        frame::read(&mut reader, crate::protocol::PROTOCOL).map_err(|error| match error {
            FrameError::Io(error) if is_timeout(&error) => ReceiveError::TimedOut,
            FrameError::Io(error) => ReceiveError::Io(error),
            FrameError::Malformed(detail) => ReceiveError::Malformed(detail),
        })
    }

    /// Ends the connection in both directions (wakes a thread blocked reading it).
    pub fn close(&self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Connects to the `AF_UNIX` socket `file` (a bare file name) inside `dir`, by relative name.
pub fn connect_unix(dir: &Path, file: &str, limit: Duration) -> Result<Stream, Unreachable> {
    let unreachable = |error| Unreachable {
        carrier: Carrier::Unix,
        error,
    };
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(unreachable)?;
    in_directory(dir, file, |relative| {
        socket.connect_timeout(&SockAddr::unix(relative)?, limit)
    })
    .map_err(unreachable)?;
    Stream::new(socket, Carrier::Unix).map_err(unreachable)
}

/// Connects to loopback TCP `port`.
pub fn connect_tcp(port: u16, limit: Duration) -> Result<Stream, Unreachable> {
    let unreachable = |error| Unreachable {
        carrier: Carrier::Tcp,
        error,
    };
    let socket =
        Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).map_err(unreachable)?;
    let address = SockAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    socket
        .connect_timeout(&address, limit)
        .map_err(unreachable)?;
    Stream::new(socket, Carrier::Tcp).map_err(unreachable)
}

/// A listening socket.
#[derive(Debug)]
pub struct Listener {
    socket: Socket,
    carrier: Carrier,
}

impl Listener {
    /// The next connection, without reading from it.
    pub fn accept(&self) -> std::io::Result<Stream> {
        let (socket, _) = self.socket.accept()?;
        Stream::new(socket, self.carrier)
    }

    pub fn carrier(&self) -> Carrier {
        self.carrier
    }

    /// The bound loopback port (TCP).
    pub fn port(&self) -> Option<u16> {
        self.socket
            .local_addr()
            .ok()
            .and_then(|address| address.as_socket())
            .map(|address: SocketAddr| address.port())
    }
}

/// Binds and listens on the `AF_UNIX` socket `file` inside `dir` by relative name, removing an
/// existing file of that name first (the caller holds the daemon's claim).
pub fn listen_unix(dir: &Path, file: &str) -> std::io::Result<Listener> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    match std::fs::remove_file(dir.join(file)) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    in_directory(dir, file, |relative| {
        socket.bind(&SockAddr::unix(relative)?)
    })?;
    socket.listen(BACKLOG)?;
    Ok(Listener {
        socket,
        carrier: Carrier::Unix,
    })
}

/// Binds and listens on a free loopback TCP port.
pub fn listen_tcp() -> std::io::Result<Listener> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)))?;
    socket.listen(BACKLOG)?;
    Ok(Listener {
        socket,
        carrier: Carrier::Tcp,
    })
}

/// How long an outbox waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboxTiming {
    /// For room for a frame that cannot be dropped (`stderr`, a final frame).
    pub put_wait: Duration,
    /// For a write to make progress.
    pub write_stall: Duration,
}

impl Default for OutboxTiming {
    fn default() -> Self {
        OutboxTiming {
            put_wait: SILENCE,
            write_stall: SILENCE,
        }
    }
}

/// How a queued frame may be treated when the queue is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// `alive`: dropped.
    Droppable,
    /// `progress`: replaces the last queued progress frame, else dropped.
    Replaceable,
    /// Anything else: waits for room, and closes the connection when none comes.
    Kept,
}

#[derive(Debug)]
struct Queued {
    bytes: Vec<u8>,
    urgency: Urgency,
}

#[derive(Debug, Default)]
struct Queue {
    frames: VecDeque<Queued>,
    /// The connection is closed: nothing more is written.
    closed: bool,
    /// Write what is queued, then end the connection.
    finishing: bool,
}

#[derive(Debug)]
struct OutboxShared {
    stream: Arc<Stream>,
    queue: Mutex<Queue>,
    changed: Condvar,
    timing: OutboxTiming,
}

impl OutboxShared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) {
        self.queue().closed = true;
        self.changed.notify_all();
        self.stream.close();
    }
}

/// A connection's frames on their way out, written by a thread of its own: the only thread that
/// writes to the connection.
#[derive(Debug)]
pub struct Outbox {
    shared: Arc<OutboxShared>,
}

impl Outbox {
    /// An outbox for `stream`, with its writer thread started.
    pub fn new(stream: Arc<Stream>, timing: OutboxTiming) -> Outbox {
        let shared = Arc::new(OutboxShared {
            stream,
            queue: Mutex::default(),
            changed: Condvar::new(),
            timing,
        });
        let writer = Arc::clone(&shared);
        std::thread::spawn(move || write_out(&writer));
        Outbox { shared }
    }

    /// Queues `msg`. Never blocks for a droppable or replaceable frame; waits up to
    /// [`OutboxTiming::put_wait`] for room for a kept one, then closes the connection. `false`
    /// when the connection is closed (or was closed by this call).
    pub fn put<T: Serialize>(&self, msg: &T, urgency: Urgency) -> bool {
        let Ok(bytes) = frame::encode(crate::protocol::PROTOCOL, msg) else {
            return !self.is_closed();
        };
        let started = Instant::now();
        let mut queue = self.shared.queue();
        loop {
            if queue.closed || queue.finishing {
                return false;
            }
            if queue.frames.len() < OUTBOX_FRAMES {
                queue.frames.push_back(Queued { bytes, urgency });
                self.shared.changed.notify_all();
                return true;
            }
            match urgency {
                Urgency::Droppable => return true,
                Urgency::Replaceable => {
                    if let Some(last) = queue
                        .frames
                        .iter_mut()
                        .rev()
                        .find(|queued| queued.urgency == Urgency::Replaceable)
                    {
                        last.bytes = bytes;
                    }
                    return true;
                }
                Urgency::Kept => {}
            }
            let left = self
                .shared
                .timing
                .put_wait
                .saturating_sub(started.elapsed());
            if left.is_zero() {
                drop(queue);
                self.shared.close();
                return false;
            }
            queue = self
                .shared
                .changed
                .wait_timeout(queue, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Whether the connection is closed (the peer stopped reading, or it broke).
    pub fn is_closed(&self) -> bool {
        self.shared.queue().closed
    }

    /// Writes what is queued, then ends the connection; returns when that is done (at most
    /// [`OutboxTiming::write_stall`] per stalled write).
    pub fn finish(&self) {
        let mut queue = self.shared.queue();
        queue.finishing = true;
        self.shared.changed.notify_all();
        while !queue.closed {
            queue = self
                .shared
                .changed
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Ends the connection now, dropping what is queued.
    pub fn close(&self) {
        self.shared.close();
    }
}

/// The writer thread: writes queued frames in order; a write that makes no progress within the
/// stall time closes the connection.
fn write_out(shared: &OutboxShared) {
    if shared
        .stream
        .socket
        .set_write_timeout(Some(shared.timing.write_stall))
        .is_err()
    {
        shared.close();
        return;
    }
    loop {
        let next = {
            let mut queue = shared.queue();
            loop {
                if queue.closed {
                    return;
                }
                if let Some(next) = queue.frames.pop_front() {
                    shared.changed.notify_all();
                    break Some(next);
                }
                if queue.finishing {
                    break None;
                }
                queue = shared
                    .changed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let Some(next) = next else {
            // Everything is written: end our direction so the peer reads end-of-file after the
            // last frame, then the connection is closed.
            let _ = shared.stream.socket.shutdown(Shutdown::Write);
            let mut queue = shared.queue();
            queue.closed = true;
            shared.changed.notify_all();
            return;
        };
        if (&shared.stream.socket).write_all(&next.bytes).is_err() {
            shared.close();
            return;
        }
    }
}

#[cfg(test)]
mod tests;
