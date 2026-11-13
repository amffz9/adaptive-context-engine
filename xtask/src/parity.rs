//! `cargo xtask parity`: compares the Rust build with the Node oracle on one corpus.
//!
//! 1. Index content: the oracle's `scripts/dump-index.mjs` against `ace debug dump-index`, after a
//!    cold index and after each step of a scripted edit, add and delete sequence.
//! 2. Command output: every read-only row of a workload file, run on both builds with `--json`,
//!    compared as parsed JSON after masking the fields that legitimately differ.
//! 3. Embeddings (`ACE_EMBEDDER=fake`, contract `embeddings.md` section 13): `embed`, `stats`,
//!    a hybrid and a dense row per `query.` row (compared while the embedded symbol count is at
//!    most `max(16 · max, 800)`, otherwise counted as skipped), the `embed.` and `hybrid.` rows, a
//!    final `embed` with nothing pending; in the edit sequence an `embed` and the `stats` vectors
//!    after every step, and the vectors after a final `reindex`. Stage A, with B2 attributing the
//!    read-only rows.
//!
//! Registered deviations (`docs/rust-port/deviations.md`) are proven in profiles of the Rust
//! build (`plans/rust-port/defect-fixes-design.md` section 2); the oracle side runs once:
//!
//! - Stage A, proof: `ACE_COMPAT=all`, every check above, zero differences required.
//! - Stage B1, extraction: every deviation active, with `ACE_DEVIATION_TRACE`; each file whose
//!   dump differs from the oracle's (cold and after each edit step) must have an index-time fire.
//!   The thread-count check also runs in this mode.
//! - Stage B2, commands: `ACE_COMPAT=extraction` (command deviations active), a trace per row;
//!   each row that differs from the oracle's must have a fire during that row.
//! - Stage C, report: every deviation active against B2's output, per row and per deviation. Not
//!   pass or fail: the blast radius the owner reviews.
//!
//! Exit code 0 means no unexplained differences, 1 means some, 2 means the harness could not run.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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
    rust_env: Vec<(String, String)>,
    oracle_cli: PathBuf,
    node: String,
    slice_ext: Option<Vec<String>>,
    keep_slice: Option<PathBuf>,
    skip: Vec<String>,
    threads_stage: bool,
    edit_sequence: bool,
    embed_stage: bool,
    max_diffs: usize,
    stages: Stages,
}

/// Which profiles run (`--stages`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stages {
    a: bool,
    b1: bool,
    b2: bool,
    c: bool,
}

impl Stages {
    const ALL: Stages = Stages {
        a: true,
        b1: true,
        b2: true,
        c: true,
    };

    fn parse(text: &str) -> Result<Stages, String> {
        let mut stages = Stages {
            a: false,
            b1: false,
            b2: false,
            c: false,
        };
        for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            match entry.to_ascii_lowercase().as_str() {
                "a" => stages.a = true,
                "b1" => stages.b1 = true,
                "b2" => stages.b2 = true,
                "b" => {
                    stages.b1 = true;
                    stages.b2 = true;
                }
                "c" => stages.c = true,
                other => return Err(format!("unknown stage {other:?} (A, B1, B2, B, C)")),
            }
        }
        if stages
            == (Stages {
                a: false,
                b1: false,
                b2: false,
                c: false,
            })
        {
            return Err("--stages names no stage".into());
        }
        Ok(stages)
    }

    /// The default-mode index of the corpus is needed by B1 and by C's command runs.
    fn default_index(self) -> bool {
        self.b1 || self.c
    }

    /// B2's command output is needed by B2 and as C's baseline.
    fn compat_commands(self) -> bool {
        self.b2 || self.c
    }
}

/// How the Rust build is run: which deviations are off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Profile {
    /// `ACE_COMPAT=all`: oracle behaviour (Stage A).
    Compat,
    /// `ACE_COMPAT` unset: every deviation active (Stages B1 and C).
    Default,
    /// `ACE_COMPAT=extraction`: only command deviations active (Stage B2).
    Commands,
}

impl Profile {
    fn compat(self) -> Option<&'static str> {
        match self {
            Profile::Compat => Some("all"),
            Profile::Default => None,
            Profile::Commands => Some("extraction"),
        }
    }
}

fn usage() -> &'static str {
    "usage: cargo xtask parity <corpus-dir> [options]\n\
     \n\
     --name <key>          corpus key in the workload file (e.g. WebCorpus, cpp, ace)\n\
     --workloads <file>    workload file whose read-only rows become the CLI comparison\n\
     --rust-cmd \"<exe> [args]\"  how to run the Rust build, one quoted value (default: target/release/ace)\n\
     --rust-env K=V        extra environment for every Rust run, in every profile (repeatable;\n\
     \x20                     ACE_COMPAT and ACE_DEVIATION_TRACE are set by the profile)\n\
     --stages A,B1,B2,C    profiles to run (default all; B = B1,B2): A proof (ACE_COMPAT=all, zero\n\
     \x20                     differences), B1 extraction and B2 commands (differences must be\n\
     \x20                     explained by a deviation fire), C report (all active against B2)\n\
     --oracle-cli <file>   the oracle's entry point (default: dist/cli.js)\n\
     --node <exe>          Node binary for the oracle (default: node)\n\
     --slice-ext a,b,c     run both builds on a copy holding only these extensions (see `cargo xtask slice`)\n\
     --keep-slice <dir>    keep that copy in <dir> so the bench and the Node baseline can use the same files\n\
     --skip <prefix>       skip workload rows whose id starts with prefix (repeatable)\n\
     --no-threads-stage    skip the check that ACE_THREADS=1 and =4 give the same index\n\
     --no-edit-sequence    skip the edit, add and delete sequence\n\
     --no-embed-stage      skip the embeddings stage (ACE_EMBEDDER=fake: embed, stats, hybrid and\n\
     \x20                     dense query rows, embeds in the edit sequence)\n\
     --max-diffs <n>       differences to print per stage (default 10)"
}

