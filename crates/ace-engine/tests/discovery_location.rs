//! Tests for discovery, stat sweep, content filters, root resolution, index location.
//! The candidate-extension set is passed explicitly (`discover_with`) so these do not depend on
//! the language registry.

#[path = "support/os.rs"]
mod os;
use ace_core::envelope::ErrorCode;
use ace_engine::discovery::{
    FileStat, IgnoreFiles, discover, discover_for, discover_respecting_ignore_files, discover_with,
    global_ignore_file, is_discoverable_path, is_generated_name, looks_binary_bytes,
    looks_binary_text, looks_minified, stat_sweep,
};
use ace_engine::location::{
    Env, GIT_DISCOVERY_VARS, GitProbe, cache_directory, canonical_root, find_git_work_tree,
    has_git_discovery_var, locate_index, resolve_root, root_key, touch_root_metadata, worker_count,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A fresh directory under the cargo test scratch area, removed on drop. Holds the canonical path.
struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Temp {
        let base =
            ace_engine::platform::canonicalize(&std::env::temp_dir()).expect("canonical temp dir");
        let path = base.join(format!(
            "p5-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Temp(ace_engine::platform::canonicalize(&path).expect("canonicalize temp dir"))
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn write(&self, relative: &str, content: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }
    fn mkdir(&self, relative: &str) {
        std::fs::create_dir_all(self.0.join(relative)).expect("mkdir");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn relative(root: &Path, paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| os::slash(p.strip_prefix(root).expect("inside root")))
        .collect()
}

const EXTENSIONS: [&str; 4] = ["ts", "js", "php", "css"];

// ---- discovery ----

#[test]
fn paths_sort_by_code_point() {
    let temp = Temp::new("order");
    // U+FF21 is one UTF-16 unit above the surrogate range; U+1F600 sorts before it by UTF-16 code
    // unit but after it by code point.
    temp.write("a\u{FF21}.ts", "");
    temp.write("a\u{1F600}.ts", "");
    temp.write("aB.ts", "");
    let found = discover_with(temp.path(), &["ts"]).expect("discover");
    assert_eq!(
        relative(temp.path(), &found),
        ["aB.ts", "a\u{FF21}.ts", "a\u{1F600}.ts"]
    );
}

#[test]
fn discover_lists_every_file_whatever_its_extension() {
    let temp = Temp::new("all-files");
    temp.write("a.ts", "");
    temp.write("README.md", "");
    temp.write("Makefile", "");
    temp.write("sub/data.bin", "");
    temp.write("sub/app.min.js", "");
    temp.write(".env", "");
    temp.write("node_modules/x.js", "");
    let found = discover(temp.path()).expect("discover");
    assert_eq!(
        relative(temp.path(), &found),
        ["Makefile", "README.md", "a.ts", "sub/data.bin"]
    );
}

#[test]
fn ignore_aware_discovery_sorts_by_code_point_and_keeps_the_built_in_skips() {
    let temp = Temp::new("ignore-walk");
    temp.write(".git/HEAD", "");
    temp.write(".gitignore", "skip/\n");
    temp.write("a\u{FF21}.ts", "");
    temp.write("a\u{1F600}.ts", "");
    temp.write("aB.ts", "");
    temp.write("a.ts", "");
    temp.write("z/b.ts", "");
    temp.write("skip/c.ts", "");
    temp.write("node_modules/d.ts", "");
    temp.write("x/app.min.js", "");
    let found = discover_respecting_ignore_files(temp.path()).expect("discover");
    assert_eq!(
        relative(temp.path(), &found),
        ["a.ts", "aB.ts", "a\u{FF21}.ts", "a\u{1F600}.ts", "z/b.ts"]
    );
    let missing = temp.path().join("gone");
    assert!(
        discover_respecting_ignore_files(&missing)
            .expect("absent")
            .is_empty()
    );
    assert!(
        discover_respecting_ignore_files(&temp.path().join("a.ts"))
            .expect("file root")
            .is_empty()
    );
}

#[test]
fn sort_is_by_whole_path_not_per_component() {
    let temp = Temp::new("whole-path");
    // Per component `a/b.ts` < `a.ts`; over the whole string '.' (0x2E) < '/' (0x2F), so `a.ts` is first.
    temp.write("a.ts", "");
    temp.write("a/b.ts", "");
    temp.write("a-b.ts", "");
    let found = discover_with(temp.path(), &["ts"]).expect("discover");
    assert_eq!(relative(temp.path(), &found), ["a-b.ts", "a.ts", "a/b.ts"]);
}

#[test]
fn traversal_skips_ignored_directories_dot_entries_and_other_extensions() {
    let temp = Temp::new("traversal");
    temp.write("src/main.ts", "");
    temp.write("src/nested/worker.js", "");
    temp.write("src/nested/handler.php", "");
    temp.write("src/nested/notes.md", "");
    temp.write("src/UPPER.TS", "");
    temp.write("src/FOO.CPP", "");
    temp.write(".hidden.ts", "");
    temp.write(".hidden/secret.ts", "");
    // A directory named like a source file is both recursed into and a candidate.
    temp.write("src/generated.ts/inside.js", "");
    for ignored in [
        "node_modules",
        "build",
        ".git",
        "vendor",
        "__pycache__",
        "target",
        "venv",
        ".venv",
        "dist",
    ] {
        temp.write(&format!("src/nested/{ignored}/ignored.ts"), "");
    }
    // Ignored names are exact and case-sensitive; and only directories are ignored.
    if os::CASE_SENSITIVE_FS {
        temp.write("src/nested/DiSt/kept.ts", "");
    }
    temp.write("src/dist.ts", "");
    temp.write("src/nested/no_ext", "");
    temp.write("src/trailing.", "");
    let found = discover_with(temp.path(), &EXTENSIONS).expect("discover");
    let mut expected = vec![
        "src/dist.ts",
        "src/generated.ts",
        "src/generated.ts/inside.js",
        "src/main.ts",
        "src/nested/DiSt/kept.ts",
        "src/nested/handler.php",
        "src/nested/worker.js",
    ];
    // Where `DiSt` and `dist` are one directory, the ignored `dist` swallows it.
    expected.retain(|path| os::CASE_SENSITIVE_FS || !path.contains("DiSt"));
    assert_eq!(relative(temp.path(), &found), expected);
}

#[test]
fn generated_names_are_skipped_but_min_js_is_kept() {
    let temp = Temp::new("generated");
    for name in [
        "app.min.js",
        "App.MIN.js",
        "editor.bundle.js",
        "style.min.css",
        "min.js",
        "bundle.js",
        "a.min.b.js",
    ] {
        temp.write(&format!("src/{name}"), "");
    }
    temp.write("src/app.js", "");
    temp.write("dist/x.js", "");
    let found = discover_with(temp.path(), &EXTENSIONS).expect("discover");
    assert_eq!(
        relative(temp.path(), &found),
        [
            "src/a.min.b.js",
            "src/app.js",
            "src/bundle.js",
            "src/min.js"
        ]
    );
}

#[test]
fn is_generated_name_matches_the_oracle_pattern() {
    for name in [
        "app.min.js",
        "App.MIN.JS",
        "x.bundle.css",
        "a.b.min.js",
        "x.Bundle.y",
    ] {
        assert!(is_generated_name(name), "{name}");
    }
    for name in [
        "min.js",
        "bundle.js",
        "app.min",
        "app.min.",
        "x.mini.js",
        "xmin.js",
        "x.min.js.map",
        "x.min.a.b",
        "a.min..js",
    ] {
        assert!(!is_generated_name(name), "{name}");
    }
}

#[test]
fn symlinks_are_candidates_but_directory_links_are_not_followed() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("symlinks");
    temp.write("src/main.ts", "");
    os::symlink(
        temp.path().join("src/main.ts"),
        temp.path().join("linked.ts"),
    )
    .expect("link");
    os::symlink(
        temp.path().join("src"),
        temp.path().join("linked-directory"),
    )
    .expect("dir link");
    os::symlink(
        temp.path().join("missing.ts"),
        temp.path().join("broken.ts"),
    )
    .expect("broken link");
    let found = discover_with(temp.path(), &["ts"]).expect("discover");
    assert_eq!(
        relative(temp.path(), &found),
        ["broken.ts", "linked.ts", "src/main.ts"]
    );
}

#[test]
fn absent_root_and_empty_extension_set_find_nothing() {
    let temp = Temp::new("absent");
    let missing = temp.path().join("gone");
    assert_eq!(
        discover_with(&missing, &["ts"]).expect("absent root"),
        Vec::<PathBuf>::new()
    );
    temp.write("a.ts", "");
    assert_eq!(
        discover_with(temp.path(), &[]).expect("empty set"),
        Vec::<PathBuf>::new()
    );
    // A file as root is ENOTDIR on listing and swallowed too.
    assert_eq!(
        discover_with(&temp.path().join("a.ts"), &["ts"]).expect("file root"),
        Vec::<PathBuf>::new()
    );
}

#[test]
fn unreadable_directory_fails() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("unreadable");
    temp.write("locked/a.ts", "");
    let locked = temp.path().join("locked");
    os::set_mode(&locked, 0o000).expect("chmod");
    let readable = std::fs::read_dir(&locked).is_ok(); // root can read anything
    let result = discover_with(temp.path(), &["ts"]);
    os::set_mode(&locked, 0o755).expect("chmod back");
    if !readable {
        assert!(result.is_err(), "EACCES must fail discovery");
    }
}

#[test]
fn is_discoverable_path_judges_by_name() {
    let root = Path::new("/r");
    let ok = |p: &str| is_discoverable_path(root, Path::new(p), &["ts", "js"]);
    assert!(ok("/r/src/a.ts"));
    assert!(ok("/r/src/../src/a.ts"));
    assert!(!ok("/r/a.md"));
    assert!(!ok("/r/.hidden/a.ts"));
    assert!(!ok("/r/src/.a.ts"));
    assert!(!ok("/r/node_modules/a.ts"));
    assert!(!ok("/r/src/a.min.js"));
    assert!(!ok("/other/a.ts"));
    assert!(!ok("/r"));
    assert!(ok("/r/dist.ts"));
}

// ---- stat sweep ----

#[test]
fn stat_sweep_classifies_every_path_in_order() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("stat");
    temp.write("a.ts", "12345");
    temp.mkdir("dir.ts");
    temp.write("file.txt", "x");
    os::symlink(temp.path().join("loop.ts"), temp.path().join("loop.ts")).expect("self link");
    os::symlink(temp.path().join("a.ts"), temp.path().join("link.ts")).expect("link");
    let paths = vec![
        temp.path().join("a.ts"),
        temp.path().join("missing.ts"),
        temp.path().join("dir.ts"),
        temp.path().join("file.txt/child.ts"),
        temp.path().join("loop.ts"),
        temp.path().join("link.ts"),
    ];
    let stats = stat_sweep(&paths);
    assert_eq!(stats.len(), 6);
    let expected_mtime = std::fs::metadata(&paths[0])
        .expect("meta")
        .modified()
        .expect("mtime");
    let expected_ms = expected_mtime
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after epoch")
        .as_secs_f64()
        * 1000.0;
    match &stats[0] {
        FileStat::File { mtime_ms, size } => {
            assert_eq!(*size, 5);
            assert!(
                (mtime_ms - expected_ms).abs() < 1.0,
                "{mtime_ms} vs {expected_ms}"
            );
            // Fractional milliseconds are kept: the value is `sec * 1000 + nsec / 1e6`.
            assert!(*mtime_ms > 1.0e12);
        }
        other => panic!("expected a file, got {other:?}"),
    }
    assert_eq!(stats[1], FileStat::Absent);
    assert_eq!(stats[2], FileStat::NotFile);
    assert_eq!(stats[3], FileStat::Absent, "ENOTDIR counts as absent");
    match &stats[4] {
        FileStat::Failed(message) => assert!(
            message.starts_with("ELOOP:") && message.contains("stat '"),
            "{message}"
        ),
        other => panic!("expected a failure, got {other:?}"),
    }
    assert_eq!(
        stats[5], stats[0],
        "a symlink to a file is stat'ed through the link"
    );
}

// ---- content filters ----

#[test]
fn binary_checks_use_8000_bytes_or_8000_utf16_units() {
    let mut bytes = vec![b'a'; 8000];
    assert!(!looks_binary_bytes(&bytes));
    bytes.push(0);
    assert!(
        !looks_binary_bytes(&bytes),
        "NUL at byte index 8000 is outside the sample"
    );
    bytes[7999] = 0;
    assert!(looks_binary_bytes(&bytes));
    assert!(!looks_binary_bytes(b""));
    assert!(looks_binary_bytes(&[0]));

    assert!(looks_binary_text("ab\0cd"));
    assert!(!looks_binary_text("abcd"));
    let before = "a".repeat(7999);
    assert!(looks_binary_text(&format!("{before}\0")));
    assert!(!looks_binary_text(&format!("{before}a\0")));
    // Astral characters count as two units: 3999 of them are 7998 units, so a NUL follows at 7998.
    let astral = "\u{1F600}".repeat(3999);
    assert!(looks_binary_text(&format!("{astral}\0")));
    let astral_full = "\u{1F600}".repeat(4000);
    assert!(!looks_binary_text(&format!("{astral_full}\0")));
    // Many bytes, few characters: the byte test and the text test differ on purpose.
    let multibyte = "\u{E9}".repeat(5000); // 10,000 bytes, 5,000 characters
    assert!(!looks_binary_bytes(format!("{multibyte}\0").as_bytes()));
    assert!(looks_binary_text(&format!("{multibyte}\0")));
}

#[test]
fn minified_detection_follows_the_oracle() {
    // The documented example: a 3,000-character line in a 4,000-character sample.
    let text = format!("{}\n{}", "x".repeat(3000), "y".repeat(999));
    assert_eq!(text.len(), 4000);
    assert!(looks_minified("js", &text));
    // One long line is not enough when the average is low.
    let body: String = (0..40)
        .map(|i| format!("export function helper{i}() {{ return {i}; }}\n"))
        .collect();
    let hand_written = format!("export const TABLE = \"{}\";\n{body}", "x".repeat(5000));
    assert!(!looks_minified("js", &hand_written));
    // Three copies of a minified line.
    let line = format!("var a=1;{}\n", "function f(){return 1};".repeat(250));
    assert!(looks_minified("js", &line.repeat(3)));
    assert!(
        looks_minified("JS", &line.repeat(3)),
        "extension is lower-cased"
    );
    assert!(looks_minified("css", &line));
    assert!(!looks_minified("ts", &line), "only js mjs cjs css");
    assert!(!looks_minified("cpp", &line));
    assert!(!looks_minified("js", ""));
    // Exactly 2000 characters is not long enough.
    assert!(!looks_minified("js", &"z".repeat(2000)));
    assert!(looks_minified("js", &"z".repeat(2001)));
    // Only the first 65,536 UTF-16 units are sampled: a long line after them does not count.
    let late = format!("{}\n{}", "a\n".repeat(32_768), "z".repeat(5000));
    assert!(!looks_minified("js", &late));
    // Astral characters count as two units each.
    assert!(
        looks_minified("js", &"\u{1F600}".repeat(1001)),
        "2002 units on one line"
    );
    assert!(
        !looks_minified("js", &"\u{1F600}".repeat(1000)),
        "2000 units is not longer than 2000"
    );
}

// ---- root resolution ----

/// A path as a JSON string literal (backslashes escaped).
fn json_text(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).expect("json string")
}

