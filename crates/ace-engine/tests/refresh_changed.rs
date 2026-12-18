//! The refresh's changed-paths input (stage 3): told which paths changed, it lists the tree from
//! the index's rows and stats only those, and walks when only a walk can judge a path.

use ace_engine::indexer::{self, IndexOptions, NoHooks, Refreshed};
use ace_store::Store;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A root with an indexed tree, and its index, removed on drop.
struct Indexed {
    base: PathBuf,
    root: PathBuf,
    store: Store,
}

impl Indexed {
    fn new(label: &str) -> Indexed {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "ace-refresh-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("repo")).unwrap();
        std::fs::create_dir_all(base.join("index")).unwrap();
        let base = ace_engine::platform::canonicalize(&base).unwrap();
        let root = base.join("repo");
        let mut indexed = Indexed {
            store: Store::open(&base.join("index").join("ace.db")).unwrap(),
            base,
            root,
        };
        for (file, text) in [
            ("src/a.rs", "fn alpha() {}\n"),
            ("src/b.rs", "fn beta() {}\n"),
            ("src/sub/c.rs", "fn gamma() {}\n"),
            ("notes.md", "# Notes\n"),
            ("blob.rs", "\0\0binary\0"),
        ] {
            indexed.write(file, text);
        }
        let first = indexed.refresh(None);
        assert!(first.walked);
        assert_eq!(first.summary.indexed, 4);
        indexed
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn refresh(&mut self, changed: Option<&[&str]>) -> Refreshed {
        let changed: Option<BTreeSet<String>> =
            changed.map(|paths| paths.iter().map(ToString::to_string).collect());
        indexer::refresh_index(
            &self.root,
            &mut self.store,
            &mut NoHooks,
            &IndexOptions::default(),
            changed.as_ref(),
        )
        .unwrap()
    }

    fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .store
            .all_files()
            .unwrap()
            .into_iter()
            .map(|row| row.relative_path)
            .collect();
        paths.sort();
        paths
    }

    /// A walk now finds nothing to do: the refresh left the index equal to the tree.
    fn assert_current(&mut self) {
        let walked = self.refresh(None);
        assert_eq!(walked.summary.indexed, 0);
        assert_eq!(walked.summary.removed, 0);
    }
}

impl Drop for Indexed {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn root_of(indexed: &Indexed) -> &Path {
    &indexed.root
}

#[test]
fn nothing_changed_lists_the_tree_from_the_rows() {
    let mut indexed = Indexed::new("nothing");
    let walked = indexed.refresh(None);
    let listed = indexed.refresh(Some(&[]));
    assert!(!listed.walked);
    assert_eq!(listed.summary.indexed, 0);
    // Rows and the dropped binary file: the candidates a walk finds.
    assert_eq!(listed.files, walked.files);
    assert_eq!(listed.files, 5);
}

#[test]
fn an_edited_file_is_indexed_without_a_walk() {
    let mut indexed = Indexed::new("edited");
    indexed.write("src/a.rs", "fn alpha() {}\nfn delta() {}\n");
    let listed = indexed.refresh(Some(&["src/a.rs"]));
    assert!(!listed.walked);
    assert_eq!(listed.summary.indexed, 1);
    assert_eq!(listed.summary.cached, 3);
    indexed.assert_current();
}

#[test]
fn a_deleted_file_is_removed_without_a_walk() {
    let mut indexed = Indexed::new("deleted");
    std::fs::remove_file(root_of(&indexed).join("src/b.rs")).unwrap();
    let listed = indexed.refresh(Some(&["src/b.rs"]));
    assert!(!listed.walked);
    assert_eq!(listed.summary.removed, 1);
    assert_eq!(indexed.paths(), ["notes.md", "src/a.rs", "src/sub/c.rs"]);
    indexed.assert_current();
}

#[test]
fn hidden_and_ignored_paths_need_no_walk() {
    let mut indexed = Indexed::new("ignored");
    indexed.write(".hidden.rs", "fn hidden() {}\n");
    indexed.write("target/out.rs", "fn out() {}\n");
    indexed.write("src/.cache/x.rs", "fn x() {}\n");
    let listed = indexed.refresh(Some(&[".hidden.rs", "target/out.rs", "src/.cache/x.rs"]));
    assert!(!listed.walked);
    assert_eq!(listed.summary.indexed, 0);
    indexed.assert_current();
}

#[test]
fn what_only_a_walk_can_judge_makes_it_walk() {
    let mut indexed = Indexed::new("judge");
    // A new file: it may be ignored, so only a walk knows whether it is a candidate.
    indexed.write("src/new.rs", "fn new_one() {}\n");
    let listed = indexed.refresh(Some(&["src/new.rs"]));
    assert!(listed.walked);
    assert_eq!(listed.summary.indexed, 1);

    // A directory renamed: the old name holds rows, the new one is a directory.
    std::fs::rename(
        root_of(&indexed).join("src/sub"),
        root_of(&indexed).join("src/moved"),
    )
    .unwrap();
    let listed = indexed.refresh(Some(&["src/sub"]));
    assert!(listed.walked);
    let listed = indexed.refresh(Some(&["src/moved"]));
    assert!(listed.walked);
    assert!(indexed.paths().contains(&"src/moved/c.rs".to_string()));

    // A row's path that became a directory.
    std::fs::remove_file(root_of(&indexed).join("src/b.rs")).unwrap();
    std::fs::create_dir(root_of(&indexed).join("src/b.rs")).unwrap();
    let listed = indexed.refresh(Some(&["src/b.rs"]));
    assert!(listed.walked);
    indexed.assert_current();
}

#[test]
fn a_changed_c_file_runs_the_macro_pass_again() {
    let mut indexed = Indexed::new("macros");
    indexed.write("api.h", "#define API\nAPI int f(void);\n");
    indexed.write(
        "lib.cpp",
        "#include \"api.h\"\nAPI int f(void) { return 1; }\n",
    );
    indexed.refresh(None);
    indexed.write(
        "api.h",
        "#define API\n#define EXPORT\nAPI int f(void);\nEXPORT int g(void);\n",
    );
    let listed = indexed.refresh(Some(&["api.h"]));
    assert!(!listed.walked);
    // The new rule changed the key: every C-family file was extracted again, as a walk would.
    assert!(listed.summary.indexed >= 2, "{:?}", listed.summary);
    indexed.assert_current();
    // A non-C edit keeps the stored pass; a walk afterwards agrees with it.
    indexed.write("src/a.rs", "fn alpha() {}\nfn epsilon() {}\n");
    let listed = indexed.refresh(Some(&["src/a.rs"]));
    assert_eq!(listed.summary.indexed, 1);
    indexed.assert_current();
}
