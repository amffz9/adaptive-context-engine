//! `cargo run -p ace-engine --example maint_cli -- reindex|cache ...`: the maintenance commands
//! through the engine functions, with the oracle's rendering, until `ace-cli` wires them.
//! Reads the process environment and working directory like the real binary would.

#[path = "../tests/support/maint_cli.rs"]
mod maint_cli;

use std::collections::BTreeMap;
use std::io::Write;

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let vars: BTreeMap<String, String> = std::env::vars().collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    let output = maint_cli::run(&argv, &cwd, &vars);
    let _ = std::io::stdout().write_all(output.stdout.as_bytes());
    let _ = std::io::stderr().write_all(output.stderr.as_bytes());
    std::process::exit(output.code);
}
