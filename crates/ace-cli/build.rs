//! Windows (MSVC) only, when ONNX Runtime is linked: the `ace` binary delay-loads the DLLs ONNX
//! Runtime imports, so commands that never embed don't pay for loading them at start (about 5 ms,
//! plan step 4.1). The first embed loads them. `MSVCP140.dll` can't be delay-loaded (LNK1194).
//!
//! A delay-loaded DLL missing at first use is a process exception, so `ace-embed` registers
//! DirectML only when it finds `DirectML.dll` where the loader looks first. The others ship with
//! every supported Windows.
//!
//! Only the `ace` binary gets the arguments (`rustc-link-arg-bin`): tests and other targets link
//! as before, and the embedding worker is that same binary.

/// The DLLs ONNX Runtime 1.31 (pyke's static build) imports that the loader can defer.
const DELAY_LOADED: [&str; 5] = [
    "DirectML.dll",
    "d3d12.dll",
    "dxgi.dll",
    "SETUPAPI.dll",
    "dbghelp.dll",
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if !(target_is_msvc() && ort_linked()) {
        return;
    }
    for dll in DELAY_LOADED {
        println!("cargo::rustc-link-arg-bin=ace=/DELAYLOAD:{dll}");
    }
    println!("cargo::rustc-link-arg-bin=ace=delayimp.lib");
}

/// The target is Windows with the MSVC toolchain (`link.exe` or `lld-link`).
#[expect(
    clippy::disallowed_methods,
    reason = "a build script takes the target from the environment cargo sets"
)]
fn target_is_msvc() -> bool {
    std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
}

/// A feature that links ONNX Runtime is on.
#[expect(
    clippy::disallowed_methods,
    reason = "a build script takes the enabled features from the environment cargo sets"
)]
fn ort_linked() -> bool {
    ["CARGO_FEATURE_EMBED_ORT", "CARGO_FEATURE_EMBED_ORT_CUDA"]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}
