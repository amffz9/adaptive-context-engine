//! Discovery, Indexer, Ranking, Inspection and Commands.
//!
//! Commands know nothing about the terminal: a typed request goes in, an envelope comes out.

// Library code returns errors and leaves printing to the front end (docs/code-standards.md).
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

pub mod blocked;
pub mod commands;
pub mod discovery;
pub mod embed;
mod errors;
pub mod host;
pub mod indexer;
pub mod inspect_render;
pub mod location;
pub mod maintenance;
mod pipeline;
pub mod platform;
pub mod query;
pub mod ranking;

/// Exit codes (`0` ok through `5`); the front end maps envelopes to these.
pub const EXIT_OK: i32 = 0;
