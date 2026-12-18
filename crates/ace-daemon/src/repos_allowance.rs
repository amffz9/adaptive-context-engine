//! How the memory total is shared (section 5 of the plan): one repository's share spent in order
//! (matrix, caches, mapping), which idle repositories close to make room for another, and which
//! have been idle long enough to be released.

use crate::repos::{CACHE_KIB, DEFAULT_CACHE_KIB, POOLED};
use std::time::{Duration, Instant};

/// One repository's share: the matrix it may keep, each connection's page cache, and the mapping
/// its connections share (counted once).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Allowance {
    /// Bytes for the decoded matrix (0: not kept).
    pub matrix: u64,
    /// Page cache per connection, in KiB.
    pub cache_kib: u64,
    /// Bytes of `mmap_size`.
    pub mmap: u64,
}

impl Allowance {
    /// What this allowance takes out of the total. SQLite's default cache is not counted: it is
    /// what any connection has, one-shot included.
    pub fn total(&self) -> u64 {
        let cache = if self.cache_kib > DEFAULT_CACHE_KIB {
            self.cache_kib * 1024 * POOLED as u64
        } else {
            0
        };
        self.matrix + cache + self.mmap
    }
}

/// Spends `budget` bytes in order: the matrix (`matrix_need` bytes, all or nothing), then
/// [`CACHE_KIB`] for each of the [`POOLED`] connections (all or nothing), then a mapping of up
/// to `file_size`.
pub fn plan_allowance(budget: u64, matrix_need: u64, file_size: u64) -> Allowance {
    let mut left = budget;
    let matrix = if matrix_need > 0 && matrix_need <= left {
        left -= matrix_need;
        matrix_need
    } else {
        0
    };
    let caches = CACHE_KIB * 1024 * POOLED as u64;
    let cache_kib = if caches <= left {
        left -= caches;
        CACHE_KIB
    } else {
        DEFAULT_CACHE_KIB
    };
    Allowance {
        matrix,
        cache_kib,
        mmap: file_size.min(left),
    }
}

/// An open repository as eviction sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    /// Bytes of its allowance.
    pub used: u64,
    /// No connection of it is handed out.
    pub idle: bool,
    pub last_used: Instant,
}

/// Which of `open` to close so that a repository wanting `wanted` bytes gets them out of `total`
/// (or the whole total, when it wants more): idle ones, least recently used first, until enough
/// is free. Busy ones are never closed, so the result may leave less than wanted free; the new
/// repository then gets what is left (it is never refused). Indexes into `open`.
pub fn plan_evictions(total: u64, wanted: u64, open: &[Share]) -> Vec<usize> {
    let mut free = total.saturating_sub(open.iter().map(|share| share.used).sum());
    let target = wanted.min(total);
    let mut idle: Vec<usize> = (0..open.len()).filter(|&i| open[i].idle).collect();
    idle.sort_by_key(|&i| open[i].last_used);
    let mut victims = Vec::new();
    for i in idle {
        if free >= target {
            break;
        }
        free += open[i].used;
        victims.push(i);
    }
    victims
}

