//! How one repository's share of the memory total is spent (section 5 of the plan).

use crate::repos::{CACHE_KIB, DEFAULT_CACHE_KIB, POOLED};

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

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn the_matrix_comes_first_then_caches_then_the_mapping() {
        // CppCorpus-like: a 300 MiB matrix, a 1 GiB file, a 1024 MiB total.
        let plan = plan_allowance(1024 * MIB, 300 * MIB, 1024 * MIB);
        assert_eq!(plan.matrix, 300 * MIB);
        assert_eq!(plan.cache_kib, CACHE_KIB);
        assert_eq!(plan.mmap, (1024 - 300 - 32) * MIB);
        assert_eq!(plan.total(), 1024 * MIB);

        // A 256 MiB total cannot keep the matrix: caches and a mapping only.
        let plan = plan_allowance(256 * MIB, 300 * MIB, 1024 * MIB);
        assert_eq!(plan.matrix, 0);
        assert_eq!(plan.cache_kib, CACHE_KIB);
        assert_eq!(plan.mmap, 224 * MIB);

        // The mapping never exceeds the file.
        let plan = plan_allowance(1024 * MIB, 0, 12 * MIB);
        assert_eq!(plan.mmap, 12 * MIB);
        assert_eq!(plan.total(), 44 * MIB);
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
}
