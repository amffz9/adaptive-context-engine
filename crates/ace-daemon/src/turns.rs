//! Turns: in front of a limited resource, the order in which this core's jobs take it, with a
//! wait that says whom it waits for and that a cancel ends at once.
//!
//! Two resources use it:
//!
//! - [`WriterGate`]: per index file, one writer at a time, taken before the index's writer lock.
//!   The store's file lock already keeps two writers apart, in one process or several; the gate
//!   adds arrival order, a wait that says which job it waits for and how far that job is, and a
//!   wait that a cancel ends at once (a cancelled waiter leaves the queue before it can be let in).
//! - [`BulkSlots`]: at most [`BULK_SLOTS`] bulk builds (a full index or rebuild) at once in the
//!   core, each on its own pool, so a third waits visibly instead of thrashing the machine.

use crate::jobs::{Job, JobId, WaitsFor};
use ace_core::work::Cancelled;
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Time between two looks while waiting (each ticks the job and asks whether it was cancelled).
pub const STEP: Duration = Duration::from_millis(50);
/// Time between two wait lines after the first.
pub const REPORT_EVERY: Duration = Duration::from_secs(5);
/// Bulk builds running at once in one core.
pub const BULK_SLOTS: usize = 2;

#[derive(Debug, Default)]
struct Queue {
    /// In the order they were let in.
    holders: Vec<Arc<Job>>,
    waiting: VecDeque<JobId>,
}

/// Per key, who holds a turn (at most `capacity` jobs) and who waits for one.
#[derive(Debug)]
pub struct Turns<K> {
    capacity: usize,
    state: Mutex<HashMap<K, Queue>>,
    changed: Condvar,
}

/// The writer turn of each index file (one holder per file).
pub type WriterGate = Turns<PathBuf>;

/// The core's bulk-build slots (one queue of [`BULK_SLOTS`] holders).
pub type BulkSlots = Turns<()>;

impl Default for WriterGate {
    fn default() -> Self {
        Turns::new(1)
    }
}

impl Default for BulkSlots {
    fn default() -> Self {
        Turns::new(BULK_SLOTS)
    }
}

/// A held turn; dropping it lets the next waiter in.
#[derive(Debug)]
pub struct Turn<K: Eq + Hash + Clone> {
    turns: Arc<Turns<K>>,
    key: K,
    job: JobId,
}

impl<K: Eq + Hash + Clone> Drop for Turn<K> {
    fn drop(&mut self) {
        let mut state = self.turns.lock();
        if let Some(queue) = state.get_mut(&self.key) {
            queue.holders.retain(|holder| holder.id != self.job);
            if queue.holders.is_empty() && queue.waiting.is_empty() {
                state.remove(&self.key);
            }
        }
        drop(state);
        self.turns.changed.notify_all();
    }
}

