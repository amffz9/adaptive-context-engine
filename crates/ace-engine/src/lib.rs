//! Discovery, Indexer, Ranking, Inspection and Commands.
//!
//! Commands know nothing about the terminal: a typed request goes in, an envelope comes out.
//! The module list is owned by packet C0; packets add modules by asking for them.

pub mod commands;
pub mod discovery;
pub mod embed;
pub mod indexer;
pub mod inspect_render;
pub mod location;
pub mod maintenance;
mod pipeline;
pub mod platform;
pub mod query;
pub mod ranking;

/// Exit codes shared with the Node build (`0` ok through `5`); the front end maps envelopes to these.
pub const EXIT_OK: i32 = 0;
