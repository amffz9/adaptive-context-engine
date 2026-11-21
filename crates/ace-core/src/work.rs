//! Cancellation and liveness for one piece of work (an index run, an embed, a lookup).
//!
//! A [`WorkToken`] is shared by the thread doing the work, its worker threads and whoever may stop
//! it (a host's job table, a test). The work checks [`WorkToken::is_cancelled`] at its steps and
//! calls [`WorkToken::tick`] as it moves, so a watchdog can tell slow work from stuck work. Work
//! that blocks inside one call it cannot check from (an SQL statement, a model run) registers an
//! [`Interrupt`] for the length of that call; [`WorkToken::cancel`] fires every registered one.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Stops one blocking call from another thread (SQLite's interrupt, ONNX Runtime's terminate).
pub trait Interrupt: Send + Sync {
    fn interrupt(&self);
}

/// The error of work that stopped because its token was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// One registered interrupt.
struct Registered {
    id: u64,
    handle: Arc<dyn Interrupt>,
}

#[derive(Default)]
struct Interrupts {
    next_id: u64,
    live: Vec<Registered>,
}

#[derive(Default)]
struct Shared {
    cancelled: AtomicBool,
    ticks: AtomicU64,
    interrupts: Mutex<Interrupts>,
}

/// Cancellation flag, tick counter and the interrupts of the calls in progress. Clones share them.
#[derive(Clone, Default)]
pub struct WorkToken {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for WorkToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkToken")
            .field("cancelled", &self.is_cancelled())
            .field("ticks", &self.ticks())
            .finish_non_exhaustive()
    }
}

impl WorkToken {
    /// A token nobody has cancelled.
    pub fn new() -> WorkToken {
        WorkToken::default()
    }

    fn interrupts(&self) -> MutexGuard<'_, Interrupts> {
        self.shared
            .interrupts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks the work to stop: sets the flag and, under the lock registrations take, fires the
    /// interrupt of every call in progress. A call that has already ended is not reached.
    pub fn cancel(&self) {
        let interrupts = self.interrupts();
        self.shared.cancelled.store(true, Ordering::SeqCst);
        for registered in &interrupts.live {
            registered.handle.interrupt();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::Relaxed)
    }

    /// `Err(Cancelled)` once the token is cancelled.
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    /// The work moved (a file, a model call, a step of a wait, a thousand paths).
    pub fn tick(&self) {
        self.shared.ticks.fetch_add(1, Ordering::Relaxed);
    }

    /// Ticks so far; a watchdog compares two readings.
    pub fn ticks(&self) -> u64 {
        self.shared.ticks.load(Ordering::Relaxed)
    }

    /// Registers `handle` for the length of one call: [`WorkToken::cancel`] fires it until the
    /// returned guard is dropped. Fired at once when the token is already cancelled.
    pub fn register(&self, handle: Arc<dyn Interrupt>) -> Registration {
        let mut interrupts = self.interrupts();
        if self.shared.cancelled.load(Ordering::SeqCst) {
            handle.interrupt();
        }
        let id = interrupts.next_id;
        interrupts.next_id += 1;
        interrupts.live.push(Registered { id, handle });
        Registration {
            token: self.clone(),
            id,
        }
    }
}

/// Keeps an interrupt registered; dropping it unregisters (under the token's lock, so a cancel
/// that runs afterwards cannot reach the call).
pub struct Registration {
    token: WorkToken,
    id: u64,
}

impl std::fmt::Debug for Registration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registration")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let id = self.id;
        self.token
            .interrupts()
            .live
            .retain(|registered| registered.id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Count(AtomicUsize);

    impl Interrupt for Count {
        fn interrupt(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn cancel_fires_live_registrations_only() {
        let token = WorkToken::new();
        let live = Arc::new(Count::default());
        let ended = Arc::new(Count::default());
        let _live = token.register(live.clone());
        drop(token.register(ended.clone()));
        assert!(token.check().is_ok());
        token.clone().cancel();
        assert!(token.is_cancelled());
        assert_eq!(token.check(), Err(Cancelled));
        assert_eq!(live.0.load(Ordering::SeqCst), 1);
        assert_eq!(ended.0.load(Ordering::SeqCst), 0);
        // Registering after the cancel fires at once.
        let late = Arc::new(Count::default());
        let _late = token.register(late.clone());
        assert_eq!(late.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ticks_are_shared_by_clones() {
        let token = WorkToken::new();
        let clone = token.clone();
        clone.tick();
        clone.tick();
        assert_eq!(token.ticks(), 2);
        assert_eq!(Cancelled.to_string(), "cancelled");
    }
}