#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        corpus: PathBuf::new(),
        name: None,
        workloads: None,
        rust_cmd: vec!["target/release/ace".into()],
        rust_env: Vec::new(),
        oracle_cli: PathBuf::from("dist/cli.js"),
        node: "node".into(),
        slice_ext: None,
        keep_slice: None,
        skip: Vec::new(),
        threads_stage: true,
        edit_sequence: true,
        embed_stage: true,
        max_diffs: 10,
        stages: Stages::ALL,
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
            "--no-embed-stage" => {
                o.embed_stage = false;
                i += 1;
            }
            "--rust-cmd" => {
                o.rust_cmd = value(i)?.split_whitespace().map(str::to_owned).collect();
                if o.rust_cmd.is_empty() {
                    return Err("--rust-cmd is empty".into());
                }
                i += 2;
            }
            "--rust-env" => {
                let pair = value(i)?;
                let (key, val) = pair
                    .split_once('=')
                    .filter(|(key, _)| !key.is_empty())
                    .ok_or_else(|| format!("--rust-env needs K=V, got {pair:?}"))?;
                o.rust_env.push((key.to_owned(), val.to_owned()));
                i += 2;
            }
            "--stages" => {
                o.stages = Stages::parse(&value(i)?)?;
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
        Ok(tally) => {
            println!("\n== summary");
            if options.stages.a {
                println!("  stage A (ACE_COMPAT=all): {} difference(s)", tally.a);
            }
            if options.stages.b1 {
                println!(
                    "  stage B1 (extraction): {} unexplained difference(s), {} explained by a deviation",
                    tally.b1_unexplained, tally.b1_explained
                );
            }
            if options.stages.b2 {
                println!(
                    "  stage B2 (commands): {} unexplained difference(s), {} explained by a deviation",
                    tally.b2_unexplained, tally.b2_explained
                );
            }
            let failing = tally.failing();
            if failing == 0 {
                if tally.b1_explained + tally.b2_explained == 0 {
                    println!("\nparity: no differences");
                } else {
                    println!(
                        "\nparity: no unexplained differences ({} explained by registered deviations)",
                        tally.b1_explained + tally.b2_explained
                    );
                }
                0
            } else {
                println!("\nparity: {failing} difference(s)");
                1
            }
        }
        Err(message) => {
            eprintln!("parity: could not run: {message}");
            2
        }
    }
}

/// Counts per stage. Only Stage A differences and unexplained B differences fail the run.
#[derive(Default, Debug)]
struct Tally {
    a: usize,
    b1_unexplained: usize,
    b1_explained: usize,
    b2_unexplained: usize,
    b2_explained: usize,
}

impl Tally {
    fn failing(&self) -> usize {
        self.a + self.b1_unexplained + self.b2_unexplained
    }
}