fn env_default() -> Env {
    Env::default()
}

#[test]
fn root_flag_errors_use_the_oracle_messages() {
    let temp = Temp::new("rootflag");
    temp.write("file.txt", "");
    let cwd = temp.path();
    let absent = cwd.join("absent-root");
    let error = resolve_root(cwd, &env_default(), Some(absent.to_str().expect("utf-8")))
        .expect_err("missing");
    assert_eq!(error.code, ErrorCode::Usage);
    assert_eq!(
        error.message,
        format!("--root does not exist: {}", absent.display())
    );
    let error = resolve_root(cwd, &env_default(), Some("file.txt")).expect_err("file");
    assert_eq!(error.code, ErrorCode::Usage);
    assert_eq!(
        error.message,
        format!(
            "--root is not a directory: {}",
            cwd.join("file.txt").display()
        )
    );
    let error =
        resolve_root(cwd, &env_default(), Some("a/../missing/./x")).expect_err("normalised");
    assert_eq!(
        error.message,
        format!(
            "--root does not exist: {}",
            cwd.join("missing").join("x").display()
        )
    );
}

#[test]
fn ace_root_variable_is_labelled_and_empty_values_fall_through() {
    let temp = Temp::new("acerroot");
    temp.write("file.txt", "");
    temp.mkdir("proj");
    let cwd = temp.path();
    let env = Env {
        ace_root: Some("nope".into()),
        ..Env::default()
    };
    let error = resolve_root(cwd, &env, None).expect_err("missing");
    assert_eq!(
        error.message,
        format!("ACE_ROOT does not exist: {}", cwd.join("nope").display())
    );
    let env = Env {
        ace_root: Some("file.txt".into()),
        ..Env::default()
    };
    let error = resolve_root(cwd, &env, None).expect_err("file");
    assert_eq!(
        error.message,
        format!(
            "ACE_ROOT is not a directory: {}",
            cwd.join("file.txt").display()
        )
    );
    // The flag wins over the variable.
    let env = Env {
        ace_root: Some("nope".into()),
        ..Env::default()
    };
    assert_eq!(
        resolve_root(cwd, &env, Some("proj")).expect("flag"),
        cwd.join("proj")
    );
    // The variable alone works; empty values fall through to the directory itself.
    let env = Env {
        ace_root: Some("proj".into()),
        ..Env::default()
    };
    assert_eq!(
        resolve_root(cwd, &env, None).expect("env"),
        cwd.join("proj")
    );
    let env = Env {
        ace_root: Some(String::new()),
        ..Env::default()
    };
    assert_eq!(
        resolve_root(cwd, &env, Some("")).expect("empty"),
        cwd.to_path_buf()
    );
}

