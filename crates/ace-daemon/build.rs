//! Emits the cfg `ace_inherit_handles` when the compiler is Rust 1.101 or newer: the first release
//! whose std has a stable `std::os::windows::process::CommandExt::inherit_handles`. Windows starts
//! daemons only with it (the Launcher's trampoline must hold none of the client's handles, plan
//! step 2.5); an older compiler builds the same code with Windows auto-start off.
//!
//! The version is read from `$RUSTC --version` (`rustc 1.101.0-beta.2 (…)`). A 1.101 nightly from
//! before the stabilisation would claim the cfg and fail to build; stable and beta never do.

use std::ffi::OsString;
use std::process::Command;

/// The first Rust release with a stable `CommandExt::inherit_handles`.
const INHERIT_HANDLES: Version = Version {
    major: 1,
    minor: 101,
};

/// A compiler's release, as far as the check needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    major: u32,
    minor: u32,
}

impl Version {
    /// The release in `rustc --version` output: `rustc 1.101.0-beta.2 (63931fb6b 2026-11-12)`.
    fn parse(text: &str) -> Option<Version> {
        let release = text.strip_prefix("rustc ")?.split_whitespace().next()?;
        let mut numbers = release.split(['.', '-']);
        Some(Version {
            major: numbers.next()?.parse().ok()?,
            minor: numbers.next()?.parse().ok()?,
        })
    }
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=RUSTC");
    println!("cargo::rustc-check-cfg=cfg(ace_inherit_handles)");
    if compiler().is_some_and(|version| version >= INHERIT_HANDLES) {
        println!("cargo::rustc-cfg=ace_inherit_handles");
    }
}

/// The compiler cargo builds this crate with.
#[expect(
    clippy::disallowed_methods,
    reason = "a build script takes the compiler cargo names in its environment"
)]
fn rustc() -> OsString {
    std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into())
}

/// The release of that compiler, or `None` when it cannot be asked.
fn compiler() -> Option<Version> {
    let output = Command::new(rustc()).arg("--version").output().ok()?;
    Version::parse(&String::from_utf8(output.stdout).ok()?)
}