fn run_inner(o: &Options) -> Result<Tally, String> {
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

/// One index lineage on every side: the oracle's index, Stage A's and the default-mode one (with
/// its trace file, which accumulates every fire of the lineage).
struct Sides {
    oracle_index: PathBuf,
    rust_index: PathBuf,
    default_index: PathBuf,
    default_trace: PathBuf,
}

impl Sides {
    fn new(work: &Path, suffix: &str) -> Sides {
        Sides {
            oracle_index: work.join(format!("oracle-index{suffix}")),
            rust_index: work.join(format!("rust-index{suffix}")),
            default_index: work.join(format!("rust-index-default{suffix}")),
            default_trace: work.join(format!("trace-default{suffix}.jsonl")),
        }
    }
}

fn stages(o: &Options, corpus: &Path, work: &Path) -> Result<Tally, String> {
    let sides = Sides::new(work, "");
    let mut tally = Tally::default();

    let label = format!("index content, cold ({})", corpus.display());
    dump_step(
        o,
        &sides,
        corpus,
        &label,
        o.stages.default_index(),
        &mut tally,
    )?;

    if o.threads_stage {
        if o.stages.a {
            println!("== thread count: ACE_THREADS=1 against ACE_THREADS=4");
            tally.a += compare_threads(o, Profile::Compat, work, corpus)?;
        }
        if o.stages.b1 {
            println!(
                "== B1 thread count (all deviations active): ACE_THREADS=1 against ACE_THREADS=4"
            );
            tally.b1_unexplained += compare_threads(o, Profile::Default, work, corpus)?;
        }
    }

    let rows = match (&o.workloads, &o.name) {
        (Some(workloads), Some(name)) => {
            let rows = workload_rows(o, workloads, name)?;
            compare_commands(o, &sides, corpus, &rows, name, work, &mut tally)?;
            rows
        }
        _ => Vec::new(),
    };

    // The embeddings stage compares the oracle with Stage A's build (B2 attributes its read-only
    // rows); it needs both sides.
    let embeddings = o.embed_stage && o.stages.a;
    if o.embed_stage && !o.stages.a {
        println!("== embeddings: skipped (needs stage A)");
    }
    if embeddings {
        compare_embeddings(o, &sides, corpus, &rows, work, &mut tally)?;
    }

    if o.edit_sequence {
        let copy = work.join("corpus-copy");
        copy_tree(corpus, &copy).map_err(|e| format!("copying the corpus: {e}"))?;
        // Fresh indexes so each side does a cold build of the copy, then updates incrementally.
        let seq = Sides::new(work, "-seq");
        let label = "edit sequence: cold build of the copy";
        dump_step(o, &seq, &copy, label, o.stages.b1, &mut tally)?;
        if embeddings {
            tally.a += embed_step(o, &seq, &copy, label)?;
        }
        for step in edit_steps(&copy)? {
            step.apply(&copy)?;
            let label = format!("edit sequence: {}", step.label);
            dump_step(o, &seq, &copy, &label, o.stages.b1, &mut tally)?;
            if embeddings {
                tally.a += embed_step(o, &seq, &copy, &label)?;
            }
        }
        if embeddings {
            tally.a += reindex_vectors_step(o, &seq, &copy)?;
        }
    }
    Ok(tally)
}

/// One index-content comparison: the oracle's dump against Stage A's and Stage B1's. With
/// `default_side` the default-mode index is brought up to date too (B1 compares it; C's command
/// rows read it).
fn dump_step(
    o: &Options,
    sides: &Sides,
    root: &Path,
    label: &str,
    default_side: bool,
    tally: &mut Tally,
) -> Result<(), String> {
    let oracle = if o.stages.a || o.stages.b1 {
        let mut command = Command::new(&o.node);
        command
            .arg("scripts/dump-index.mjs")
            .arg(root)
            .arg("--index-dir")
            .arg(&sides.oracle_index);
        Some(dump(&mut command, "oracle")?)
    } else {
        None
    };
    if o.stages.a
        && let Some(expected) = &oracle
    {
        println!("== {label}");
        let mut rust = rust_command(o, Profile::Compat, None);
        rust.args(["debug", "dump-index", "--root"])
            .arg(root)
            .env("ACE_INDEX_DIR", &sides.rust_index);
        let actual = dump(&mut rust, "rust")?;
        tally.a += report_dump_differences(o.max_diffs, expected, &actual);
    }
    if default_side {
        let mut rust = rust_command(o, Profile::Default, Some(&sides.default_trace));
        rust.args(["debug", "dump-index", "--root"])
            .arg(root)
            .env("ACE_INDEX_DIR", &sides.default_index);
        let actual = dump(&mut rust, "rust (all deviations active)")?;
        if o.stages.b1
            && let Some(expected) = &oracle
        {
            println!("== B1 {label} (all deviations active)");
            let fires = read_trace(&sides.default_trace)?;
            let (unexplained, explained) =
                attribute_dump_differences(o.max_diffs, expected, &actual, &fires);
            tally.b1_unexplained += unexplained;
            tally.b1_explained += explained;
        }
    }
    Ok(())
}

/// The Rust build in `profile`, with `--rust-env` applied, and a trace file when given.
fn rust_command(o: &Options, profile: Profile, trace: Option<&Path>) -> Command {
    let mut command = Command::new(&o.rust_cmd[0]);
    command.args(&o.rust_cmd[1..]).env("ACE_NO_DAEMON", "1");
    for (key, value) in &o.rust_env {
        command.env(key, value);
    }
    match profile.compat() {
        Some(value) => command.env("ACE_COMPAT", value),
        None => command.env_remove("ACE_COMPAT"),
    };
    match trace {
        Some(file) => command.env("ACE_DEVIATION_TRACE", file),
        None => command.env_remove("ACE_DEVIATION_TRACE"),
    };
    command
}

/// Fired deviation ids by path (`-` for command-time fires) from an `ACE_DEVIATION_TRACE` file;
/// empty when the file does not exist (nothing fired).
fn read_trace(file: &Path) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    parse_trace(&text).map_err(|e| format!("{}: {e}", file.display()))
}

fn parse_trace(text: &str) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let mut fires: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let value: Value =
            serde_json::from_str(line).map_err(|e| format!("bad trace line: {e}"))?;
        let (Some(id), Some(path)) = (value["deviation"].as_str(), value["path"].as_str()) else {
            return Err(format!("bad trace line: {line}"));
        };
        fires
            .entry(path.to_owned())
            .or_default()
            .insert(id.to_owned());
    }
    Ok(fires)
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

/// Every difference between two dumps, as (path, message), in path order.
fn dump_differences(
    expected: &BTreeMap<String, Value>,
    actual: &BTreeMap<String, Value>,
) -> Vec<(String, String)> {
    let mut differences = Vec::new();
    for (path, want) in expected {
        match actual.get(path) {
            None => differences.push((path.clone(), format!("missing in rust: {path}"))),
            Some(got) => {
                for kind in ["tokens", "symbols", "imports", "refs"] {
                    if want[kind] != got[kind] {
                        differences.push((
                            path.clone(),
                            format!(
                                "{path}: {kind} differ{}",
                                first_difference(&want[kind], &got[kind])
                            ),
                        ));
                    }
                }
            }
        }
    }
    for path in actual.keys().filter(|p| !expected.contains_key(*p)) {
        differences.push((path.clone(), format!("extra in rust: {path}")));
    }
    differences
}

/// Stage A: prints and counts every difference (the pre-deviation report, unchanged).
fn report_dump_differences(
    max_diffs: usize,
    expected: &BTreeMap<String, Value>,
    actual: &BTreeMap<String, Value>,
) -> usize {
    let (mut symbols, mut imports, mut refs) = (0, 0, 0);
    for want in expected.values() {
        symbols += want["symbols"].as_array().map_or(0, Vec::len);
        imports += want["imports"].as_array().map_or(0, Vec::len);
        refs += want["refs"].as_array().map_or(0, Vec::len);
    }
    let differences = dump_differences(expected, actual);
    for (_, message) in differences.iter().take(max_diffs) {
        println!("  {message}");
    }
    println!(
        "  {} files, {symbols} symbols, {imports} imports, {refs} refs compared: {} difference(s)",
        expected.len(),
        differences.len()
    );
    if differences.len() > max_diffs {
        println!("  ({} more not shown)", differences.len() - max_diffs);
    }
    differences.len()
}