#[test]
fn root_is_canonical_through_symlinks() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("canonical");
    temp.mkdir("real/inner");
    os::symlink(temp.path().join("real"), temp.path().join("alias")).expect("link");
    let got = resolve_root(temp.path(), &env_default(), Some("alias/inner")).expect("root");
    assert_eq!(got, temp.path().join("real/inner"));
    assert_eq!(
        canonical_root(&temp.path().join("alias")),
        temp.path().join("real")
    );
    assert_eq!(
        canonical_root(&temp.path().join("nope/../absent")),
        temp.path().join("absent")
    );
}

#[test]
fn git_work_tree_is_found_by_walking_up() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("gitwalk");
    temp.write("repo/.git/HEAD", "ref: refs/heads/main\n");
    temp.mkdir("repo/a/b");
    let got = find_git_work_tree(&temp.path().join("repo/a/b"), &env_default());
    assert_eq!(got, GitProbe::Found(temp.path().join("repo")));
    assert_eq!(
        resolve_root(&temp.path().join("repo/a/b"), &env_default(), None).expect("root"),
        temp.path().join("repo")
    );
    // The walk starts from the real path of cwd.
    os::symlink(temp.path().join("repo/a"), temp.path().join("link")).expect("link");
    assert_eq!(
        find_git_work_tree(&temp.path().join("link/b"), &env_default()),
        GitProbe::Found(temp.path().join("repo"))
    );

    // A `.git` file starting `gitdir:` marks a work tree (worktrees, submodules).
    temp.write("wt/.git", "gitdir: /elsewhere\n");
    temp.mkdir("wt/sub");
    assert_eq!(
        find_git_work_tree(&temp.path().join("wt/sub"), &env_default()),
        GitProbe::Found(temp.path().join("wt"))
    );
}

