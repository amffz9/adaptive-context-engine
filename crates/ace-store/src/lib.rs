//! Store (boundary part: SQLite). Calls nothing but `ace-core`.
//!
//! Skeleton only. Milestone 1 adds the schema, the bulk build and the read queries.

use std::path::Path;

/// The index for one root.
#[derive(Debug)]
pub struct Store {
    _private: (),
}

impl Store {
    /// Opens (creating if needed) the index file at `path`.
    pub fn open(path: &Path) -> std::io::Result<Store> {
        let _ = path;
        unimplemented!("milestone 1: store")
    }
}
