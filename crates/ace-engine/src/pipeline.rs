//! A cold build whose extraction overlaps the row load.
//!
//! The workers never stop to wait for the row load: each claims the next file
//! index (so results arrive almost in path order), and the calling thread commits results in
//! strict index order while the workers go on. A file is never claimed more than `window` places
//! ahead of the last committed one, which bounds the results held in memory however slow one
//! file is. The committed order is the path order for any thread count, as before.

use ace_core::envelope::{CliError, ErrorCode};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Runs `work` on every item on the pool and `commit(index, result)` on the calling thread in
/// index order. Stops at the first `commit` error. Adds the stage's wall time to `wall_ms`.
pub(crate) fn run<C: Sync, R: Send>(
    pool: &rayon::ThreadPool,
    threads: usize,
    items: &[C],
    work: &(dyn Fn(&C) -> R + Sync),
    commit: &mut dyn FnMut(usize, R) -> Result<(), CliError>,
    wall_ms: &mut f64,
) -> Result<(), CliError> {
    let started = Instant::now();
    let total = items.len();
    let threads = threads.max(1);
    let window = (threads * 32).max(128);
    let next = AtomicUsize::new(0);
    let committed = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    let (sender, receiver) = mpsc::sync_channel::<(usize, R)>(threads * 4);
    let outcome = std::thread::scope(|scope| {
        let (next, committed, cancelled) = (&next, &committed, &cancelled);
        scope.spawn(move || {
            pool.broadcast(|_| {
                let sender = sender.clone();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        break;
                    }
                    while index >= committed.load(Ordering::Relaxed) + window
                        && !cancelled.load(Ordering::Relaxed)
                    {
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = work(&items[index]);
                    // The receiver is gone only after an error.
                    if sender.send((index, result)).is_err() {
                        break;
                    }
                }
            });
        });
        let result = (|| -> Result<(), CliError> {
            let mut waiting: HashMap<usize, R> = HashMap::new();
            let mut done = 0;
            while done < total {
                let (index, result) = receiver.recv().map_err(|_| {
                    CliError::new(ErrorCode::Internal, "the extraction workers stopped early")
                })?;
                waiting.insert(index, result);
                while let Some(result) = waiting.remove(&done) {
                    commit(done, result)?;
                    done += 1;
                    committed.store(done, Ordering::Relaxed);
                }
            }
            Ok(())
        })();
        cancelled.store(true, Ordering::Relaxed);
        // Unblocks workers waiting to send.
        drop(receiver);
        result
    });
    *wall_ms += started.elapsed().as_secs_f64() * 1000.0;
    outcome
}