#[test]
fn git_walk_defers_to_git_when_it_cannot_decide() {
    let temp = Temp::new("gitunknown");
    // A `.git` directory without HEAD, and a `.git` file without `gitdir:`, are not valid markers.
    temp.mkdir("bad/.git");
    temp.write("badfile/.git", "nonsense");
    assert_eq!(
        find_git_work_tree(&temp.path().join("bad"), &env_default()),
        GitProbe::Unknown
    );
    assert_eq!(
        find_git_work_tree(&temp.path().join("badfile"), &env_default()),
        GitProbe::Unknown
    );
    // A discovery GIT_* variable defers to git.
    temp.write("repo/.git/HEAD", "ref: refs/heads/main\n");
    let env = Env {
        git_discovery: [("GIT_CEILING_DIRECTORIES".to_string(), String::new())].into(),
        ..Env::default()
    };
    assert_eq!(
        find_git_work_tree(&temp.path().join("repo"), &env),
        GitProbe::Unknown
    );
    // A missing directory cannot be walked.
    assert_eq!(
        find_git_work_tree(&temp.path().join("nope"), &env_default()),
        GitProbe::Unknown
    );
    // The fallback to `git rev-parse` finds nothing in a fake repository and the root is cwd.
    assert_eq!(
        resolve_root(&temp.path().join("bad"), &env_default(), None).expect("cwd"),
        temp.path().join("bad")
    );
}

