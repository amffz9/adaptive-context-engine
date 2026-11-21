//! WriterGate: in front of each index's writer lock, the order in which this core's jobs take it.
//!
//! The store's file lock already keeps two writers apart, in one process or several. The gate
//! adds, within the core: arrival order, a wait that says which job it waits for and how far that
//! job is, and a wait that a cancel ends at once (a cancelled waiter leaves the queue before it
//! can be let in).

use crate::jobs::{Job, WaitsFor};
use ace_core::work::Cancelled;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Time between two looks while waiting (each ticks the job and asks whether it was cancelled).
pub const STEP: Duration = Duration::from_millis(50);
/// Time between two wait lines after the first.
pub const REPORT_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
struct Queue {
    holder: Option<Arc<Job>>,
    waiting: VecDeque<u64>,
}

#[derive(Debug, Default)]
struct State {
    queues: HashMap<PathBuf, Queue>,
}

/// Per index file, who in this core holds the writer turn and who waits for it.
#[derive(Debug, Default)]
pub struct WriterGate {
    state: Mutex<State>,
    changed: Condvar,
}

/// A held turn; dropping it lets the next waiter in.
#[derive(Debug)]
pub struct GateGuard {
    gate: Arc<WriterGate>,
    index: PathBuf,
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        if let Some(queue) = state.queues.get_mut(&self.index) {
            queue.holder = None;
            if queue.waiting.is_empty() {
                state.queues.remove(&self.index);
            }
        }
        drop(state);
        self.gate.changed.notify_all();
    }
}

impl WriterGate {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the turn for `index` for `job`, in arrival order. While another job holds it, `job`
    /// is `waiting`, ticks at every step, and `line` gets
    /// `[ace] waiting for job N (<command>, <progress>)…` at once and every 5 s. Ends with
    /// `Cancelled` as soon as `job`'s token is cancelled; it is then out of the queue.
    pub fn acquire(
        self: &Arc<Self>,
        index: &Path,
        job: &Arc<Job>,
        line: &mut dyn FnMut(&str),
    ) -> Result<GateGuard, Cancelled> {
        let mut state = self.lock();
        state
            .queues
            .entry(index.to_path_buf())
            .or_default()
            .waiting
            .push_back(job.id);
        let mut waited: Option<Instant> = None;
        let mut next_report = Duration::ZERO;
        loop {
            let queue = state.queues.entry(index.to_path_buf()).or_default();
            if job.token.is_cancelled() {
                queue.waiting.retain(|id| *id != job.id);
                drop(state);
                self.changed.notify_all();
                return Err(Cancelled);
            }
            if queue.holder.is_none() && queue.waiting.front() == Some(&job.id) {
                queue.waiting.pop_front();
                queue.holder = Some(Arc::clone(job));
                drop(state);
                if waited.is_some() {
                    job.set_running();
                }
                return Ok(GateGuard {
                    gate: Arc::clone(self),
                    index: index.to_path_buf(),
                });
            }
            // Someone is ahead: the holder, or an earlier waiter that has not taken it yet.
            let ahead = queue.holder.clone();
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

    /// The job holding the turn for `index`, if any.
    pub fn holder(&self, index: &Path) -> Option<u64> {
        self.lock()
            .queues
            .get(index)
            .and_then(|queue| queue.holder.as_ref().map(|job| job.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{JobState, Jobs, Timing};
    use std::sync::mpsc;

    fn job(jobs: &Jobs, word: &str) -> Arc<Job> {
        jobs.register(&[word.to_string()]).unwrap()
    }

    #[test]
    fn turns_are_granted_in_arrival_order_with_wait_lines() {
        let jobs = Jobs::new(8, Timing::default());
        let gate = Arc::new(WriterGate::default());
        let index = Path::new("/idx/ace.db");
        let first = job(&jobs, "reindex");
        first.set_progress("120/900 files".into());
        let held = gate.acquire(index, &first, &mut |_| {}).unwrap();
        assert_eq!(gate.holder(index), Some(first.id));

        let (sender, order) = mpsc::channel();
        let mut threads = Vec::new();
        for word in ["search", "refs"] {
            let (gate, waiter, sender) = (Arc::clone(&gate), job(&jobs, word), sender.clone());
            threads.push(std::thread::spawn(move || {
                let mut lines = Vec::new();
                let guard = gate
                    .acquire(Path::new("/idx/ace.db"), &waiter, &mut |line| {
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
        let index = Path::new("/idx/ace.db");
        let holder = job(&jobs, "search");
        let held = gate.acquire(index, &holder, &mut |_| {}).unwrap();
        let waiter = job(&jobs, "refs");
        let thread = {
            let (gate, waiter) = (Arc::clone(&gate), Arc::clone(&waiter));
            std::thread::spawn(move || {
                gate.acquire(Path::new("/idx/ace.db"), &waiter, &mut |_| {})
                    .map(|_| ())
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        assert!(jobs.cancel(waiter.id));
        assert_eq!(thread.join().unwrap(), Err(Cancelled));
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(held);
        // The queue is empty again: a third job gets the turn at once.
        let third = job(&jobs, "grep");
        assert!(gate.acquire(index, &third, &mut |_| {}).is_ok());
    }
}
