//! `cargo xtask parity`: compares the Rust build with the Node oracle on one corpus.
//!
//! 1. Index content: the oracle's `scripts/dump-index.mjs` against `ace debug dump-index`, after a
//!    cold index and after each step of a scripted edit, add and delete sequence.
//! 2. Command output: every read-only row of a workload file, run on both builds with `--json`,
//!    compared as parsed JSON after masking the fields that legitimately differ.
//!
//! Exit code 0 means no differences, 1 means differences, 2 means the harness could not run.

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Fields masked everywhere in CLI output: they depend on the machine or the build.
const MASKED_KEYS: [&str; 6] = [
    "root",
    "schemaVersion",
    "elapsedMs",
    "cacheElapsedMs",
    "lastIndexed",
    "fileHash",
];

struct Options {
    corpus: PathBuf,
    name: Option<String>,
    workloads: Option<PathBuf>,
    rust_cmd: Vec<String>,
    oracle_cli: PathBuf,
    node: String,
    slice_ext: Option<Vec<String>>,
    keep_slice: Option<PathBuf>,
    skip: Vec<String>,
    threads_stage: bool,
    edit_sequence: bool,
    max_diffs: usize,
}

fn usage() -> &'static str {
    "usage: cargo xtask parity <corpus-dir> [options]\n\
     \n\
     --name <key>          corpus key in the workload file (e.g. WebCorpus, cpp, ace)\n\
     --workloads <file>    workload file whose read-only rows become the CLI comparison\n\
     --rust-cmd \"<exe> [args]\"  how to run the Rust build, one quoted value (default: target/release/ace)\n\
     --oracle-cli <file>   the oracle's entry point (default: dist/cli.js)\n\
     --node <exe>          Node binary for the oracle (default: node)\n\
     --slice-ext a,b,c     run both builds on a copy holding only these extensions (see `cargo xtask slice`)\n\
     --keep-slice <dir>    keep that copy in <dir> so the bench and the Node baseline can use the same files\n\
     --skip <prefix>       skip workload rows whose id starts with prefix (repeatable)\n\
     --no-threads-stage    skip the check that ACE_THREADS=1 and =4 give the same index\n\
     --no-edit-sequence    skip the edit, add and delete sequence\n\
     --max-diffs <n>       differences to print per stage (default 10)"
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        corpus: PathBuf::new(),
        name: None,
        workloads: None,
        rust_cmd: vec!["target/release/ace".into()],
        oracle_cli: PathBuf::from("dist/cli.js"),
        node: "node".into(),
        slice_ext: None,
        keep_slice: None,
        skip: Vec::new(),
        threads_stage: true,
        edit_sequence: true,
        max_diffs: 10,
    };
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let value = |i: usize| {
            args.get(i + 1)
                .cloned()
                .ok_or_else(|| format!("missing value for {}", args[i]))
        };
        match args[i].as_str() {
            "--name" => {
                o.name = Some(value(i)?);
                i += 2;
            }
            "--workloads" => {
                o.workloads = Some(value(i)?.into());
                i += 2;
            }
            "--oracle-cli" => {
                o.oracle_cli = value(i)?.into();
                i += 2;
            }
            "--node" => {
                o.node = value(i)?;
                i += 2;
            }
            "--slice-ext" => {
                o.slice_ext = Some(value(i)?.split(',').map(str::to_owned).collect());
                i += 2;
            }
            "--keep-slice" => {
                o.keep_slice = Some(value(i)?.into());
                i += 2;
            }
            "--skip" => {
                o.skip.push(value(i)?);
                i += 2;
            }
            "--no-threads-stage" => {
                o.threads_stage = false;
                i += 1;
            }
            "--max-diffs" => {
                o.max_diffs = value(i)?
                    .parse()
                    .map_err(|_| "bad --max-diffs".to_string())?;
                i += 2;
            }
            "--no-edit-sequence" => {
                o.edit_sequence = false;
                i += 1;
            }
            "--rust-cmd" => {
                o.rust_cmd = value(i)?.split_whitespace().map(str::to_owned).collect();
                if o.rust_cmd.is_empty() {
                    return Err("--rust-cmd is empty".into());
                }
                i += 2;
            }
            "-h" | "--help" => return Err(String::new()),
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            _ => {
                positional.push(args[i].clone());
                i += 1;
            }
        }
    }
    match positional.as_slice() {
        [corpus] => o.corpus = corpus.into(),
        _ => return Err("expected exactly one corpus directory".into()),
    }
    if o.workloads.is_some() != o.name.is_some() {
        return Err("--workloads and --name go together".into());
    }
    // Relative paths are resolved now: the command stage runs with the corpus as its working directory.
    o.oracle_cli = o
        .oracle_cli
        .canonicalize()
        .map_err(|e| format!("oracle cli {}: {e}", o.oracle_cli.display()))?;
    if o.rust_cmd[0].contains('/') {
        let exe = Path::new(&o.rust_cmd[0]);
        let resolved = exe
            .canonicalize()
            .map_err(|e| format!("rust command {}: {e} (build it first?)", exe.display()))?;
        o.rust_cmd[0] = resolved.to_string_lossy().into_owned();
    }
    Ok(o)
}