#[test]
fn only_discovery_git_variables_defer_to_git() {
    // Variables harnesses and shells set routinely leave the walk in charge.
    let routine = [
        "GIT_EDITOR",
        "GIT_ASKPASS",
        "GIT_TERMINAL_PROMPT",
        "GIT_PAGER",
        "PATH",
    ];
    assert!(!has_git_discovery_var(routine));
    assert!(!has_git_discovery_var(["GIT_DIRECTORY", "MY_GIT_DIR"]));
    for name in GIT_DISCOVERY_VARS {
        assert!(
            has_git_discovery_var(routine.iter().copied().chain([name])),
            "{name}"
        );
    }
}

#[test]
fn git_rev_parse_fallback_finds_a_real_repository() {
    let temp = Temp::new("gitreal");
    temp.mkdir("repo/deep");
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(temp.path().join("repo"))
        .env_remove("GIT_DIR")
        .output();
    let Ok(init) = init else { return }; // git is not installed
    if !init.status.success() {
        return;
    }
    let env = Env {
        git_discovery: [("GIT_CEILING_DIRECTORIES".to_string(), String::new())].into(),
        ..Env::default()
    };
    assert_eq!(
        resolve_root(&temp.path().join("repo/deep"), &env, None).expect("root"),
        temp.path().join("repo")
    );
}

#[test]
fn no_git_means_the_working_directory() {
    let temp = Temp::new("nogit");
    temp.mkdir("plain/deep");
    let got = resolve_root(&temp.path().join("plain/deep"), &env_default(), None).expect("cwd");
    assert_eq!(got, temp.path().join("plain/deep"));
}

// ---- index location ----

// SHA-256("/") = 8a5edab2 82632443 ...
#[test]
fn root_key_is_the_first_16_hex_digits_of_sha256() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    assert_eq!(root_key(Path::new("/")), "8a5edab282632443");
}

