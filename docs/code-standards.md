# Code standards

These rules cover the Rust workspace (`crates/`, `xtask/`).

A rule is listed under "Enforced" only if CI fails when it is broken. Everything under
"Conventions" is checked in review.

## Enforced

CI runs these on Linux, Windows and macOS, and they must pass before a merge:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The lint levels are in `[workspace.lints]` in `Cargo.toml`, the thresholds are in `clippy.toml`,
and the per-crate lints are at the top of each `lib.rs` and of `ace-cli`'s `main.rs`.

| Rule | Lint | Applies to |
| --- | --- | --- |
| No `unsafe` | `unsafe_code = "forbid"` | everything |
| Public types implement `Debug` | `missing_debug_implementations` | everything |
| No `unwrap`, `expect` or `panic!` outside tests | `clippy::unwrap_used`, `expect_used`, `panic` | the six crates under `crates/` |
| Library crates do not print | `clippy::print_stdout`, `print_stderr` | every crate except `ace-cli` and `xtask` |
| No `dbg!`, `todo!` or `unimplemented!` | `clippy::dbg_macro`, `todo`, `unimplemented` | everything |
| Every suppression gives a reason | `clippy::allow_attributes_without_reason` | everything |
| Functions are at most 100 lines | `clippy::too_many_lines` | everything |
| Functions take at most 7 parameters | `clippy::too_many_arguments` | everything |
| Paths are not qualified more than needed | `unused_qualifications` | everything |

### Suppressing a lint

Use `#[expect(lint, reason = "...")]` on the smallest item that needs it. `expect` fails the build
once the code no longer triggers the lint, so a suppression cannot outlive its cause. Use
`#[allow(lint, reason = "...")]` only where the lint fires on some platforms or feature sets and
not others.

The functions that were already over a limit when the limits were set carry an `#[expect]` whose
reason says so. Do not add to that list: split a new function instead, and when you change one of
the marked functions in a substantial way, split it and remove the marker.

## Conventions

### One definition per helper

Before writing a small helper, search for it (`ace search <name>`, `ace query <what it does>`).
A helper needed by more than one module lives in one place:

- JavaScript-compatible text behaviour (whitespace, trimming, UTF-16 lengths, code-point ordering)
  is in `ace_core::text`.
- Name and path normalisation (including `fold_path`) is in `ace_core::relevance`; the
  millisecond clock is `ace_core::now_ms`.
- The engine's error constructors (`internal`, `usage`, `store_error`) are in
  `ace_engine::errors`.

Two implementations of the same helper are a defect even when both are correct, because a later
fix reaches only one of them.

### Errors

- A library function returns a typed error (`CliError`, `StoreError`, `EmbedError`), not
  `Result<_, String>`. Convert to text at the point where the message is shown.
- Do not turn a typed error into a string to cross a crate boundary; add a variant or a `From`
  implementation.
- A condition that cannot occur is still returned as `ErrorCode::Internal`, not panicked on. Where
  the type system can rule the condition out (a separate enum, a narrower type), prefer that.

### Numeric conversions

- Widening uses `From` (`u64::from(x)`), never `as`.
- Narrowing or sign-changing conversions use `try_from` with an explicit fallback, or `as` with a
  comment that says why the value fits.
- Subtraction on unsigned values is guarded or uses `saturating_sub` / `checked_sub`.

### Function shape

- A function that needs more than seven parameters takes a struct of options instead.
- Read environment variables in one place per crate and pass the values down; do not call
  `std::env::var` from the middle of a computation.
- No process-wide mutable state (`static` with interior mutability, thread-locals).

### Output compatibility

Text and JSON output are an interface: agents and scripts parse them. Hand-written `Display`
implementations and the key order of JSON objects exist for that reason; do not replace them with
derived or library equivalents without checking the output is unchanged.

A pure refactor leaves output unchanged. A change that alters output is recorded in
`CHANGELOG.md`, and the recordings it affects are re-recorded and the diff reviewed:

- `ACE_BLESS=1 cargo test -p ace-lang --test golden -- --test-threads=1` for the parser goldens
  (`tests/golden/parse/`, `crates/ace-lang/tests/inline_goldens.jsonl`).
- `ACE_BLESS=1 cargo test -p ace-cli --test query` and `--test embed_golden` for the recorded
  query and embeddings runs (`crates/ace-cli/tests/fixtures/`).

### Comments

- A comment states what the code does or why. It does not narrate how the code came to be
  (work-package numbers, the name of a removed implementation, a review round).
- Debug statements are left in place unless they print sensitive data.

### Tests

- Tests may `unwrap`, `expect`, `panic!` and print.
- Helpers shared by several test files in a crate go in that crate's `tests/support/` or
  `tests/common/` module rather than being copied.

## Known debt

These exist today and are not yet covered by an enforced rule. Each is a candidate for its own
change.

1. **`Result<_, String>` in 16 signatures**: six in `ace-core/src/embedding.rs`
   (`resolve_embed_model`, `resolve_choice`, `resolve_embed_device`, `resolve_embed_dtype`,
   `parse_positive_integer`, `parse_batch_size`; they build usage messages, and `EmbedError`
   lives above `ace-core`), six in `ace-daemon/src/launcher.rs`, three in `ace-cli` (`daemon.rs`,
   `mcp.rs`) and one in `ace-engine/src/location.rs` (`move_legacy_index`). `ace-embed` is clean.
2. **Untyped command output.** Command modules build `serde_json::Value` by hand. Typed structs
   with `Serialize` would catch key and type mistakes at compile time; key order has to be kept.
3. **Nineteen functions over 100 lines**, marked with `#[expect(clippy::too_many_lines)]`. The
   largest are `extract_symbols` (320), `run_query` (266), `embed_project_with` (235) and
   `cmd_benchmark` (214).
4. **Five functions over seven parameters**, marked with `#[expect(clippy::too_many_arguments)]`;
   `run_bulk`, `run_incremental` and `index_supplied` in `indexer.rs` share most of their
   parameters and could share one context struct.
5. **About 230 `as` casts** flagged by clippy's cast lints (`cast_possible_truncation`,
   `cast_possible_wrap`, `cast_sign_loss`, `cast_precision_loss`). Enable those lints one crate at
   a time once each crate is clean.
6. **`Command` mixes front-end and engine commands**, so `run_with` has an
   `internal("unreachable command")` arm.
7. **`pipeline::run` polls for backpressure** with a 200 µs sleep instead of blocking on a
   condition variable.
8. **Remaining duplication**:
   - `ace_daemon::endpoint::now_ms` returns `u64` from a nanosecond clock; the `i64` one is
     `ace_core::now_ms`.
   - `cmd_benchmark` builds the same failed-row block twice.
   - The `run_env` / `request` / `read_json` test helpers are copied across several test files.