/// Which of `open` have been idle for `idle_time` at `now`: no connection handed out, and the
/// last use (a connection taken or given back) at least that long ago. Indexes into `open`.
pub fn plan_idle_releases(now: Instant, idle_time: Duration, open: &[Share]) -> Vec<usize> {
    (0..open.len())
        .filter(|&i| open[i].idle && now.saturating_duration_since(open[i].last_used) >= idle_time)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::matrix_bytes;
    use std::time::Duration;

    const MIB: u64 = 1024 * 1024;
    const CACHES: u64 = CACHE_KIB * 1024 * POOLED as u64;

    /// CppCorpus's index file, with 768-wide vectors for 100k symbols.
    const GENERALS_FILE: u64 = 1024 * MIB;

    /// CppCorpus's decoded matrix.
    fn generals_matrix() -> u64 {
        matrix_bytes(100_000, 768)
    }

    /// Repos table: total 1024 keeps the matrix (about 300 MiB), 32 MiB of caches, and maps
    /// about 690 MiB.
    #[test]
    fn generals_game_code_in_1024_mib_keeps_its_matrix() {
        let matrix = generals_matrix();
        let plan = plan_allowance(1024 * MIB, matrix, GENERALS_FILE);
        assert_eq!(plan.matrix, matrix);
        assert!(
            (290 * MIB..310 * MIB).contains(&plan.matrix),
            "{}",
            plan.matrix
        );
        assert_eq!(plan.cache_kib, CACHE_KIB);
        assert_eq!(plan.mmap, 1024 * MIB - matrix - CACHES);
        assert!((680 * MIB..700 * MIB).contains(&plan.mmap), "{}", plan.mmap);
        assert_eq!(plan.total(), 1024 * MIB);
    }

    /// Repos table: total 256 cannot keep the matrix (decoded per query); 32 MiB of caches and
    /// 224 MiB of mapping.
    #[test]
    fn generals_game_code_in_256_mib_decodes_per_query() {
        let plan = plan_allowance(256 * MIB, generals_matrix(), GENERALS_FILE);
        assert_eq!(plan.matrix, 0);
        assert_eq!(plan.cache_kib, CACHE_KIB);
        assert_eq!(plan.mmap, 224 * MIB);
        assert_eq!(plan.total(), 256 * MIB);
    }

    /// The order is matrix, then caches, then mapping: each step gets only what the earlier
    /// ones leave, and the mapping never exceeds the file.
    #[test]
    fn the_matrix_comes_first_then_caches_then_the_mapping() {
        // Room for the matrix and part of the caches: the caches stay at SQLite's default and
        // the rest is mapped.
        let plan = plan_allowance(300 * MIB + 16 * MIB, 300 * MIB, 1024 * MIB);
        assert_eq!(plan.matrix, 300 * MIB);
        assert_eq!(plan.cache_kib, DEFAULT_CACHE_KIB);
        assert_eq!(plan.mmap, 16 * MIB);

        // No vectors: caches, then the whole file when it fits.
        let plan = plan_allowance(1024 * MIB, 0, 12 * MIB);
        assert_eq!(plan.matrix, 0);
        assert_eq!(plan.cache_kib, CACHE_KIB);
        assert_eq!(plan.mmap, 12 * MIB);
        assert_eq!(plan.total(), 44 * MIB);
    }

    #[test]
    fn an_allowance_never_exceeds_its_budget() {
        for budget in [
            0,
            1,
            31 * MIB,
            32 * MIB,
            33 * MIB,
            299 * MIB,
            333 * MIB,
            4096 * MIB,
        ] {
            for matrix in [0, MIB, 300 * MIB] {
                for file in [0, 12 * MIB, 1024 * MIB] {
                    let plan = plan_allowance(budget, matrix, file);
                    assert!(plan.total() <= budget, "{budget} {matrix} {file}: {plan:?}");
                }
            }
        }
    }

    #[test]
    fn a_zero_total_gives_nothing_extra() {
        let plan = plan_allowance(0, 300 * MIB, 1024 * MIB);
        assert_eq!(
            plan,
            Allowance {
                matrix: 0,
                cache_kib: DEFAULT_CACHE_KIB,
                mmap: 0
            }
        );
        assert_eq!(plan.total(), 0);
    }

    fn share(used: u64, idle: bool, age: u64, now: Instant) -> Share {
        Share {
            used: used * MIB,
            idle,
            last_used: now - Duration::from_secs(age),
        }
    }

    /// Repos table: total 1024, A (700, idle) open, B wants 600: A is closed.
    #[test]
    fn an_idle_repository_closes_for_one_that_needs_its_memory() {
        let now = Instant::now();
        let open = [share(700, true, 10, now)];
        assert_eq!(plan_evictions(1024 * MIB, 600 * MIB, &open), vec![0]);
        // B fits beside A: nothing closes.
        assert!(plan_evictions(1024 * MIB, 300 * MIB, &open).is_empty());
    }

    #[test]
    fn idle_repositories_close_least_recently_used_first_and_only_as_many_as_needed() {
        let now = Instant::now();
        let open = [
            share(300, true, 5, now),
            share(300, true, 50, now),
            share(300, true, 20, now),
        ];
        // 124 free; 400 wanted: the oldest (50 s) closes and leaves 424.
        assert_eq!(plan_evictions(1024 * MIB, 400 * MIB, &open), vec![1]);
        // 700 wanted: the two oldest (724 free).
        assert_eq!(plan_evictions(1024 * MIB, 700 * MIB, &open), vec![1, 2]);
        // More than the total: everything idle closes.
        assert_eq!(plan_evictions(1024 * MIB, 5000 * MIB, &open), vec![1, 2, 0]);
    }

    /// A busy repository is never closed; the newcomer gets what is left (it is never refused).
    #[test]
    fn busy_repositories_stay_open() {
        let now = Instant::now();
        let open = [share(700, false, 100, now), share(200, true, 1, now)];
        assert_eq!(plan_evictions(1024 * MIB, 600 * MIB, &open), vec![1]);
        let open = [share(1024, false, 100, now)];
        assert!(plan_evictions(1024 * MIB, 600 * MIB, &open).is_empty());
    }

    /// Only idle repositories whose last use is at least the idle time ago are released; a busy
    /// one is kept however old its last use.
    #[test]
    fn idle_release_takes_only_repositories_idle_long_enough() {
        let now = Instant::now();
        let five = Duration::from_secs(300);
        let open = [
            share(10, true, 299, now),
            share(10, true, 300, now),
            share(10, false, 900, now),
            share(10, true, 900, now),
        ];
        assert_eq!(plan_idle_releases(now, five, &open), vec![1, 3]);
        // 601 s earlier the oldest had been idle 299 s and the others not yet used.
        assert!(plan_idle_releases(now - Duration::from_secs(601), five, &open).is_empty());
    }
}