#[test]
fn cache_directory_follows_env_xdg_and_home() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let cwd = Path::new("/work");
    let with_dir = |dir: &str| Env {
        ace_index_dir: Some(dir.into()),
        ..Env::default()
    };
    assert_eq!(
        cache_directory(cwd, &with_dir("/abs/idx")),
        Path::new("/abs/idx")
    );
    assert_eq!(
        cache_directory(cwd, &with_dir("rel/idx")),
        Path::new("/work/rel/idx")
    );
    assert_eq!(
        cache_directory(cwd, &with_dir("")),
        Path::new("/work"),
        "empty means cwd"
    );
    let xdg = Env {
        xdg_cache_home: Some("/xdg".into()),
        home: Some("/home/u".into()),
        ..Env::default()
    };
    assert_eq!(cache_directory(cwd, &xdg), Path::new("/xdg/ace/indexes"));
    let empty_xdg = Env {
        xdg_cache_home: Some(String::new()),
        home: Some("/home/u".into()),
        ..Env::default()
    };
    assert_eq!(
        cache_directory(cwd, &empty_xdg),
        Path::new("/home/u/.cache/ace/indexes")
    );
    let home = Env {
        home: Some("/home/u".into()),
        ..Env::default()
    };
    assert_eq!(
        cache_directory(cwd, &home),
        Path::new("/home/u/.cache/ace/indexes")
    );
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
}

#[test]
fn ace_index_dir_places_ace_db_under_the_root_hash_and_creates_root_json() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("indexdir");
    temp.mkdir("proj");
    temp.mkdir("cwd");
    let root = temp.path().join("proj");
    let env = Env {
        ace_index_dir: Some("../cache".into()),
        ..Env::default()
    };
    let location = locate_index(&root, &temp.path().join("cwd"), &env).expect("locate");
    let directory = temp.path().join("cache").join(root_key(&root));
    assert_eq!(location.root, root);
    assert_eq!(location.db_path, directory.join("ace.db"));
    assert!(!location.repo_local);
    let mode = os::mode_of(&directory);
    assert_eq!(mode & 0o077, 0, "directory is private (mode {mode:o})");
    assert_eq!(mode & 0o700, 0o700);
    let text = std::fs::read_to_string(directory.join("root.json")).expect("root.json");
    assert!(text.ends_with("}\n"));
    assert!(
        text.starts_with(&format!(
            "{{\n  \"root\": {},\n  \"createdAt\": \"",
            json_text(&root)
        )),
        "{text}"
    );
    let json = read_json(&directory.join("root.json"));
    assert_eq!(json["createdAt"], json["lastUsedAt"]);
    let stamp = json["lastUsedAt"].as_str().expect("string");
    assert_eq!(stamp.len(), 24);
    assert!(stamp.ends_with('Z') && stamp.as_bytes()[10] == b'T');
}

#[test]
fn root_json_rewrite_rule() {
    let temp = Temp::new("rootjson");
    temp.mkdir("proj");
    let root = temp.path().join("proj");
    let env = Env {
        ace_index_dir: Some(temp.path().join("cache").to_string_lossy().into_owned()),
        ..Env::default()
    };
    let location = locate_index(&root, temp.path(), &env).expect("locate");
    let path = location.db_path.parent().expect("dir").join("root.json");
    let key = format!("{{\"root\":{}", json_text(&root));

    // Within the hour and for the same root: untouched, even a hand-written file.
    let now = 1_794_314_096_789;
    let fresh = format!(
        "{key},\"createdAt\":\"old\",\"lastUsedAt\":\"2026-11-10T12:00:00.000Z\",\"extra\":1}}"
    );
    std::fs::write(&path, &fresh).expect("write");
    touch_root_metadata(&location, now).expect("touch");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), fresh);

    // Over an hour old: rewritten, createdAt kept, extra field dropped, 2-space JSON plus newline.
    let stale = format!(
        "{key},\"createdAt\":\"2020-01-01T00:00:00.000Z\",\"lastUsedAt\":\"2026-11-10T11:34:56.788Z\"}}"
    );
    std::fs::write(&path, &stale).expect("write");
    touch_root_metadata(&location, now).expect("touch");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        format!(
            "{{\n  \"root\": {},\n  \"createdAt\": \"2020-01-01T00:00:00.000Z\",\n  \"lastUsedAt\": \"2026-11-10T12:34:56.789Z\"\n}}\n",
            json_text(&root)
        )
    );

    // Exactly an hour old is rewritten (`< 3600000` is the keep condition).
    std::fs::write(&path, stale.replace("11:34:56.788", "11:34:56.789")).expect("write");
    touch_root_metadata(&location, now).expect("touch");
    assert!(
        std::fs::read_to_string(&path)
            .expect("read")
            .contains("12:34:56.789Z\"\n}")
    );

    // Unreadable or invalid file, or an unparseable date: rewritten with createdAt = now.
    std::fs::write(&path, "not json").expect("write");
    touch_root_metadata(&location, now).expect("touch");
    let json = read_json(&path);
    assert_eq!(json["createdAt"], "2026-11-10T12:34:56.789Z");
    std::fs::write(
        &path,
        format!("{key},\"createdAt\":\"c\",\"lastUsedAt\":\"yesterday\"}}"),
    )
    .expect("write");
    touch_root_metadata(&location, now).expect("touch");
    assert_eq!(read_json(&path)["createdAt"], "c");
    assert_eq!(read_json(&path)["lastUsedAt"], "2026-11-10T12:34:56.789Z");

    // Missing: created.
    std::fs::remove_file(&path).expect("remove");
    touch_root_metadata(&location, now).expect("touch");
    assert!(path.exists());
}

