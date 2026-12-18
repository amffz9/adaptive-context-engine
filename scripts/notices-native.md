## Bundled native components

Binary archives include dependency license texts and Microsoft's ONNX Runtime notices in `DEPENDENCY-LICENSES.txt`.

| Component | Where it comes from | License |
|---|---|---|
| ONNX Runtime 1.31.0 | Statically linked from the `ort-sys` distribution | MIT and bundled third-party notices |
| DirectML (Windows) | Optional system library, excluded from the archive | Microsoft terms |
| SQLite | Amalgamation compiled by `libsqlite3-sys` (`bundled`) | Public domain |
| tree-sitter runtime | `tree-sitter` crate | MIT |
| tree-sitter grammars (bash, c-sharp, cpp, css, go, html, java, javascript, json, kotlin-ng, php, python, rust, scss, svelte-ng, typescript) | Grammar crates listed below; `tree-sitter-scss` is a patched copy with its MIT license in `vendor/tree-sitter-scss/LICENSE` | MIT |
| Tokenizers: `esaxx-rs` (C++ suffix-array code), `spm_precompiled`, `tokenizers` | Hugging Face | Apache-2.0 |
| OpenSSL (Linux builds only, through `native-tls`) | System library | Apache-2.0 (OpenSSL 3) |
| Microsoft Visual C++ runtime (Windows) | Not shipped; a documented prerequisite | Microsoft redistributable terms |
| Embedding models | Downloaded at run time by the user, never shipped | Per model card (arctic-xs: Apache-2.0; bge-small-en-v1.5: MIT; check before relying on this) |

### Additional license information

- `ring` is `Apache-2.0 AND ISC` and its sources also carry BoringSSL/OpenSSL-derived code under
  those terms; it is a permissive but attribution-heavy case (rustls on Linux/macOS builds only).
- `webpki-roots` / `webpki-root-certs` are `CDLA-Permissive-2.0` (permissive data license for the
  CA bundle). `notify` is `CC0-1.0`. `r-efi` offers `LGPL-2.1-or-later` only as one alternative of
  an `OR` expression (UEFI targets; not used by ace).
- No Rust crate in the dependency graph is copyleft-only or without a declared license.
