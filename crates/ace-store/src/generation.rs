//! VectorGeneration: three `meta` rows and the triggers that move them, so a reader can tell
//! inside its own read transaction whether the vector matrix is the one it already has.
//!
//! - `vectorEpoch`: 32 random hex digits, chosen when the triggers are created. An index whose
//!   tables were dropped and recreated, or that was deleted and rebuilt, gets another one.
//! - `vectorLinks`: moved by every insert, replacement or delete of a `symbol_vectors` row,
//!   including deletes that cascade from symbols or files.
//!   A bulk build moves it once instead ([`Store::pause_link_triggers`]).
//! - `vectorContent`: moved by every update or delete of a `vector_cache` row (a new vector is
//!   not in any matrix until a link moves `vectorLinks`).
//!
//! The triggers live in the index, so a writer that never heard of them (an older `ace`, plain
//! SQL) moves the counters too. An index without them has no generation, and a reader must then
//! not keep a matrix.

use crate::{Store, StoreResult};
use std::time::Duration;

/// The generation of an index's vectors. Equal when all three parts are equal.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Generation {
    /// 32 lower-case hex digits.
    pub epoch: String,
    pub links: u64,
    pub content: u64,
}

/// The triggers, created together; `TRIGGER_NAMES` lists them for the presence check.
pub(crate) const TRIGGERS: &str = "
CREATE TRIGGER IF NOT EXISTS vgen_links_ai AFTER INSERT ON symbol_vectors BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'vectorLinks';
END;
CREATE TRIGGER IF NOT EXISTS vgen_links_au AFTER UPDATE ON symbol_vectors BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'vectorLinks';
END;
CREATE TRIGGER IF NOT EXISTS vgen_links_ad AFTER DELETE ON symbol_vectors BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'vectorLinks';
END;
CREATE TRIGGER IF NOT EXISTS vgen_content_au AFTER UPDATE ON vector_cache BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'vectorContent';
END;
CREATE TRIGGER IF NOT EXISTS vgen_content_ad AFTER DELETE ON vector_cache BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'vectorContent';
END;
";

pub(crate) const DROP_TRIGGERS: &str = "
DROP TRIGGER IF EXISTS vgen_links_ai;
DROP TRIGGER IF EXISTS vgen_links_au;
DROP TRIGGER IF EXISTS vgen_links_ad;
DROP TRIGGER IF EXISTS vgen_content_au;
DROP TRIGGER IF EXISTS vgen_content_ad;
";

/// The three link triggers, which a bulk build drops while it deletes and relinks every
/// `symbol_vectors` row: firing once per row they cost it two `meta` updates per symbol (9% of a
/// rebuild of this repository, step 1.9).
const DROP_LINK_TRIGGERS: &str = "
DROP TRIGGER vgen_links_ai;
DROP TRIGGER vgen_links_au;
DROP TRIGGER vgen_links_ad;
";

/// Moves `vectorLinks` once, for all the link changes of a bulk build.
const MOVE_LINKS: &str =
    "UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'vectorLinks'";

/// How many of the five triggers exist.
const TRIGGER_COUNT: &str = "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name IN \
     ('vgen_links_ai', 'vgen_links_au', 'vgen_links_ad', 'vgen_content_au', 'vgen_content_ad')";

/// The three rows and the trigger count, in one statement (one snapshot).
const READ: &str = "SELECT \
     (SELECT value FROM meta WHERE key = 'vectorEpoch'), \
     (SELECT value FROM meta WHERE key = 'vectorLinks'), \
     (SELECT value FROM meta WHERE key = 'vectorContent'), \
     (SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name IN \
       ('vgen_links_ai', 'vgen_links_au', 'vgen_links_ad', 'vgen_content_au', 'vgen_content_ad'))";

/// A new epoch and both counters at 0.
const SET_ROWS: &str = "
INSERT OR REPLACE INTO meta (key, value) VALUES ('vectorEpoch', lower(hex(randomblob(16))));
INSERT OR REPLACE INTO meta (key, value) VALUES ('vectorLinks', '0');
INSERT OR REPLACE INTO meta (key, value) VALUES ('vectorContent', '0');
";