/// Stage B1: a differing file is explained when the trace has an index-time fire for its path.
/// Returns (unexplained, explained) counts of differing files.
fn attribute_dump_differences(
    max_diffs: usize,
    expected: &BTreeMap<String, Value>,
    actual: &BTreeMap<String, Value>,
    fires: &BTreeMap<String, BTreeSet<String>>,
) -> (usize, usize) {
    let differences = dump_differences(expected, actual);
    let mut by_path: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, message) in &differences {
        by_path.entry(path).or_default().push(message);
    }
    let mut unexplained = 0;
    let mut explained: BTreeMap<&str, usize> = BTreeMap::new();
    let mut printed = 0;
    for (path, messages) in &by_path {
        match fires.get(*path) {
            Some(ids) => {
                for id in ids {
                    *explained.entry(id).or_default() += 1;
                }
            }
            None => {
                unexplained += 1;
                if printed < max_diffs {
                    println!(
                        "  unexplained (no deviation fired for this file): {}",
                        messages[0]
                    );
                    printed += 1;
                }
            }
        }
    }
    let explained_files = by_path.len() - unexplained;
    let fired_files = fires.keys().filter(|p| p.as_str() != "-").count();
    println!(
        "  {} files compared: {} differ, {explained_files} explained, {unexplained} unexplained difference(s); {fired_files} file(s) fired so far",
        expected.len(),
        by_path.len()
    );
    for (id, count) in &explained {
        println!("  {id}: explains {count} differing file(s)");
    }
    (unexplained, explained_files)
}

