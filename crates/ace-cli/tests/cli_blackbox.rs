//! `ace` end to end on small projects and the web fixture.

mod support;

use std::process::Command;
use support::{Out, Scratch};

const WIDGET_JS: &str = "function Widget() {}\nWidget.prototype.mount = (node) => node;\n";

/// True when a line of `text` is indented and starts with `prefix` after the indentation.
fn indented_starts_with(text: &str, prefix: &str) -> bool {
    text.lines().any(|line| {
        let body = line.trim_start();
        body.len() < line.len() && body.starts_with(prefix)
    })
}

/// True when a line of `text` is indented and equals `wanted` after the indentation.
fn indented_equals(text: &str, wanted: &str) -> bool {
    text.lines().any(|line| {
        let body = line.trim_start();
        body.len() < line.len() && body == wanted
    })
}

fn has_line_starting(text: &str, prefix: &str) -> bool {
    text.lines().any(|line| line.starts_with(prefix))
}

fn assert_contains(out: &Out, wanted: &str) {
    assert!(
        out.stdout.contains(wanted),
        "missing {wanted:?} in:\n{}",
        out.stdout
    );
}

fn assert_lacks(out: &Out, unwanted: &str) {
    assert!(
        !out.stdout.contains(unwanted),
        "unexpected {unwanted:?} in:\n{}",
        out.stdout
    );
}

#[test]
fn ace_inspect_surfaces_html_and_scss_symbols_end_to_end() {
    let scratch = Scratch::with_fixture("cli-web", "web-project");

    let html = scratch.ace(&["inspect", "src/index.html", "--level", "L0"]);
    assert_contains(&html, "element #app");
    assert_contains(&html, "component hero-banner");

    let scss = scratch.ace(&["inspect", "src/styles.scss", "--level", "L1"]);
    assert_contains(&scss, "@mixin button-base");
    assert!(support::has_line(&scss.stdout, ".btn"), "{}", scss.stdout);
}