const ALL_TRIGGERS: i64 = 5;

/// One row of `READ`.
struct Stored {
    epoch: Option<String>,
    links: Option<String>,
    content: Option<String>,
    triggers: i64,
}

impl Store {
    fn generation_triggers(&self) -> StoreResult<i64> {
        Ok(self.conn.query_row(TRIGGER_COUNT, [], |row| row.get(0))?)
    }

    /// Creates the triggers and the rows (a new epoch, counters at 0) inside the caller's
    /// transaction. Any partial set of triggers is replaced.
    pub(crate) fn create_generation(&self) -> StoreResult<()> {
        self.conn.execute_batch(DROP_TRIGGERS)?;
        self.conn.execute_batch(SET_ROWS)?;
        self.conn.execute_batch(TRIGGERS)?;
        Ok(())
    }

    /// `ensure`: when the triggers are missing, creates them with a new epoch in one transaction.
    /// An index that has them is not written. A failure (a read-only index, a busy writer) leaves
    /// the index without a generation; the open still succeeds.
    pub(crate) fn ensure_generation(&self) {
        if self.generation_triggers().ok() == Some(ALL_TRIGGERS) {
            return;
        }
        // Never wait for another writer here: without the lock at once, the index simply has no
        // generation until a later open.
        let _ = self.conn.busy_timeout(Duration::ZERO);
        let begun = self.conn.execute_batch("BEGIN IMMEDIATE");
        let _ = self.conn.busy_timeout(crate::BUSY_TIMEOUT);
        if begun.is_err() {
            return;
        }
        let result = (|| -> StoreResult<()> {
            if self.generation_triggers()? != ALL_TRIGGERS {
                self.conn.flush_prepared_statement_cache();
                self.create_generation()?;
            }
            Ok(())
        })();
        let _ = self.finish_transaction(result);
    }

    /// Inside a bulk build's transaction: drops the link triggers when the index has all five,
    /// and says whether it did. [`Store::resume_link_triggers`] puts them back before the
    /// commit; a rollback restores them with everything else, so no other connection ever sees
    /// the index without them.
    pub(crate) fn pause_link_triggers(&self) -> StoreResult<bool> {
        if self.generation_triggers()? != ALL_TRIGGERS {
            return Ok(false);
        }
        self.conn.execute_batch(DROP_LINK_TRIGGERS)?;
        Ok(true)
    }

    /// Ends [`Store::pause_link_triggers`]: moves `vectorLinks` once and creates the dropped
    /// triggers again.
    pub(crate) fn resume_link_triggers(&self) -> StoreResult<()> {
        self.conn.execute_batch(MOVE_LINKS)?;
        self.conn.execute_batch(TRIGGERS)?;
        Ok(())
    }

    /// The generation as the caller's transaction sees it: `None` when the index has no
    /// generation (triggers or rows missing, a counter unreadable).
    pub fn vector_generation(&self) -> StoreResult<Option<Generation>> {
        let stored = self.stmt(READ)?.query_row([], |row| {
            Ok(Stored {
                epoch: row.get(0)?,
                links: row.get(1)?,
                content: row.get(2)?,
                triggers: row.get(3)?,
            })
        })?;
        let (Some(epoch), Some(links), Some(content), ALL_TRIGGERS) =
            (stored.epoch, stored.links, stored.content, stored.triggers)
        else {
            return Ok(None);
        };
        let (Ok(links), Ok(content)) = (links.parse::<u64>(), content.parse::<u64>()) else {
            return Ok(None);
        };
        Ok(Some(Generation {
            epoch,
            links,
            content,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_the_trigger_text() {
        for key in ["vectorLinks", "vectorContent"] {
            assert_eq!(
                TRIGGERS.matches(&format!("key = '{key}'")).count(),
                if key == "vectorLinks" { 3 } else { 2 }
            );
            assert!(SET_ROWS.contains(key));
        }
        assert!(SET_ROWS.contains("vectorEpoch"));
        assert_eq!(TRIGGERS.matches("CREATE TRIGGER").count(), 5);
        assert_eq!(DROP_TRIGGERS.matches("DROP TRIGGER").count(), 5);
    }
}