pub fn run(args: &[String]) -> i32 {
    let options = match parse(args) {
        Ok(o) => o,
        Err(message) => {
            if !message.is_empty() {
                eprintln!("parity: {message}\n");
            }
            eprintln!("{}", usage());
            return 2;
        }
    };
    match run_inner(&options) {
        Ok(differences) => {
            if differences == 0 {
                println!("\nparity: no differences");
                0
            } else {
                println!("\nparity: {differences} difference(s)");
                1
            }
        }
        Err(message) => {
            eprintln!("parity: could not run: {message}");
            2
        }
    }
}

fn run_inner(o: &Options) -> Result<usize, String> {
    let corpus = o
        .corpus
        .canonicalize()
        .map_err(|e| format!("{}: {e}", o.corpus.display()))?;
    let work = std::env::temp_dir().join(format!("ace-parity-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    // Both builds run on the slice copy, so they index exactly the same files.
    let corpus = match &o.slice_ext {
        None => corpus,
        Some(extensions) => {
            let target = o.keep_slice.clone().unwrap_or_else(|| work.join("slice"));
            let count = crate::slice::build(&corpus, extensions, &target)
                .map_err(|e| format!("building the slice copy: {e}"))?;
            println!("== slice copy: {count} files in {}", target.display());
            target
        }
    };
    let result = stages(o, &corpus, &work);
    let _ = fs::remove_dir_all(&work);
    result
}

fn stages(o: &Options, corpus: &Path, work: &Path) -> Result<usize, String> {
    let sides = Sides {
        oracle_index: work.join("oracle-index"),
        rust_index: work.join("rust-index"),
    };
    let mut total = 0;

    println!("== index content, cold ({})", corpus.display());
    total += compare_dumps(o, &sides, corpus)?;

    if o.threads_stage {
        println!("== thread count: ACE_THREADS=1 against ACE_THREADS=4");
        total += compare_threads(o, work, corpus)?;
    }

    if let (Some(workloads), Some(name)) = (&o.workloads, &o.name) {
        println!("== command output ({name})");
        total += compare_commands(o, &sides, corpus, workloads, name)?;
    }

    if o.edit_sequence {
        let copy = work.join("corpus-copy");
        copy_tree(corpus, &copy).map_err(|e| format!("copying the corpus: {e}"))?;
        // Fresh indexes so each side does a cold build of the copy, then updates incrementally.
        let seq = Sides {
            oracle_index: work.join("oracle-index-seq"),
            rust_index: work.join("rust-index-seq"),
        };
        println!("== edit sequence: cold build of the copy");
        total += compare_dumps(o, &seq, &copy)?;
        for step in edit_steps(&copy)? {
            step.apply(&copy)?;
            println!("== edit sequence: {}", step.label);
            total += compare_dumps(o, &seq, &copy)?;
        }
    }
    Ok(total)
}

struct Sides {
    oracle_index: PathBuf,
    rust_index: PathBuf,
}

/// Runs one side's dump and returns its file lines keyed by path.
fn dump(command: &mut Command, side: &str) -> Result<BTreeMap<String, Value>, String> {
    let output = command.output().map_err(|e| format!("{side}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{side} dump failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .take(5)
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let header = lines.next().ok_or_else(|| format!("{side}: empty dump"))?;
    let header: Value =
        serde_json::from_str(header).map_err(|e| format!("{side}: bad header: {e}"))?;
    if header["format"] != "ace-index-dump/1" {
        return Err(format!(
            "{side}: unexpected dump format {}",
            header["format"]
        ));
    }
    let mut files = BTreeMap::new();
    for line in lines {
        let value: Value =
            serde_json::from_str(line).map_err(|e| format!("{side}: bad line: {e}"))?;
        let path = value["path"]
            .as_str()
            .ok_or_else(|| format!("{side}: line without path"))?
            .to_owned();
        files.insert(path, value);
    }
    Ok(files)
}

fn compare_dumps(o: &Options, sides: &Sides, root: &Path) -> Result<usize, String> {
    let mut oracle = Command::new(&o.node);
    oracle
        .arg("scripts/dump-index.mjs")
        .arg(root)
        .arg("--index-dir")
        .arg(&sides.oracle_index);
    let mut rust = Command::new(&o.rust_cmd[0]);
    rust.args(&o.rust_cmd[1..])
        .args(["debug", "dump-index", "--root"])
        .arg(root)
        .env("ACE_INDEX_DIR", &sides.rust_index)
        .env("ACE_NO_DAEMON", "1");
    let expected = dump(&mut oracle, "oracle")?;
    let actual = dump(&mut rust, "rust")?;
    let mut differences = 0;
    let mut printed = 0;
    let mut note = |message: String| {
        differences += 1;
        if printed < o.max_diffs {
            println!("  {message}");
            printed += 1;
        }
    };
    let (mut symbols, mut imports, mut refs) = (0, 0, 0);
    for (path, want) in &expected {
        symbols += want["symbols"].as_array().map_or(0, Vec::len);
        imports += want["imports"].as_array().map_or(0, Vec::len);
        refs += want["refs"].as_array().map_or(0, Vec::len);
        match actual.get(path) {
            None => note(format!("missing in rust: {path}")),
            Some(got) => {
                for kind in ["tokens", "symbols", "imports", "refs"] {
                    if want[kind] != got[kind] {
                        note(format!(
                            "{path}: {kind} differ{}",
                            first_difference(&want[kind], &got[kind])
                        ));
                    }
                }
            }
        }
    }
    for path in actual.keys().filter(|p| !expected.contains_key(*p)) {
        note(format!("extra in rust: {path}"));
    }
    println!(
        "  {} files, {symbols} symbols, {imports} imports, {refs} refs compared: {differences} difference(s)",
        expected.len()
    );
    if differences > printed {
        println!("  ({} more not shown)", differences - printed);
    }
    Ok(differences)
}

/// The Rust build must produce the same index whatever its worker count.
fn compare_threads(o: &Options, work: &Path, root: &Path) -> Result<usize, String> {
    let run = |threads: &str, dir: &str| -> Result<BTreeMap<String, Value>, String> {
        let mut rust = Command::new(&o.rust_cmd[0]);
        rust.args(&o.rust_cmd[1..])
            .args(["debug", "dump-index", "--root"])
            .arg(root)
            .env("ACE_INDEX_DIR", work.join(dir))
            .env("ACE_NO_DAEMON", "1")
            .env("ACE_THREADS", threads);
        dump(&mut rust, &format!("rust (ACE_THREADS={threads})"))
    };
    let one = run("1", "rust-index-t1")?;
    let four = run("4", "rust-index-t4")?;
    let differing: Vec<&String> = one
        .keys()
        .filter(|path| one.get(*path) != four.get(*path))
        .chain(four.keys().filter(|path| !one.contains_key(*path)))
        .collect();
    for path in differing.iter().take(o.max_diffs) {
        println!("  differs between 1 and 4 threads: {path}");
    }
    println!(
        "  {} files compared: {} difference(s)",
        one.len(),
        differing.len()
    );
    Ok(differing.len())
}

/// A short description of where two JSON values first diverge.
fn first_difference(want: &Value, got: &Value) -> String {
    if let (Some(w), Some(g)) = (want.as_array(), got.as_array()) {
        if w.len() != g.len() {
            return format!(" (oracle {} rows, rust {})", w.len(), g.len());
        }
        if let Some(i) = (0..w.len()).find(|&i| w[i] != g[i]) {
            return format!(
                " (row {i}: oracle {} / rust {})",
                brief(&w[i]),
                brief(&g[i])
            );
        }
    }
    format!(" (oracle {} / rust {})", brief(want), brief(got))
}

fn brief(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 160 {
        format!("{}…", text.chars().take(160).collect::<String>())
    } else {
        text
    }
}

fn mask(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for key in MASKED_KEYS {
                map.remove(key);
            }
            map.values_mut().for_each(mask);
        }
        Value::Array(items) => items.iter_mut().for_each(mask),
        _ => {}
    }
}

fn compare_commands(
    o: &Options,
    sides: &Sides,
    root: &Path,
    workloads: &Path,
    name: &str,
) -> Result<usize, String> {
    let spec: Value = serde_json::from_str(
        &fs::read_to_string(workloads).map_err(|e| format!("{}: {e}", workloads.display()))?,
    )
    .map_err(|e| format!("{}: {e}", workloads.display()))?;
    let rows = spec["workloads"]
        .as_array()
        .ok_or("workload file has no workloads")?;
    let mut differences = 0;
    let mut compared = 0;
    for row in rows {
        let id = row["id"].as_str().unwrap_or("?");
        let corpora = row["corpus"]
            .as_array()
            .map(|c| c.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        // Read-only rows only: index changes, startup cost and the embedding rows are not output parity.
        if !corpora.contains(&name)
            || ["index.", "startup.", "embed.", "hybrid."]
                .iter()
                .any(|p| id.starts_with(p))
            || o.skip.iter().any(|p| id.starts_with(p.as_str()))
        {
            continue;
        }
        let args = row
            .get(format!("{name}Args"))
            .or_else(|| row.get("args"))
            .and_then(Value::as_array);
        let Some(args) = args else { continue };
        let args: Vec<String> = args
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let tail = ["--json", "--quiet", "--root"];

        let oracle = Command::new(&o.node)
            .arg(&o.oracle_cli)
            .args(&args)
            .args(tail)
            .arg(root)
            .current_dir(root)
            .env("ACE_INDEX_DIR", &sides.oracle_index)
            .env("ACE_NO_DAEMON", "1")
            .output()
            .map_err(|e| format!("oracle {id}: {e}"))?;
        let rust = Command::new(&o.rust_cmd[0])
            .args(&o.rust_cmd[1..])
            .args(&args)
            .args(tail)
            .arg(root)
            .current_dir(root)
            .env("ACE_INDEX_DIR", &sides.rust_index)
            .env("ACE_NO_DAEMON", "1")
            .output()
            .map_err(|e| format!("rust {id}: {e}"))?;
        compared += 1;

        let parse = |out: &std::process::Output| -> Result<Value, String> {
            let mut v: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
            mask(&mut v);
            Ok(v)
        };
        let mut problems = Vec::new();
        if oracle.status.code() != rust.status.code() {
            problems.push(format!(
                "exit code oracle {:?} / rust {:?}",
                oracle.status.code(),
                rust.status.code()
            ));
        }
        match (parse(&oracle), parse(&rust)) {
            (Ok(w), Ok(g)) => {
                if w != g {
                    problems.push(format!("JSON differs{}", locate_difference(&w, &g, "")));
                }
            }
            (Err(e), _) => problems.push(format!("oracle output is not JSON: {e}")),
            (_, Err(e)) => problems.push(format!(
                "rust output is not JSON: {e}; stderr: {}",
                String::from_utf8_lossy(&rust.stderr)
                    .lines()
                    .next()
                    .unwrap_or("")
            )),
        }
        if !problems.is_empty() {
            differences += 1;
            if differences <= o.max_diffs {
                println!("  {id}: {}", problems.join("; "));
            }
        }
    }
    println!("  {compared} commands compared: {differences} difference(s)");
    Ok(differences)
}

/// Path to the first differing leaf, for a readable report.
fn locate_difference(want: &Value, got: &Value, path: &str) -> String {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => {
            for (k, wv) in w {
                match g.get(k) {
                    None => return format!(" (at {path}/{k}: missing in rust)"),
                    Some(gv) if gv != wv => {
                        return locate_difference(wv, gv, &format!("{path}/{k}"));
                    }
                    _ => {}
                }
            }
            if let Some(k) = g.keys().find(|k| !w.contains_key(*k)) {
                return format!(" (at {path}/{k}: extra in rust)");
            }
            String::new()
        }
        (Value::Array(w), Value::Array(g)) if w.len() == g.len() => {
            for (i, (a, b)) in w.iter().zip(g).enumerate() {
                if a != b {
                    return locate_difference(a, b, &format!("{path}/{i}"));
                }
            }
            String::new()
        }
        (Value::Array(w), Value::Array(g)) => {
            format!(" (at {path}: oracle {} items, rust {})", w.len(), g.len())
        }
        _ => format!(" (at {path}: oracle {} / rust {})", brief(want), brief(got)),
    }
}

// ── scripted edit, add and delete sequence ────────────────────────────────────────────────

struct Step {
    label: String,
    path: PathBuf,
    action: Action,
}

enum Action {
    Append(String),
    Write(String),
    Delete,
}

impl Step {
    fn apply(&self, root: &Path) -> Result<(), String> {
        let target = root.join(&self.path);
        match &self.action {
            Action::Append(text) => {
                let mut content =
                    fs::read(&target).map_err(|e| format!("{}: {e}", target.display()))?;
                content.extend_from_slice(text.as_bytes());
                fs::write(&target, content)
            }
            Action::Write(text) => fs::write(&target, text),
            Action::Delete => fs::remove_file(&target),
        }
        .map_err(|e| format!("{}: {e}", target.display()))
    }
}

/// (extension, appended comment, new file contents). Only languages with a trivial function form.
const SNIPPETS: [(&str, &str, &str); 10] = [
    (
        "js",
        "\n// ace-parity edit\nfunction aceParityEdited() { return 1; }\n",
        "export function aceParityAdded() { return 2; }\n",
    ),
    (
        "ts",
        "\n// ace-parity edit\nexport function aceParityEdited(): number { return 1; }\n",
        "export function aceParityAdded(): number { return 2; }\n",
    ),
    (
        "py",
        "\n# ace-parity edit\ndef ace_parity_edited():\n    return 1\n",
        "def ace_parity_added():\n    return 2\n",
    ),
    (
        "go",
        "\n// ace-parity edit\nfunc aceParityEdited() int { return 1 }\n",
        "package main\n\nfunc aceParityAdded() int { return 2 }\n",
    ),
    (
        "rs",
        "\n// ace-parity edit\npub fn ace_parity_edited() -> u32 { 1 }\n",
        "pub fn ace_parity_added() -> u32 { 2 }\n",
    ),
    (
        "java",
        "\n// ace-parity edit\n",
        "class AceParityAdded { int run() { return 2; } }\n",
    ),
    (
        "cpp",
        "\n// ace-parity edit\nint ace_parity_edited() { return 1; }\n",
        "int ace_parity_added() { return 2; }\n",
    ),
    (
        "php",
        "\n// ace-parity edit\nfunction aceParityEdited() { return 1; }\n",
        "<?php\nfunction aceParityAdded() { return 2; }\n",
    ),
    (
        "cs",
        "\n// ace-parity edit\n",
        "class AceParityAdded { int Run() { return 2; } }\n",
    ),
    (
        "sh",
        "\n# ace-parity edit\nace_parity_edited() { echo 1; }\n",
        "ace_parity_added() { echo 2; }\n",
    ),
];

fn edit_steps(root: &Path) -> Result<Vec<Step>, String> {
    let mut files = Vec::new();
    walk(root, root, &mut files).map_err(|e| e.to_string())?;
    files.sort();
    let snippet_for = |p: &PathBuf| -> Option<&'static (&'static str, &'static str, &'static str)> {
        let ext = p.extension()?.to_str()?;
        SNIPPETS.iter().find(|s| s.0 == ext)
    };
    let candidates: Vec<&PathBuf> = files.iter().filter(|p| snippet_for(p).is_some()).collect();
    if candidates.len() < 3 {
        return Err("the corpus has fewer than 3 files the edit sequence can change; use --no-edit-sequence or a wider --slice-ext".into());
    }
    let edit = candidates[0];
    let delete = candidates[candidates.len() - 1];
    let (ext, appended, added) = snippet_for(edit)
        .map(|s| (s.0, s.1, s.2))
        .ok_or("no snippet")?;
    let mut added_path = edit.clone();
    added_path.set_file_name(format!("ace_parity_added.{ext}"));
    // A header edit that changes the macro rules: the next index must re-extract every C-family file.
    let header = files.iter().find(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["h", "hpp", "hh", "hxx"].contains(&e))
    });
    let mut steps = vec![
        Step {
            label: format!("edit {}", edit.display()),
            path: edit.clone(),
            action: Action::Append(appended.into()),
        },
        Step {
            label: format!("add {}", added_path.display()),
            path: added_path,
            action: Action::Write(added.into()),
        },
    ];
    if let Some(header) = header {
        steps.push(Step {
            label: format!(
                "macro rules: append an empty #define to {}",
                header.display()
            ),
            path: header.clone(),
            action: Action::Append("\n#define ACE_PARITY_EMPTY_MACRO\n".into()),
        });
    }
    steps.push(Step {
        label: format!("delete {}", delete.display()),
        path: delete.clone(),
        action: Action::Delete,
    });
    Ok(steps)
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if entry.file_type()?.is_dir() {
            if matches!(name.to_str(), Some(".git" | "node_modules")) {
                continue;
            }
            walk(base, &path, out)?;
        } else if entry.file_type()?.is_file() {
            out.push(path.strip_prefix(base).unwrap_or(&path).to_path_buf());
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_str(), Some(".git" | "node_modules")) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &to.join(&name))?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to.join(&name))?;
        }
    }
    Ok(())
}