/// The Rust build must produce the same index whatever its worker count.
fn compare_threads(
    o: &Options,
    profile: Profile,
    work: &Path,
    root: &Path,
) -> Result<usize, String> {
    let tag = match profile {
        Profile::Compat => "",
        Profile::Default => "-default",
        Profile::Commands => "-commands",
    };
    let run = |threads: &str| -> Result<BTreeMap<String, Value>, String> {
        let mut rust = rust_command(o, profile, None);
        rust.args(["debug", "dump-index", "--root"])
            .arg(root)
            .env(
                "ACE_INDEX_DIR",
                work.join(format!("rust-index-t{threads}{tag}")),
            )
            .env("ACE_THREADS", threads);
        dump(&mut rust, &format!("rust (ACE_THREADS={threads})"))
    };
    let one = run("1")?;
    let four = run("4")?;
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

/// One command run, ready to compare: exit code and masked JSON (or why it is not JSON).
struct RowOutput {
    code: Option<i32>,
    json: Result<Value, String>,
}

impl RowOutput {
    fn from(out: &std::process::Output) -> RowOutput {
        let json = serde_json::from_slice::<Value>(&out.stdout)
            .map(|mut v| {
                mask(&mut v);
                v
            })
            .map_err(|e| {
                format!(
                    "{e}; stderr: {}",
                    String::from_utf8_lossy(&out.stderr)
                        .lines()
                        .next()
                        .unwrap_or("")
                )
            });
        RowOutput {
            code: out.status.code(),
            json,
        }
    }
}

/// What differs between two runs of one row (`want` is the reference side), empty when equal.
fn row_problems(want: &RowOutput, got: &RowOutput, want_side: &str, got_side: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if want.code != got.code {
        problems.push(format!(
            "exit code {want_side} {:?} / {got_side} {:?}",
            want.code, got.code
        ));
    }
    match (&want.json, &got.json) {
        (Ok(w), Ok(g)) => {
            if w != g {
                problems.push(format!("JSON differs{}", locate_difference(w, g, "")));
            }
        }
        (Err(e), _) => problems.push(format!("{want_side} output is not JSON: {e}")),
        (_, Err(e)) => problems.push(format!("{got_side} output is not JSON: {e}")),
    }
    problems
}

/// Per-deviation tallies for the Stage C report.
#[derive(Default)]
struct DeviationRows {
    fired: usize,
    changed: usize,
}

#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
fn compare_commands(
    o: &Options,
    sides: &Sides,
    root: &Path,
    rows: &[WorkloadRow],
    name: &str,
    work: &Path,
    tally: &mut Tally,
) -> Result<(), String> {
    let row_trace = work.join("trace-row.jsonl");
    let mut a_differences = 0;
    let mut compared = 0;
    let mut b2_lines = Vec::new();
    let (mut b2_unexplained, mut b2_explained) = (0, 0);
    let mut c_lines = Vec::new();
    let mut c_changed = 0;
    let mut c_deviations: BTreeMap<String, DeviationRows> = BTreeMap::new();
    if o.stages.a {
        println!("== command output ({name})");
    }
    for row in rows {
        let id = row.id.as_str();
        let args = &row.args;
        // Read-only rows only: index changes and startup cost are not output parity; the
        // embedding rows run in the embeddings stage.
        if ["index.", "startup.", "embed.", "hybrid."]
            .iter()
            .any(|p| id.starts_with(p))
        {
            continue;
        }
        let tail = ["--json", "--quiet", "--root"];
        let run_rust = |profile: Profile, index: &Path, trace: Option<&Path>| {
            if let Some(trace) = trace {
                let _ = fs::remove_file(trace);
            }
            rust_command(o, profile, trace)
                .args(args)
                .args(tail)
                .arg(root)
                .current_dir(root)
                .env("ACE_INDEX_DIR", index)
                .output()
                .map(|out| RowOutput::from(&out))
                .map_err(|e| format!("rust {id}: {e}"))
        };

        let needs_oracle = o.stages.a || o.stages.b2;
        let oracle = if needs_oracle {
            let out = Command::new(&o.node)
                .arg(&o.oracle_cli)
                .args(args)
                .args(tail)
                .arg(root)
                .current_dir(root)
                .env("ACE_INDEX_DIR", &sides.oracle_index)
                .env("ACE_NO_DAEMON", "1")
                .output()
                .map_err(|e| format!("oracle {id}: {e}"))?;
            Some(RowOutput::from(&out))
        } else {
            None
        };
        compared += 1;

        if o.stages.a
            && let Some(oracle) = &oracle
        {
            let rust = run_rust(Profile::Compat, &sides.rust_index, None)?;
            let problems = row_problems(oracle, &rust, "oracle", "rust");
            if !problems.is_empty() {
                a_differences += 1;
                if a_differences <= o.max_diffs {
                    println!("  {id}: {}", problems.join("; "));
                }
            }
        }

        if !o.stages.compat_commands() {
            continue;
        }
        // B2: extraction deviations off (the index equals Stage A's), command deviations on.
        let b2 = run_rust(Profile::Commands, &sides.rust_index, Some(&row_trace))?;
        let b2_fires: BTreeSet<String> = read_trace(&row_trace)?.into_values().flatten().collect();
        if o.stages.b2
            && let Some(oracle) = &oracle
        {
            let problems = row_problems(oracle, &b2, "oracle", "rust");
            if !problems.is_empty() {
                if b2_fires.is_empty() {
                    b2_unexplained += 1;
                    b2_lines.push(format!("  unexplained {id}: {}", problems.join("; ")));
                } else {
                    b2_explained += 1;
                    b2_lines.push(format!(
                        "  explained {id} by {}: {}",
                        join(&b2_fires),
                        problems.join("; ")
                    ));
                }
            }
        }
        if o.stages.c {
            let all = run_rust(Profile::Default, &sides.default_index, Some(&row_trace))?;
            let fires: BTreeSet<String> = read_trace(&row_trace)?.into_values().flatten().collect();
            let problems = row_problems(&b2, &all, "B2", "all active");
            for fired in &fires {
                let entry = c_deviations.entry(fired.clone()).or_default();
                entry.fired += 1;
                entry.changed += usize::from(!problems.is_empty());
            }
            if !problems.is_empty() {
                c_changed += 1;
                let by = if fires.is_empty() {
                    "no deviation fired".to_string()
                } else {
                    format!("fired {}", join(&fires))
                };
                c_lines.push(format!("  {id} ({by}): {}", problems.join("; ")));
            }
        }
    }
    if o.stages.a {
        println!("  {compared} commands compared: {a_differences} difference(s)");
        tally.a += a_differences;
    }
    if o.stages.b2 {
        println!("== B2 command output ({name}, ACE_COMPAT=extraction)");
        let shown = b2_lines.len().min(o.max_diffs);
        for line in &b2_lines[..shown] {
            println!("{line}");
        }
        if b2_lines.len() > shown {
            println!("  ({} more not shown)", b2_lines.len() - shown);
        }
        println!(
            "  {compared} commands compared: {b2_explained} explained, {b2_unexplained} unexplained difference(s)"
        );
        tally.b2_unexplained += b2_unexplained;
        tally.b2_explained += b2_explained;
    }
    if o.stages.c {
        // A report, not a check: every changed row is listed.
        println!("== C report ({name}): all deviations active against B2");
        for line in &c_lines {
            println!("{line}");
        }
        println!("  {compared} commands compared: {c_changed} changed (report only)");
        if c_deviations.is_empty() {
            println!("  no deviation fired");
        }
        for (id, rows) in &c_deviations {
            println!(
                "  {id}: fired in {} row(s), {} of them changed",
                rows.fired, rows.changed
            );
        }
    }
    Ok(())
}

/// One workload row of this corpus, with its arguments for the corpus.
struct WorkloadRow {
    id: String,
    args: Vec<String>,
}

/// The rows of `workloads` that list corpus `name`, minus the `--skip` prefixes, in file order.
fn workload_rows(o: &Options, workloads: &Path, name: &str) -> Result<Vec<WorkloadRow>, String> {
    let spec: Value = serde_json::from_str(
        &fs::read_to_string(workloads).map_err(|e| format!("{}: {e}", workloads.display()))?,
    )
    .map_err(|e| format!("{}: {e}", workloads.display()))?;
    let rows = spec["workloads"]
        .as_array()
        .ok_or("workload file has no workloads")?;
    let mut out = Vec::new();
    for row in rows {
        let id = row["id"].as_str().unwrap_or("?");
        let corpora = row["corpus"]
            .as_array()
            .map(|c| c.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        if !corpora.contains(&name) || o.skip.iter().any(|p| id.starts_with(p.as_str())) {
            continue;
        }
        let args = row
            .get(format!("{name}Args"))
            .or_else(|| row.get("args"))
            .and_then(Value::as_array);
        let Some(args) = args else { continue };
        out.push(WorkloadRow {
            id: id.to_owned(),
            args: args
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        });
    }
    Ok(out)
}

// ── embeddings stage (contract `embeddings.md` section 13) ────────────────────────────────

/// Arguments appended to every run of the embeddings stage.
const EMBED_TAIL: [&str; 3] = ["--json", "--quiet", "--root"];

/// The row's `--max` (`--max n` or `--max=n`), 5 when absent or unreadable.
fn row_max(args: &[String]) -> usize {
    let mut max = 5;
    for (i, arg) in args.iter().enumerate() {
        let value = match arg.strip_prefix("--max=") {
            Some(value) => Some(value),
            None if arg == "--max" => args.get(i + 1).map(String::as_str),
            None => None,
        };
        if let Some(n) = value.and_then(|v| v.trim().parse().ok()) {
            max = n;
        }
    }
    max
}

/// Hybrid and dense results are compared only while the oracle's sign-bit shortlist covers every
/// embedded symbol: `n <= max(16 · max, 800)` (deviation 1, exact scan).
fn within_bound(embedded: u64, max: usize) -> bool {
    embedded <= (16 * max as u64).max(800)
}

/// The hybrid (`--no-embed` removed) and dense (`--embed-only` added, not for `--exact`) rows
/// derived from one `query.` workload row: (stage row id, args, max).
fn vector_rows(row: &WorkloadRow) -> Vec<(String, Vec<String>, usize)> {
    let hybrid: Vec<String> = row
        .args
        .iter()
        .filter(|a| a.as_str() != "--no-embed")
        .cloned()
        .collect();
    let max = row_max(&hybrid);
    let mut out = Vec::new();
    if !hybrid.iter().any(|a| a == "--exact") {
        let mut dense = hybrid.clone();
        dense.push("--embed-only".into());
        out.push((format!("dense:{}", row.id), dense, max));
    }
    out.insert(0, (format!("hybrid:{}", row.id), hybrid, max));
    out
}

/// One run of the oracle under the fake embedder.
fn oracle_fake(
    o: &Options,
    root: &Path,
    index: &Path,
    args: &[String],
) -> Result<RowOutput, String> {
    Command::new(&o.node)
        .arg(&o.oracle_cli)
        .args(args)
        .args(EMBED_TAIL)
        .arg(root)
        .current_dir(root)
        .env("ACE_INDEX_DIR", index)
        .env("ACE_NO_DAEMON", "1")
        .env("ACE_EMBEDDER", "fake")
        .output()
        .map(|out| RowOutput::from(&out))
        .map_err(|e| format!("oracle {}: {e}", args.join(" ")))
}

/// One run of the Rust build in `profile` under the fake embedder.
fn rust_fake(
    o: &Options,
    profile: Profile,
    root: &Path,
    index: &Path,
    args: &[String],
    trace: Option<&Path>,
) -> Result<RowOutput, String> {
    if let Some(trace) = trace {
        let _ = fs::remove_file(trace);
    }
    rust_command(o, profile, trace)
        .args(args)
        .args(EMBED_TAIL)
        .arg(root)
        .current_dir(root)
        .env("ACE_INDEX_DIR", index)
        .env("ACE_EMBEDDER", "fake")
        .output()
        .map(|out| RowOutput::from(&out))
        .map_err(|e| format!("rust {}: {e}", args.join(" ")))
}

/// The embeddings stage's counters and report lines.
struct EmbedStage<'a> {
    o: &'a Options,
    sides: &'a Sides,
    root: &'a Path,
    trace: PathBuf,
    compared: usize,
    a_differences: usize,
    b2_lines: Vec<String>,
    b2_unexplained: usize,
    b2_explained: usize,
}

impl EmbedStage<'_> {
    /// Runs one row on the oracle and on Stage A's build and compares them; a read-only row is
    /// also run in the B2 profile (command deviations active) and attributed. Returns the
    /// oracle's output.
    fn row(&mut self, id: &str, args: &[String], read_only: bool) -> Result<RowOutput, String> {
        let (o, sides, root) = (self.o, self.sides, self.root);
        let oracle = oracle_fake(o, root, &sides.oracle_index, args)?;
        let rust = rust_fake(o, Profile::Compat, root, &sides.rust_index, args, None)?;
        self.compared += 1;
        let problems = row_problems(&oracle, &rust, "oracle", "rust");
        if !problems.is_empty() {
            self.a_differences += 1;
            if self.a_differences <= o.max_diffs {
                println!("  {id}: {}", problems.join("; "));
            }
        }
        if read_only && o.stages.b2 {
            let b2 = rust_fake(
                o,
                Profile::Commands,
                root,
                &sides.rust_index,
                args,
                Some(&self.trace),
            )?;
            let fires: BTreeSet<String> =
                read_trace(&self.trace)?.into_values().flatten().collect();
            let problems = row_problems(&oracle, &b2, "oracle", "rust");
            if !problems.is_empty() {
                if fires.is_empty() {
                    self.b2_unexplained += 1;
                    self.b2_lines
                        .push(format!("  unexplained {id}: {}", problems.join("; ")));
                } else {
                    self.b2_explained += 1;
                    self.b2_lines.push(format!(
                        "  explained {id} by {}: {}",
                        join(&fires),
                        problems.join("; ")
                    ));
                }
            }
        }
        Ok(oracle)
    }
}