/// `root.json` rewritten for another root gets `createdAt = lastUsedAt = now`; a same-root
/// rewrite keeps `createdAt`.
#[test]
fn root_json_for_another_root_gets_a_new_created_at() {
    let temp = Temp::new("rootjson-m29");
    temp.mkdir("proj");
    let root = temp.path().join("proj");
    let env = Env {
        ace_index_dir: Some(temp.path().join("cache").to_string_lossy().into_owned()),
        ..Env::default()
    };
    let location = locate_index(&root, temp.path(), &env).expect("locate");
    let path = location.db_path.parent().expect("dir").join("root.json");
    let now = 1_794_314_096_789;
    let touch = || touch_root_metadata(&location, now);

    let other = "{\"root\":\"/other\",\"createdAt\":\"2020-01-01T00:00:00.000Z\",\"lastUsedAt\":\"2026-11-10T12:30:00.000Z\"}";
    std::fs::write(&path, other).expect("write");
    touch().expect("touch");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        format!(
            "{{\n  \"root\": {},\n  \"createdAt\": \"2026-11-10T12:34:56.789Z\",\n  \"lastUsedAt\": \"2026-11-10T12:34:56.789Z\"\n}}\n",
            json_text(&root)
        )
    );

    // No `root` at all is not this root either.
    std::fs::write(&path, "{\"createdAt\":\"2019\"}").expect("write");
    touch().expect("touch");
    assert_eq!(read_json(&path)["createdAt"], "2026-11-10T12:34:56.789Z");

    // Same root, stale `lastUsedAt`: `createdAt` kept.
    let same = format!(
        "{{\"root\":{},\"createdAt\":\"2020-01-01T00:00:00.000Z\",\"lastUsedAt\":\"2026-11-10T11:00:00.000Z\"}}",
        json_text(&root)
    );
    std::fs::write(&path, same).expect("write");
    touch().expect("touch");
    assert_eq!(read_json(&path)["createdAt"], "2020-01-01T00:00:00.000Z");
}

/// A relative `XDG_CACHE_HOME` is ignored and the base falls back to `$HOME/.cache`; an absolute
/// one is used.
#[test]
fn relative_xdg_cache_home_is_ignored() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("xdg-m25");
    let relative = Env {
        xdg_cache_home: Some("xdg".into()),
        home: Some("/tmp/h".into()),
        ..Env::default()
    };
    let base = cache_directory(temp.path(), &relative);
    assert_eq!(base, PathBuf::from("/tmp/h/.cache/ace/indexes"));
    let absolute = Env {
        xdg_cache_home: Some(temp.path().join("abs").to_string_lossy().into_owned()),
        home: Some("/tmp/h".into()),
        ..Env::default()
    };
    let base = cache_directory(temp.path(), &absolute);
    assert_eq!(base, temp.path().join("abs/ace/indexes"));
}

#[test]
fn root_json_is_kept_fresh_by_locate_index_for_read_commands() {
    let temp = Temp::new("touch");
    temp.mkdir("proj");
    let root = temp.path().join("proj");
    let env = Env {
        ace_index_dir: Some(temp.path().join("cache").to_string_lossy().into_owned()),
        ..Env::default()
    };
    let first = locate_index(&root, temp.path(), &env).expect("locate");
    let path = first.db_path.parent().expect("dir").join("root.json");
    let before = std::fs::read_to_string(&path).expect("read");
    let second = locate_index(&root, temp.path(), &env).expect("locate");
    assert_eq!(first, second);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        before,
        "fresh file is not rewritten"
    );
}

#[test]
fn default_location_uses_xdg_then_home() {
    let temp = Temp::new("xdg");
    temp.mkdir("proj");
    let root = temp.path().join("proj");
    let env = Env {
        xdg_cache_home: Some(temp.path().join("xdg").to_string_lossy().into_owned()),
        ..Env::default()
    };
    let location = locate_index(&root, temp.path(), &env).expect("locate");
    assert_eq!(
        location.db_path,
        temp.path()
            .join("xdg/ace/indexes")
            .join(root_key(&root))
            .join("ace.db")
    );
    let env = Env {
        home: Some(temp.path().join("home").to_string_lossy().into_owned()),
        ..Env::default()
    };
    let location = locate_index(&root, temp.path(), &env).expect("locate");
    assert_eq!(
        location.db_path,
        temp.path()
            .join("home/.cache/ace/indexes")
            .join(root_key(&root))
            .join("ace.db")
    );
}