impl<K: Eq + Hash + Clone> Turns<K> {
    /// Turns with at most `capacity` holders per key.
    pub fn new(capacity: usize) -> Turns<K> {
        Turns {
            capacity: capacity.max(1),
            state: Mutex::new(HashMap::new()),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<K, Queue>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a turn for `key` for `job`, in arrival order. While every turn is held, `job` is
    /// `waiting` for the oldest holder, ticks at every step, and `line` gets
    /// `[ace] waiting for job N (<command>, <progress>)…` at once and every 5 s. Ends with
    /// `Cancelled` as soon as `job`'s token is cancelled; it is then out of the queue.
    pub fn acquire(
        self: &Arc<Self>,
        key: &K,
        job: &Arc<Job>,
        line: &mut dyn FnMut(&str),
    ) -> Result<Turn<K>, Cancelled> {
        let mut state = self.lock();
        state
            .entry(key.clone())
            .or_default()
            .waiting
            .push_back(job.id);
        let mut waited: Option<Instant> = None;
        let mut next_report = Duration::ZERO;
        loop {
            let queue = state.entry(key.clone()).or_default();
            if job.token.is_cancelled() {
                queue.waiting.retain(|id| *id != job.id);
                drop(state);
                self.changed.notify_all();
                return Err(Cancelled);
            }
            if queue.holders.len() < self.capacity && queue.waiting.front() == Some(&job.id) {
                queue.waiting.pop_front();
                queue.holders.push(Arc::clone(job));
                drop(state);
                // The next waiter may fit too.
                self.changed.notify_all();
                if waited.is_some() {
                    job.set_running();
                }
                return Ok(Turn {
                    turns: Arc::clone(self),
                    key: key.clone(),
                    job: job.id,
                });
            }
            // Someone is ahead: the holders, or an earlier waiter that has not taken its turn yet.
            let ahead = queue.holders.first().cloned();
            let elapsed = waited.get_or_insert_with(Instant::now).elapsed();
            if let Some(holder) = &ahead {
                job.set_waiting(WaitsFor::Job(holder.id));
                if elapsed >= next_report {
                    next_report += REPORT_EVERY;
                    let text = format!(
                        "[ace] waiting for job {} ({})\u{2026}",
                        holder.id,
                        holder.describe()
                    );
                    drop(state);
                    line(&text);
                    state = self.lock();
                    continue;
                }
            }
            job.token.tick();
            state = self
                .changed
                .wait_timeout(state, STEP)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The jobs holding a turn for `key`, oldest first.
    pub fn holders(&self, key: &K) -> Vec<JobId> {
        self.lock()
            .get(key)
            .map(|queue| queue.holders.iter().map(|job| job.id).collect())
            .unwrap_or_default()
    }
}

impl WriterGate {
    /// The job holding the writer turn for `index`, if any.
    pub fn holder(&self, index: &Path) -> Option<JobId> {
        self.holders(&index.to_path_buf()).first().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{JobState, Jobs, Progress, Timing};
    use std::sync::mpsc;

    fn job(jobs: &Jobs, word: &str) -> Arc<Job> {
        jobs.register(&[word.to_string()]).unwrap()
    }

    fn index() -> PathBuf {
        PathBuf::from("/idx/ace.db")
    }

    #[test]
    fn turns_are_granted_in_arrival_order_with_wait_lines() {
        let jobs = Jobs::new(8, Timing::default());
        let gate = Arc::new(WriterGate::default());
        let first = job(&jobs, "reindex");
        first.set_progress(Progress {
            done: 120,
            total: 900,
            unit: "files",
        });
        let held = gate.acquire(&index(), &first, &mut |_| {}).unwrap();
        assert_eq!(gate.holder(&index()), Some(first.id));

        let (sender, order) = mpsc::channel();
        let mut threads = Vec::new();
        for word in ["search", "refs"] {
            let (gate, waiter, sender) = (Arc::clone(&gate), job(&jobs, word), sender.clone());
            threads.push(std::thread::spawn(move || {
                let mut lines = Vec::new();
                let guard = gate
                    .acquire(&index(), &waiter, &mut |line| {
                        lines.push(line.to_string());
                    })
                    .unwrap();
                sender.send(waiter.argv[0].clone()).unwrap();
                drop(guard);
                lines
            }));
            // The second arrives after the first is queued.
            std::thread::sleep(Duration::from_millis(100));
        }
        let waiting = jobs.list(false);
        assert!(
            waiting
                .iter()
                .filter(|info| info.id != first.id)
                .all(|info| info.state == JobState::Waiting
                    && info.waits_for == Some(WaitsFor::Job(first.id)))
        );
        drop(held);
        let lines: Vec<Vec<String>> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(order.try_iter().collect::<Vec<_>>(), ["search", "refs"]);
        assert_eq!(
            lines[0],
            [format!(
                "[ace] waiting for job {} (ace reindex, 120/900 files)\u{2026}",
                first.id
            )]
        );
    }

    #[test]
    fn a_cancelled_waiter_leaves_the_queue_and_is_never_granted() {
        let jobs = Jobs::new(8, Timing::default());
        let gate = Arc::new(WriterGate::default());
        let holder = job(&jobs, "search");
        let held = gate.acquire(&index(), &holder, &mut |_| {}).unwrap();
        let waiter = job(&jobs, "refs");
        let thread = {
            let (gate, waiter) = (Arc::clone(&gate), Arc::clone(&waiter));
            std::thread::spawn(move || gate.acquire(&index(), &waiter, &mut |_| {}).map(|_| ()))
        };
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        assert!(jobs.cancel(waiter.id));
        assert_eq!(thread.join().unwrap(), Err(Cancelled));
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(held);
        // The queue is empty again: a third job gets the turn at once.
        let third = job(&jobs, "grep");
        assert!(gate.acquire(&index(), &third, &mut |_| {}).is_ok());
    }

    /// Two bulk builds run at once; a third waits, says for whom, and starts when one ends.
    #[test]
    fn at_most_two_bulk_builds_hold_a_slot() {
        let jobs = Jobs::new(8, Timing::default());
        let slots = Arc::new(BulkSlots::default());
        let a = job(&jobs, "reindex");
        let b = job(&jobs, "reindex");
        a.set_progress(Progress {
            done: 10,
            total: 90,
            unit: "files",
        });
        let held_a = slots.acquire(&(), &a, &mut |_| {}).unwrap();
        let held_b = slots.acquire(&(), &b, &mut |_| {}).unwrap();
        assert_eq!(slots.holders(&()), [a.id, b.id]);
        let c = job(&jobs, "search");
        let thread = {
            let (slots, c) = (Arc::clone(&slots), Arc::clone(&c));
            std::thread::spawn(move || {
                let mut lines = Vec::new();
                let turn = slots.acquire(&(), &c, &mut |line| lines.push(line.to_string()));
                (turn.is_ok(), lines)
            })
        };
        let started = Instant::now();
        while c.state() != JobState::Waiting {
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(c.info().waits_for, Some(WaitsFor::Job(a.id)));
        drop(held_b);
        let (granted, lines) = thread.join().unwrap();
        assert!(granted);
        assert_eq!(
            lines,
            [format!(
                "[ace] waiting for job {} (ace reindex, 10/90 files)\u{2026}",
                a.id
            )]
        );
        drop(held_a);
    }
}