/// `data.<key>` of a run's JSON as an unsigned number.
fn data_count(output: &RowOutput, key: &str) -> Option<u64> {
    output.json.as_ref().ok()?["data"][key].as_u64()
}

/// `embed`, `stats`, the hybrid and dense rows within the bound, the `embed.` and `hybrid.` rows,
/// and a final `embed` that must find nothing pending, on the command stage's indexes.
fn compare_embeddings(
    o: &Options,
    sides: &Sides,
    root: &Path,
    rows: &[WorkloadRow],
    work: &Path,
    tally: &mut Tally,
) -> Result<(), String> {
    println!("== embeddings (ACE_EMBEDDER=fake)");
    let mut stage = EmbedStage {
        o,
        sides,
        root,
        trace: work.join("trace-embed-row.jsonl"),
        compared: 0,
        a_differences: 0,
        b2_lines: Vec::new(),
        b2_unexplained: 0,
        b2_explained: 0,
    };
    let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    stage.row("embed", &words(&["embed"]), false)?;
    let stats = stage.row("stats", &words(&["stats"]), true)?;
    let embedded = stats
        .json
        .as_ref()
        .ok()
        .and_then(|v| v["data"]["vectors"]["embedded"].as_u64())
        .ok_or("oracle stats has no data.vectors.embedded")?;
    let mut skipped = 0;
    for row in rows.iter().filter(|r| r.id.starts_with("query.")) {
        for (id, args, max) in vector_rows(row) {
            if within_bound(embedded, max) {
                stage.row(&id, &args, true)?;
            } else {
                skipped += 1;
            }
        }
    }
    for row in rows {
        if row.id.starts_with("embed.") {
            stage.row(&row.id, &row.args, false)?;
        } else if row.id.starts_with("hybrid.") {
            let is_query = row.args.first().is_some_and(|a| a == "query");
            if is_query && !within_bound(embedded, row_max(&row.args)) {
                skipped += 1;
            } else {
                stage.row(&row.id, &row.args, true)?;
            }
        }
    }
    let again = stage.row("embed (again)", &words(&["embed"]), false)?;
    let pending: Vec<Option<u64>> = ["embedded", "reused", "total"]
        .iter()
        .map(|key| data_count(&again, key))
        .collect();
    if pending != [Some(0), Some(0), Some(0)] {
        stage.a_differences += 1;
        println!("  embed (again): oracle reports {pending:?} for embedded, reused, total, not 0");
    }
    println!(
        "  {} embedding rows compared, {skipped} skipped (exact scan, {embedded} embedded symbols): {} difference(s)",
        stage.compared, stage.a_differences
    );
    tally.a += stage.a_differences;
    if o.stages.b2 {
        println!("== B2 embeddings (ACE_COMPAT=extraction)");
        let shown = stage.b2_lines.len().min(o.max_diffs);
        for line in &stage.b2_lines[..shown] {
            println!("{line}");
        }
        if stage.b2_lines.len() > shown {
            println!("  ({} more not shown)", stage.b2_lines.len() - shown);
        }
        println!(
            "  {} explained, {} unexplained difference(s)",
            stage.b2_explained, stage.b2_unexplained
        );
        tally.b2_unexplained += stage.b2_unexplained;
        tally.b2_explained += stage.b2_explained;
    }
    Ok(())
}