#[test]
fn repo_local_mode_needs_index_dir_dot_and_no_env_override() {
    let temp = Temp::new("repolocal");
    temp.write("proj/.ace.json", "{\"indexDir\": \".\"}");
    let root = temp.path().join("proj");
    let env = Env {
        home: Some(temp.path().join("home").to_string_lossy().into_owned()),
        ..Env::default()
    };
    let location = locate_index(&root, temp.path(), &env).expect("locate");
    assert!(location.repo_local);
    assert_eq!(location.db_path, root.join(".ace").join("ace.db"));
    assert_eq!(
        std::fs::read_to_string(root.join(".ace").join(".gitignore")).expect("gitignore"),
        "*
"
    );
    assert!(
        !temp.path().join("home").exists(),
        "repo-local mode creates nothing in the cache"
    );
    assert!(!root.join("root.json").exists());

    // ACE_INDEX_DIR (even empty) switches to the cache directory.
    let env = Env {
        ace_index_dir: Some(String::new()),
        ..Env::default()
    };
    let location = locate_index(&root, temp.path(), &env).expect("locate");
    assert!(!location.repo_local);
    assert_eq!(
        location.db_path,
        temp.path().join(root_key(&root)).join("ace.db")
    );
}

#[test]
fn other_index_dir_values_are_usage_errors_and_bad_json_is_ignored() {
    let temp = Temp::new("indexdirerr");
    let env = Env {
        home: Some(temp.path().join("home").to_string_lossy().into_owned()),
        ..Env::default()
    };
    for (name, config) in [
        ("s", "{\"indexDir\": \"x\"}"),
        ("n", "{\"indexDir\": null}"),
        ("e", "{\"indexDir\": \"\"}"),
        ("d", "{\"indexDir\": 3}"),
    ] {
        temp.write(&format!("{name}/.ace.json"), config);
        let error = locate_index(&temp.path().join(name), temp.path(), &env).expect_err(name);
        assert_eq!(error.code, ErrorCode::Usage);
        assert_eq!(
            error.message,
            ".ace.json: indexDir must be \".\" (repo-local mode)"
        );
    }
    for (name, config) in [
        ("bad", "{not json"),
        ("arr", "[1]"),
        ("json-null", "null"),
        ("none", "{\"ignoreMacros\": []}"),
    ] {
        temp.write(&format!("{name}/.ace.json"), config);
        let location = locate_index(&temp.path().join(name), temp.path(), &env).expect(name);
        assert!(!location.repo_local, "{name}");
    }
}

#[test]
fn worker_count_reads_ace_threads() {
    assert_eq!(worker_count(Some("4")), 4);
    assert_eq!(worker_count(Some(" 2 ")), 2);
    let all = worker_count(None);
    assert!(all >= 1);
    for bad in ["0", "-1", "abc", "", "1.5"] {
        assert_eq!(worker_count(Some(bad)), all, "{bad}");
    }
}

/// The global ignore file comes from the variables given, never the process's own: the
/// `core.excludesFile` of the config `GIT_CONFIG_GLOBAL` names (`~` is the home), else the
/// default under `XDG_CONFIG_HOME`. A walk given it applies it only inside a Git work tree.
#[test]
fn the_global_ignore_file_is_found_from_the_given_variables() {
    let temp = Temp::new("global-ignore");
    let home = temp.path().join("home");
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home_text = home.to_string_lossy().into_owned();
    let config = temp.path().join("config").to_string_lossy().into_owned();
    temp.write(
        "config",
        "[core]
	excludesFile = \"~/my-ignore\"
",
    );
    let vars = |pairs: Vec<(&'static str, String)>| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        }
    };
    assert_eq!(
        global_ignore_file(vars(vec![
            ("GIT_CONFIG_GLOBAL", config.clone()),
            (home_var, home_text.clone()),
        ])),
        Some(home.join("my-ignore"))
    );
    let xdg = temp.path().join("xdg");
    assert_eq!(
        global_ignore_file(vars(vec![
            ("XDG_CONFIG_HOME", xdg.to_string_lossy().into_owned()),
            (home_var, home_text),
            (
                "GIT_CONFIG_SYSTEM",
                temp.path().join("none").to_string_lossy().into_owned()
            ),
        ])),
        Some(xdg.join("git/ignore"))
    );

    let root = temp.path().join("root");
    temp.write("root/a.ts", "");
    temp.write("root/b.gen.ts", "");
    temp.write(
        "global",
        "*.gen.ts
",
    );
    let ignore_files = IgnoreFiles {
        global: Some(temp.path().join("global")),
    };
    let names = |found: Vec<PathBuf>| relative(&root, &found);
    assert_eq!(
        names(discover_for(&root, Some(&ignore_files), None).expect("walk")),
        ["a.ts", "b.gen.ts"],
        "outside a Git work tree"
    );
    temp.write("root/.git/HEAD", "");
    assert_eq!(
        names(discover_for(&root, Some(&ignore_files), None).expect("walk")),
        ["a.ts"]
    );
}
