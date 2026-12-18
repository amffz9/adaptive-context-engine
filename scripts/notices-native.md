## Bundled native components

These are compiled into `ace` or shipped beside it. Entries marked "check" were not verified
against upstream license files in the release process and need an owner's eye before distribution.

| Component | Where it comes from | License |
|---|---|---|
| ONNX Runtime (static library, with DirectML execution provider on Windows) | Prebuilt binaries downloaded by the `ort-sys` build script (pyke.io distribution of Microsoft ONNX Runtime) | MIT. The prebuilt library statically includes ONNX Runtime's own third-party code (protobuf, abseil, Eigen, re2 and others, listed in ONNX Runtime's `ThirdPartyNotices.txt`): check that file for the version in `ort-sys` before distributing. |
| `DirectML.dll` 1.15.4 (Windows archives only, optional at run time) | Copied from the `ort-sys` binary distribution | Microsoft redistributable under the DirectML license terms (not an OSI license): check the terms permit redistribution in your release channel, or drop the file from the archive (ace then uses the DirectML in `System32`, or the CPU). |
| SQLite | Amalgamation compiled by `libsqlite3-sys` (`bundled`) | Public domain |
| tree-sitter runtime | `tree-sitter` crate | MIT |
| tree-sitter grammars (bash, c-sharp, cpp, css, go, html, java, javascript, json, kotlin-ng, php, python, rust, scss, svelte-ng, typescript) | Grammar crates listed below; `tree-sitter-scss` is a patched copy in `vendor/tree-sitter-scss` | MIT |
| Tokenizers: `esaxx-rs` (C++ suffix-array code), `spm_precompiled`, `tokenizers` | Hugging Face | Apache-2.0 |
| OpenSSL (Linux builds only, through `native-tls`) | System library | Apache-2.0 (OpenSSL 3) |
| Microsoft Visual C++ runtime (Windows) | Not shipped; a documented prerequisite | Microsoft redistributable terms |
| Embedding models | Downloaded at run time by the user, never shipped | Per model card (arctic-xs: Apache-2.0; bge-small-en-v1.5: MIT; check before relying on this) |

### Items that need an owner's decision

- The root `LICENSE` names "amffz9" as copyright holder as a placeholder; confirm it.
- `vendor/tree-sitter-scss` declares `license = "MIT"` in its `Cargo.toml` but carries no upstream
  license file; add the upstream `LICENSE` to the vendored directory.
- `ring` is `Apache-2.0 AND ISC` and its sources also carry BoringSSL/OpenSSL-derived code under
  those terms; it is a permissive but attribution-heavy case (rustls on Linux/macOS builds only).
- `webpki-roots` / `webpki-root-certs` are `CDLA-Permissive-2.0` (permissive data license for the
  CA bundle). `notify` is `CC0-1.0`. `r-efi` offers `LGPL-2.1-or-later` only as one alternative of
  an `OR` expression (UEFI targets; not used by ace).
- No Rust crate in the dependency graph is copyleft-only or without a declared license.