/// `data.vectors` of a `stats` run, for comparing vector counts only.
fn vectors_of(output: &RowOutput) -> RowOutput {
    RowOutput {
        code: output.code,
        json: output
            .json
            .as_ref()
            .map(|v| v["data"]["vectors"].clone())
            .map_err(Clone::clone),
    }
}

/// Edit sequence, after a dump step: `embed` on both sides (relink and embed counts), then the
/// `stats` vectors. Returns the number of differing checks.
fn embed_step(o: &Options, seq: &Sides, root: &Path, label: &str) -> Result<usize, String> {
    println!("== {label}: embed (ACE_EMBEDDER=fake)");
    let mut differences = 0;
    for (what, args, vectors_only) in [
        ("embed", vec!["embed".to_owned()], false),
        ("stats vectors", vec!["stats".to_owned()], true),
    ] {
        let mut oracle = oracle_fake(o, root, &seq.oracle_index, &args)?;
        let mut rust = rust_fake(o, Profile::Compat, root, &seq.rust_index, &args, None)?;
        if vectors_only {
            oracle = vectors_of(&oracle);
            rust = vectors_of(&rust);
        }
        let problems = row_problems(&oracle, &rust, "oracle", "rust");
        if problems.is_empty() {
            let shown = oracle.json.as_ref().map(|v| match vectors_only {
                true => brief(v),
                false => format!(
                    "embedded {}, reused {}, total {}",
                    v["data"]["embedded"], v["data"]["reused"], v["data"]["total"]
                ),
            });
            println!("  {what}: same ({})", shown.unwrap_or_default());
        } else {
            differences += 1;
            println!("  {what}: {}", problems.join("; "));
        }
    }
    Ok(differences)
}

/// End of the edit sequence: `reindex` on both sides, then the `stats` vectors (relinked from the
/// vector cache).
fn reindex_vectors_step(o: &Options, seq: &Sides, root: &Path) -> Result<usize, String> {
    println!("== edit sequence: reindex, then stats vectors (ACE_EMBEDDER=fake)");
    let reindex = vec!["reindex".to_owned()];
    let stats = vec!["stats".to_owned()];
    let mut differences = 0;
    let oracle = oracle_fake(o, root, &seq.oracle_index, &reindex)?;
    let rust = rust_fake(o, Profile::Compat, root, &seq.rust_index, &reindex, None)?;
    let problems = row_problems(&oracle, &rust, "oracle", "rust");
    if !problems.is_empty() {
        differences += 1;
        println!("  reindex: {}", problems.join("; "));
    }
    let oracle = vectors_of(&oracle_fake(o, root, &seq.oracle_index, &stats)?);
    let rust = vectors_of(&rust_fake(
        o,
        Profile::Compat,
        root,
        &seq.rust_index,
        &stats,
        None,
    )?);
    let problems = row_problems(&oracle, &rust, "oracle", "rust");
    if problems.is_empty() {
        let shown = oracle.json.as_ref().map(brief).unwrap_or_default();
        println!("  stats vectors: same ({shown})");
    } else {
        differences += 1;
        println!("  stats vectors: {}", problems.join("; "));
    }
    Ok(differences)
}

