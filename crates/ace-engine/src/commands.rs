//! One function per command: typed request in, envelope out. Packet P9.
//! Contract: `plans/rust-port/contracts/indexer-commands.md`.

use crate::indexer::IndexHooks;
use ace_core::envelope::{CliError, Envelope};
use ace_core::request::Request;
use std::path::Path;

/// Runs one parsed request against the index for the resolved root.
pub fn run(
    request: &Request,
    cwd: &Path,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let _ = (request, cwd, hooks);
    unimplemented!("packet P9")
}
