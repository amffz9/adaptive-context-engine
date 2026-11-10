//! Front end: the `ace` binary. Packet P8 owns this crate's sources.

// Stub phase: P8 removes this allow when the modules are wired up.
#![allow(dead_code)]

mod args;
mod help;
mod render;

fn main() {
    eprintln!("ace (Rust port): not implemented yet; see plans/rust-port/00-overview.md");
    std::process::exit(2);
}
