//! Discovery, Indexer, Ranking, Inspection and Commands.
//!
//! Commands know nothing about the terminal: a typed request goes in, an envelope comes out.
//! Skeleton only. Milestone 1 adds the first commands.

/// Exit codes shared with the Node build (`0` ok through `5`); the front end maps envelopes to these.
pub const EXIT_OK: i32 = 0;