fn join(ids: &BTreeSet<String>) -> String {
    ids.iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dump_of(rows: &[(&str, Value)]) -> BTreeMap<String, Value> {
        rows.iter()
            .map(|(path, symbols)| {
                (
                    path.to_string(),
                    json!({"path": path, "tokens": 1, "symbols": symbols, "imports": [], "refs": []}),
                )
            })
            .collect()
    }

    #[test]
    fn stages_parse() {
        assert_eq!(
            Stages::parse("A").unwrap(),
            Stages {
                a: true,
                b1: false,
                b2: false,
                c: false
            }
        );
        assert_eq!(Stages::parse("a,b,c").unwrap(), Stages::ALL);
        assert_eq!(
            Stages::parse("B2,C").unwrap(),
            Stages {
                a: false,
                b1: false,
                b2: true,
                c: true
            }
        );
        assert!(Stages::parse("").is_err());
        assert!(Stages::parse("D").is_err());
    }

    #[test]
    fn traces_parse_by_path() {
        let fires = parse_trace(
            "{\"deviation\":\"X3-doc\",\"path\":\"a.ts\"}\n\n{\"deviation\":\"X1-go\",\"path\":\"a.ts\"}\n{\"deviation\":\"Q1\",\"path\":\"-\"}\n",
        )
        .unwrap();
        assert_eq!(fires.len(), 2);
        assert_eq!(join(&fires["a.ts"]), "X1-go, X3-doc");
        assert_eq!(join(&fires["-"]), "Q1");
        assert!(parse_trace("{\"path\":\"a\"}").is_err());
        assert!(parse_trace("not json").is_err());
        assert!(
            read_trace(Path::new("/nonexistent/ace-trace.jsonl"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn b1_explains_only_files_with_a_fire() {
        let oracle = dump_of(&[
            ("a.ts", json!([1])),
            ("b.ts", json!([2])),
            ("c.ts", json!([3])),
        ]);
        let rust = dump_of(&[
            ("a.ts", json!([1, 9])),
            ("b.ts", json!([2, 9])),
            ("c.ts", json!([3])),
        ]);
        let mut fires: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        // A fire on an unchanged file explains nothing; a command-time fire explains no file.
        fires
            .entry("c.ts".into())
            .or_default()
            .insert("X3-doc".into());
        fires.entry("-".into()).or_default().insert("Q1".into());
        assert_eq!(
            attribute_dump_differences(0, &oracle, &rust, &fires),
            (2, 0)
        );
        fires
            .entry("a.ts".into())
            .or_default()
            .insert("X3-doc".into());
        assert_eq!(
            attribute_dump_differences(0, &oracle, &rust, &fires),
            (1, 1)
        );
        fires
            .entry("b.ts".into())
            .or_default()
            .insert("X1-go".into());
        assert_eq!(
            attribute_dump_differences(0, &oracle, &rust, &fires),
            (0, 2)
        );
        // Nothing differs: nothing to explain.
        assert_eq!(
            attribute_dump_differences(0, &oracle, &oracle, &BTreeMap::new()),
            (0, 0)
        );
        assert_eq!(report_dump_differences(0, &oracle, &rust), 2);
    }

    #[test]
    fn rows_compare_on_exit_code_and_masked_json() {
        let row = |code, json: Value| RowOutput {
            code: Some(code),
            json: Ok(json),
        };
        let a = row(0, json!({"ok": true, "data": [1]}));
        assert!(row_problems(&a, &row(0, json!({"ok": true, "data": [1]})), "x", "y").is_empty());
        assert_eq!(
            row_problems(&a, &row(2, json!({"ok": true, "data": [1]})), "x", "y").len(),
            1
        );
        let problems = row_problems(&a, &row(0, json!({"ok": true, "data": [2]})), "x", "y");
        assert_eq!(problems, ["JSON differs (at /data/0: oracle 1 / rust 2)"]);
    }

    #[test]
    fn vector_rows_follow_the_contract() {
        let words = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let row = WorkloadRow {
            id: "query.lexical".into(),
            args: words(&["query", "a b", "--no-embed", "--max", "10"]),
        };
        let derived = vector_rows(&row);
        assert_eq!(derived.len(), 2);
        assert_eq!(derived[0].0, "hybrid:query.lexical");
        assert_eq!(derived[0].1, words(&["query", "a b", "--max", "10"]));
        assert_eq!(derived[0].2, 10);
        assert_eq!(derived[1].0, "dense:query.lexical");
        assert_eq!(
            derived[1].1,
            words(&["query", "a b", "--max", "10", "--embed-only"])
        );
        let exact = WorkloadRow {
            id: "query.exact".into(),
            args: words(&["query", "Foo", "--exact", "--no-embed"]),
        };
        let derived = vector_rows(&exact);
        assert_eq!(derived.len(), 1);
        assert_eq!(derived[0].1, words(&["query", "Foo", "--exact"]));
        assert_eq!(derived[0].2, 5);
        assert_eq!(row_max(&words(&["query", "x", "--max=60"])), 60);
        // max(16 · max, 800).
        assert!(within_bound(800, 5));
        assert!(!within_bound(801, 5));
        assert!(within_bound(960, 60));
        assert!(!within_bound(961, 60));
    }

    #[test]
    fn profiles_set_the_compatibility_switch() {
        let o = Options {
            corpus: PathBuf::new(),
            name: None,
            workloads: None,
            rust_cmd: vec!["ace".into()],
            rust_env: vec![
                ("ACE_COMPAT".into(), "ignored".into()),
                ("X".into(), "1".into()),
            ],
            oracle_cli: PathBuf::new(),
            node: "node".into(),
            slice_ext: None,
            keep_slice: None,
            skip: Vec::new(),
            threads_stage: true,
            edit_sequence: true,
            embed_stage: true,
            max_diffs: 10,
            stages: Stages::ALL,
        };
        let env_of = |command: &Command| -> BTreeMap<String, Option<String>> {
            command
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };
        let compat = env_of(&rust_command(&o, Profile::Compat, None));
        assert_eq!(compat["ACE_COMPAT"].as_deref(), Some("all"));
        assert_eq!(compat["X"].as_deref(), Some("1"));
        assert_eq!(compat["ACE_DEVIATION_TRACE"], None);
        let default = env_of(&rust_command(&o, Profile::Default, Some(Path::new("/t"))));
        assert_eq!(default["ACE_COMPAT"], None);
        assert_eq!(default["ACE_DEVIATION_TRACE"].as_deref(), Some("/t"));
        let commands = env_of(&rust_command(&o, Profile::Commands, None));
        assert_eq!(commands["ACE_COMPAT"].as_deref(), Some("extraction"));
    }
}