#[test]
fn ace_search_finds_fixture_php_symbols() {
    let scratch = Scratch::with_fixture("cli-php", "web-project");

    let result = scratch.ace(&["search", "helper"]);
    assert!(
        support::has_located_with(&result.stdout, "api/index.php", "function helper"),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_locate_finds_exact_basenames_before_extension_only_noise() {
    let scratch = Scratch::with_files(
        "cli-locate",
        &[
            ("auth.ts", "export function login() {}\n"),
            ("parser.ts", "export function parse() {}\n"),
            ("widget.ts", "export function mount() {}\n"),
        ],
    );

    let result = scratch.ace(&["locate", "auth.ts"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.stdout.starts_with("auth.ts\n"), "{}", result.stdout);
    assert!(!result.lines().contains(&"parser.ts"), "{}", result.stdout);
}

#[test]
fn ace_locate_and_inspect_include_newly_supported_non_ts_extensions() {
    let scratch = Scratch::with_files(
        "cli-extensions",
        &[
            (
                "schema.sql",
                "CREATE TABLE users (id INTEGER PRIMARY KEY);\n",
            ),
            ("config.yaml", "name: ace\nmode: test\n"),
            (
                "widget.ts",
                "export class Widget {\n  mount(): void {}\n}\n",
            ),
        ],
    );

    let locate = scratch.ace(&["locate", "schema.sql"]);
    assert_eq!(locate.code, Some(0), "{}", locate.stderr);
    assert!(locate.lines().contains(&"schema.sql"), "{}", locate.stdout);

    let yaml = scratch.ace(&["inspect", "config.yaml", "--level", "L3"]);
    assert_eq!(yaml.code, Some(0), "{}", yaml.stderr);
    assert_contains(&yaml, "name: ace");

    let ts = scratch.ace(&["inspect", "widget.ts", "--level", "L1"]);
    assert_eq!(ts.code, Some(0), "{}", ts.stderr);
    assert_contains(&ts, "class Widget");
    assert_contains(&ts, "mount(): void");
}

#[test]
fn ace_locate_uses_from_to_bias_ambiguous_basenames() {
    let scratch = Scratch::with_files(
        "cli-from",
        &[
            ("src/auth/index.ts", "export function login() {}\n"),
            ("src/ui/index.ts", "export function render() {}\n"),
        ],
    );

    let result = scratch.ace(&["locate", "index.ts", "--from", "src/auth"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stdout.starts_with("src/auth/index.ts\n"),
        "{}",
        result.stdout
    );
    assert!(
        result.lines().contains(&"src/ui/index.ts"),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_auto_detects_the_git_root_from_a_subdirectory() {
    let scratch = Scratch::with_files(
        "cli-git-root",
        &[("src/app.ts", "export function mountApp() {}\n")],
    );
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&scratch.root)
        .status()
        .expect("runs git");
    assert!(init.success(), "git init failed");

    let cwd = scratch.path("src");
    let result = scratch.ace_in(
        &cwd,
        &["inspect", "src/app.ts", "--level", "L0", "--json"],
        &[],
    );

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_contains(&result, "mountApp");
    assert_eq!(
        result.json()["root"].as_str().expect("root"),
        scratch.root.to_string_lossy()
    );
    assert!(!scratch.path("src/.ace-index.db").exists());
    assert!(!scratch.path("src/.ace.db").exists());
    assert!(!scratch.path("src/.ace").exists());
}

#[test]
fn ace_resolves_root_before_ace_root_and_cwd() {
    let scratch = Scratch::with_files(
        "cli-root-order",
        &[("src/app.ts", "export function mountApp() {}\n")],
    );
    std::fs::create_dir_all(scratch.path("api")).expect("mkdir api");

    let cwd = scratch.path("src");
    let root = scratch.root.to_string_lossy().into_owned();
    let api = scratch.path("api");
    let result = scratch.ace_in(
        &cwd,
        &["inspect", "src/app.ts", "--level", "L0", "--root", &root],
        &[("ACE_ROOT", &api)],
    );

    assert_contains(&result, "function mountApp");
}

#[test]
fn ace_search_drops_deleted_files_from_the_cached_index() {
    let scratch = Scratch::with_files(
        "cli-deleted",
        &[("api/index.js", "function helper() {\n  return 1;\n}\n")],
    );

    let initial = scratch.ace(&["search", "helper"]);
    assert!(
        support::has_located_with(&initial.stdout, "api/index.js", "function helper"),
        "{}",
        initial.stdout
    );

    std::fs::rename(
        scratch.path("api/index.js"),
        scratch.path("api/index.js.bak"),
    )
    .expect("rename");

    let after_delete = scratch.ace(&["search", "helper"]);
    assert_eq!(after_delete.code, Some(3), "{}", after_delete.stdout);
    assert!(
        !support::has_located_with(&after_delete.stdout, "api/index.js", "function helper"),
        "{}",
        after_delete.stdout
    );
    assert_contains(&after_delete, "No symbols matching \"helper\" found.");

    let after_reload = scratch.ace(&["search", "helper"]);
    assert_eq!(after_reload.code, Some(3), "{}", after_reload.stdout);
    assert_contains(&after_reload, "No symbols matching \"helper\" found.");
}

#[test]
fn ace_ls_only_returns_files_within_the_requested_directory() {
    let scratch = Scratch::with_files(
        "cli-ls-dir",
        &[
            ("src/a.ts", "export function a() {}\n"),
            ("src-other/b.ts", "export function b() {}\n"),
        ],
    );

    let result = scratch.ace(&["ls", "src"]);
    assert!(
        has_line_starting(&result.stdout, "src/a.ts"),
        "{}",
        result.stdout
    );
    assert!(
        !has_line_starting(&result.stdout, "src-other/b.ts"),
        "{}",
        result.stdout
    );
}

#[test]
fn ace_ls_tree_shows_nested_directory_structure() {
    let scratch = Scratch::with_files(
        "cli-ls-tree",
        &[
            ("src/auth/login.ts", "export function login() {}\n"),
            ("src/ui/button.ts", "export function render() {}\n"),
            ("lib/utils.ts", "export function hash() {}\n"),
        ],
    );

    let tree = scratch.ace(&["ls", "--tree"]);
    assert_eq!(tree.code, Some(0), "{}", tree.stderr);
    let out = &tree.stdout;
    assert!(out.lines().any(|line| line == "lib/"), "{out}");
    assert!(indented_starts_with(out, "utils.ts"), "{out}");
    assert!(out.lines().any(|line| line == "src/"), "{out}");
    assert!(indented_equals(out, "auth/"), "{out}");
    assert!(indented_starts_with(out, "login.ts"), "{out}");
    assert!(indented_equals(out, "ui/"), "{out}");
    assert!(indented_starts_with(out, "button.ts"), "{out}");

    // Without --tree, flat listing should not show subdirectory files
    let flat = scratch.ace(&["ls", "lib"]);
    assert_eq!(flat.code, Some(0), "{}", flat.stderr);
    assert!(
        has_line_starting(&flat.stdout, "lib/utils.ts"),
        "{}",
        flat.stdout
    );
    assert!(!has_line_starting(&flat.stdout, "src/"), "{}", flat.stdout);
}

#[test]
fn ace_ls_shows_token_counts_for_unparsed_files_and_skips_binaries() {
    let scratch = Scratch::with_files(
        "cli-ls-tokens",
        &[
            ("a.ts", "export function a() {}\n"),
            ("README.md", "# Notes\n\nSome project notes.\n"),
        ],
    );
    scratch.write_bytes("logo.png", &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x0d, 0x0a]);

    let result = scratch.ace(&["ls"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let out = &result.stdout;
    assert!(
        support::has_line_digits_between(out, "a.ts  (1 symbols, ~", " tokens)"),
        "{out}"
    );
    assert!(
        support::has_line_digits_between(out, "README.md  (~", " tokens, no symbols)"),
        "{out}"
    );
    assert!(!out.contains("logo.png"), "{out}");
}

#[test]
fn ace_stats_separates_raw_unparsed_files_from_parsed_files() {
    let scratch = Scratch::with_files(
        "cli-stats",
        &[
            ("a.ts", "export function a() {}\n"),
            ("README.md", "# Notes\n"),
            (".env", "API_KEY=secret\n"),
        ],
    );
    scratch.write_bytes("logo.png", &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x0d, 0x0a]);

    let result = scratch.ace(&["stats"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let out = &result.stdout;
    // Dot files are skipped like every other dot path; binaries are skipped entirely.
    assert!(out.contains("Files indexed: 2"), "{out}");
    assert!(out.contains(".ts: 1 files"), "{out}");
    assert!(
        !support::has_digits_between(out, ".md: ", " files"),
        "{out}"
    );
    assert!(
        support::has_digits_between(out, "Other files (no symbols): 1 files, ~", " tokens"),
        "{out}"
    );
}

#[test]
fn ace_locate_exact_requires_an_exact_path_or_basename_match() {
    let scratch = Scratch::with_files(
        "cli-locate-exact",
        &[("src-auth.ts", "export function auth() {}\n")],
    );

    let result = scratch.ace(&["locate", "src-auth", "--exact"]);
    assert_eq!(result.code, Some(4), "{}", result.stdout);
    assert_contains(&result, "No indexed files matching \"src-auth\" found.");
}

#[test]
fn ace_refs_finds_ts_re_export_references() {
    let scratch = Scratch::with_files(
        "cli-reexport",
        &[
            ("foo.ts", "export function foo() {}\n"),
            ("index.ts", "export { foo } from \"./foo\"\n"),
        ],
    );

    let result = scratch.ace(&["refs", "foo"]);
    assert_contains(&result, "Definitions:");
    assert!(
        support::has_located_at(&result.stdout, "foo.ts:1", |rest| {
            rest.starts_with("function foo") || rest.starts_with("export function foo")
        }),
        "{}",
        result.stdout
    );
    assert_contains(
        &result,
        "Imports (1 in 1 file):
  index.ts
    1: export { foo } from \"./foo\"
",
    );
}

#[test]
fn ace_refs_lists_ts_member_accesses_under_member_references() {
    let scratch = Scratch::with_files(
        "cli-members",
        &[(
            "svc.ts",
            "class Svc { refresh() {} }\nexport function run(svc: Svc) { svc.refresh(); }\n",
        )],
    );

    let result = scratch.ace(&["refs", "refresh", "--exact"]);
    assert_contains(&result, "Definitions:");
    assert_contains(
        &result,
        "Member references (1 in 1 file):
  svc.ts
    2: export function run(svc: Svc) { svc.refresh(); }  [in run]
",
    );

    let json = scratch.ace(&["refs", "refresh", "--exact", "--json"]);
    let envelope = json.json();
    let members = envelope["data"]["members"].as_array().expect("members");
    assert!(
        members
            .iter()
            .any(|m| m["kind"] == "member" && m["name"] == "refresh"),
        "{members:?}"
    );
}

#[test]
fn ace_refs_finds_go_import_references() {
    let scratch = Scratch::with_files(
        "cli-go",
        &[(
            "main.go",
            "package main\nimport \"fmt\"\nfunc hello() { fmt.Println(\"x\") }\n",
        )],
    );

    let result = scratch.ace(&["refs", "fmt"]);
    assert_contains(
        &result,
        "Imports (1 in 1 file):
  main.go
    2: import \"fmt\"
",
    );
}

#[test]
fn ace_refs_finds_php_use_references() {
    let scratch = Scratch::with_files(
        "cli-php-use",
        &[("main.php", "<?php\nuse App\\\\Foo;\nfunction x() {}\n")],
    );

    let result = scratch.ace(&["refs", "Foo"]);
    assert_contains(
        &result,
        "Imports (1 in 1 file):\n  main.php\n    2: use App\\\\Foo;\n",
    );
}

#[test]
fn ace_reindex_fully_rebuilds_stale_cached_symbols() {
    let scratch = Scratch::with_files(
        "cli-reindex",
        &[(
            "builtins.js",
            "Array.prototype.sum = function sum() { return 0; };\n",
        )],
    );

    // First run indexes the file
    scratch.ace(&["search", "sum"]);

    // Reindex forces a full rebuild
    let reindex = scratch.ace(&["reindex"]);
    assert_contains(&reindex, "Reindexed 1 files");

    let inspect = scratch.ace(&["inspect", "builtins.js", "--level", "L0"]);
    assert_contains(&inspect, "Symbols with owners not defined in this file:");
    assert_contains(&inspect, "method Array.prototype.sum");
    assert_lacks(&inspect, "[owner not defined in this file:");

    let search = scratch.ace(&["search", "sum"]);
    assert!(
        support::has_located(&search.stdout, "builtins.js", |rest| {
            rest.starts_with("method sum") || support::has_word(rest, "sum")
        }),
        "{}",
        search.stdout
    );
}

#[test]
fn ace_inspect_keeps_unresolved_prototype_owners_visible_at_l1() {
    let scratch = Scratch::with_files(
        "cli-owners",
        &[(
            "builtins.js",
            "Namespace.Widget.prototype.mount = (node) => node;\n",
        )],
    );

    let inspect = scratch.ace(&["inspect", "builtins.js", "--level", "L1"]);
    assert_contains(
        &inspect,
        "Namespace.Widget.prototype.mount = (node) [owner not defined in this file: Namespace.Widget]",
    );
}

#[test]
fn ace_inspect_l2_without_symbols_returns_usage_guidance() {
    let scratch = Scratch::with_files("cli-l2-usage", &[("widget.js", WIDGET_JS)]);

    let inspect = scratch.ace(&["inspect", "widget.js", "--level", "L2"]);
    assert_contains(&inspect, "widget.js  (L2 requires symbol names)");
    assert_contains(
        &inspect,
        "Usage: ace inspect widget.js --level L2 --symbols name1,name2",
    );
    assert_contains(
        &inspect,
        "or: ace inspect widget.js --level L2 --symbol name1 --symbol name2",
    );
    assert_contains(
        &inspect,
        "Tip: use ace inspect widget.js --level L1 to browse signatures first.",
    );
    assert_contains(
        &inspect,
        "Tip: quote shell-special names like '$foo' or '&--primary'.",
    );
    assert_lacks(&inspect, "function Widget()");
}

#[test]
fn ace_inspect_l2_accepts_repeated_symbol_flags() {
    let scratch = Scratch::with_files(
        "cli-l2-repeated",
        &[(
            "widget.js",
            "function Widget() {}\nWidget.prototype.mount = function mount(node) {\n  return node;\n};\nWidget.prototype.unmount = (node) => node;\n",
        )],
    );

    let inspect = scratch.ace(&[
        "inspect",
        "widget.js",
        "--level",
        "L2",
        "--symbol",
        "mount",
        "--symbol",
        "unmount",
    ]);

    assert_contains(&inspect, "targeted read: mount, unmount");
    assert_contains(&inspect, "Widget.prototype.mount = function mount(node)");
    assert_contains(&inspect, "Widget.prototype.unmount = (node) => node;");
}

#[test]
fn ace_inspect_l2_includes_attached_javascript_doc_comments() {
    let scratch = Scratch::with_files(
        "cli-l2-jsdoc",
        &[(
            "widget.js",
            "/**\n * Mount a widget.\n */\nfunction mountWidget(node) {\n  return node;\n}\n",
        )],
    );

    let inspect = scratch.ace(&[
        "inspect",
        "widget.js",
        "--level",
        "L2",
        "--symbol",
        "mountWidget",
    ]);

    assert_contains(&inspect, "/**");
    assert_contains(&inspect, "* Mount a widget.");
    assert_contains(&inspect, "function mountWidget(node)");
}

#[test]
fn ace_inspect_l2_includes_attached_python_doc_comments() {
    let scratch = Scratch::with_files(
        "cli-l2-python",
        &[(
            "helpers.py",
            "# Normalize the incoming name.\n# Keeps punctuation intact.\ndef normalize_name(name):\n    return name\n",
        )],
    );

    let inspect = scratch.ace(&[
        "inspect",
        "helpers.py",
        "--level",
        "L2",
        "--symbol",
        "normalize_name",
    ]);

    assert_contains(&inspect, "# Normalize the incoming name.");
    assert_contains(&inspect, "# Keeps punctuation intact.");
    assert_contains(&inspect, "def normalize_name(name):");
}

#[test]
fn ace_search_and_inspect_support_property_and_kind_filtering() {
    let scratch = Scratch::with_files(
        "cli-kinds",
        &[
            (
                "widget.js",
                "const FOO = 1;\nclass Widget {\n  static SIZE = 3;\n  name = \"x\";\n  mount(node) {\n    return node;\n  }\n}\n",
            ),
            (
                "foo.ts",
                "export const BAR = 2;\nexport class Foo {\n  private x = 3;\n}\n",
            ),
        ],
    );

    let constant_search = scratch.ace(&["search", "BAR", "--kinds", "constant"]);
    assert!(
        support::has_word(&constant_search.stdout, "BAR"),
        "{}",
        constant_search.stdout
    );
    assert_lacks(&constant_search, "property x");

    let property_search = scratch.ace(&["search", "name", "--kinds", "property"]);
    assert!(
        support::has_located(&property_search.stdout, "widget.js", |rest| {
            rest.starts_with("property name") || rest.starts_with("name = \"x\"")
        }),
        "{}",
        property_search.stdout
    );
    assert_lacks(&property_search, "class Widget");

    let inspect = scratch.ace(&[
        "inspect",
        "widget.js",
        "--level",
        "L1",
        "--kinds",
        "property,method",
    ]);
    assert!(
        support::has_line(&inspect.stdout, "static SIZE = 3"),
        "{}",
        inspect.stdout
    );
    assert!(
        support::has_line(&inspect.stdout, "name = \"x\""),
        "{}",
        inspect.stdout
    );
    assert!(
        support::has_line(&inspect.stdout, "mount(node)"),
        "{}",
        inspect.stdout
    );
    assert!(
        !support::has_line(&inspect.stdout, "class Widget"),
        "{}",
        inspect.stdout
    );
}

/// `GIT_DIR` and `GIT_WORK_TREE` from the command's environment decide the root, from any
/// working directory (through a daemon too, whose own environment has neither).
#[test]
fn git_discovery_variables_name_the_root() {
    let scratch = Scratch::with_files("cli-gitdir", &[("a.ts", "export const alpha = 1;\n")]);
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&scratch.root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output();
    let Ok(init) = init else { return }; // git is not installed
    assert!(init.status.success());
    let elsewhere = scratch.base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("elsewhere");
    std::fs::write(elsewhere.join("b.ts"), "export const beta = 1;\n").expect("b.ts");
    let git_dir = scratch.root.join(".git");
    let result = scratch.ace_in(
        &elsewhere,
        &["locate", "a.ts", "--quiet"],
        &[
            ("GIT_DIR", git_dir.as_path()),
            ("GIT_WORK_TREE", scratch.root.as_path()),
        ],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(result.stdout, "a.ts\n");
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
