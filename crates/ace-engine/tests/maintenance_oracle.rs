//! Differential checks: the same `reindex` / `cache` scenario through the oracle CLI
//! (`ACE_NO_DAEMON=1 node dist/cli.js ...`) and through the engine functions (via the test-only
//! front end in `support/maint_cli.rs`), compared on exit code, stdout and stderr.
//!
//! Needs Node and a built oracle (`dist/cli.js`), so it is ignored by default:
//! `cargo test -p ace-engine --test maintenance_oracle -- --ignored --nocapture`.
//!
//! Each side gets its own index directory, home and cache directories (`*-node`, `*-rust`) over
//! the same fixture roots. Masks: those side names, elapsed milliseconds, ISO timestamps,
//! `schemaVersion` (registered), `index.db` -> `ace.db` in oracle output (decision (c)), and
//! `sizeBytes` where both sides built real (different-format) databases. Every remaining
//! difference must be listed as explained in its scenario. The Rust side runs with every
//! registered deviation off (`ACE_COMPAT=all`).

#[path = "support/maint_cli.rs"]
mod maint_cli;

use ace_core::deviation;
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Node,
    Rust,
}

impl Side {
    fn name(self) -> &'static str {
        match self {
            Side::Node => "node",
            Side::Rust => "rust",
        }
    }
}

struct Ctx<'a> {
    base: &'a Path,
    side: Side,
}

impl Ctx<'_> {
    fn path(&self, name: &str) -> PathBuf {
        self.base.join(format!("{name}-{}", self.side.name()))
    }
    fn idx(&self) -> PathBuf {
        self.path("idx")
    }
    fn root(&self, name: &str) -> PathBuf {
        self.base.join("roots").join(name)
    }
}

type Setup = Box<dyn Fn(&Ctx)>;
type EnvFn = Box<dyn Fn(&Ctx) -> Vec<(String, Option<String>)>>;
type PathFn = Box<dyn Fn(&Ctx) -> PathBuf>;
type SharedSetup = Box<dyn Fn(&Path)>;

struct Scenario {
    id: &'static str,
    argv: Vec<String>,
    cwd: PathFn,
    /// Variable overrides on top of the defaults (`None` unsets).
    env: EnvFn,
    /// Run once before both sides (changes to the shared fixture roots).
    shared: Option<SharedSetup>,
    /// Run for each side before it runs (its own index directory).
    side: Option<Setup>,
    mask_sizes: bool,
    /// Why the outputs may differ (a registered deviation); `None` means they must be equal.
    explained: Option<&'static str>,
}

fn scenario(id: &'static str, argv: &str, cwd: &'static str) -> Scenario {
    Scenario {
        id,
        argv: argv.split_whitespace().map(str::to_string).collect(),
        cwd: Box::new(move |ctx: &Ctx| ctx.root(cwd)),
        env: Box::new(|_| Vec::new()),
        shared: None,
        side: None,
        mask_sizes: false,
        explained: None,
    }
}

impl Scenario {
    fn env(mut self, env: impl Fn(&Ctx) -> Vec<(String, Option<String>)> + 'static) -> Self {
        self.env = Box::new(env);
        self
    }
    fn cwd(mut self, cwd: impl Fn(&Ctx) -> PathBuf + 'static) -> Self {
        self.cwd = Box::new(cwd);
        self
    }
    fn shared(mut self, setup: impl Fn(&Path) + 'static) -> Self {
        self.shared = Some(Box::new(setup));
        self
    }
    fn side(mut self, setup: impl Fn(&Ctx) + 'static) -> Self {
        self.side = Some(Box::new(setup));
        self
    }
    fn sizes(mut self) -> Self {
        self.mask_sizes = true;
        self
    }
    fn explained(mut self, why: &'static str) -> Self {
        self.explained = Some(why);
        self
    }
    fn arg(mut self, arg: impl Into<String>) -> Self {
        self.argv.push(arg.into());
        self
    }
}

fn var(name: &str, value: impl Into<String>) -> (String, Option<String>) {
    (name.to_string(), Some(value.into()))
}

fn unset(name: &str) -> (String, Option<String>) {
    (name.to_string(), None)
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `new Date(ms).toISOString()`.
fn iso(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let in_day = ms.rem_euclid(86_400_000);
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let doe = shifted.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1000 % 60,
        in_day % 1000
    )
}

fn now_ms() -> i64 {
    ace_engine::location::now_ms()
}

fn write_cache_dir(idx: &Path, name: &str, root_json: Option<String>, files: &[(&str, usize)]) {
    let directory = idx.join(name);
    std::fs::create_dir_all(&directory).expect("mkdir");
    if let Some(body) = root_json {
        std::fs::write(directory.join("root.json"), body).expect("root.json");
    }
    for (file, size) in files {
        std::fs::write(directory.join(file), "x".repeat(*size)).expect("file");
    }
}

fn meta(root: &Path, last_used: &str) -> String {
    serde_json::json!({"root": text(root), "createdAt": "2026-01-01T00:00:00.000Z", "lastUsedAt": last_used})
        .to_string()
}

#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
fn scenarios() -> Vec<Scenario> {
    let r1_reason = "decision (b): reindex builds once, so the oracle's second pass of progress lines is absent";
    vec![
        scenario("R1 reindex cold (text)", "reindex", "a"),
        scenario("R2 reindex warm (text)", "reindex", "a"),
        scenario("R3 reindex --json warm", "reindex --json", "a"),
        scenario("R4 reindex --quiet", "reindex --quiet", "a"),
        scenario("R5 reindex interval 0", "reindex", "a")
            .env(|_| vec![var("ACE_PROGRESS_INTERVAL_MS", "0")])
            .explained(r1_reason),
        scenario("S7r reindex after one new file", "reindex", "a")
            .shared(|base| {
                std::fs::write(base.join("roots/a/a3.ts"), "export const a3 = 3;\n").expect("a3")
            }),
        scenario("S4r reindex interval 0x0 --quiet", "reindex --quiet", "a")
            .env(|_| vec![var("ACE_PROGRESS_INTERVAL_MS", "0x0")]),
        scenario("R7 reindex --root missing", "reindex --root", "a")
            .cwd(|ctx| ctx.root("a"))
            .arg("/nonexistent/m2a/nope"),
        scenario("R8 reindex empty root --json", "reindex --json", "empty"),
        scenario("Rb reindex --root b --quiet", "reindex --quiet --root", "a")
            .arg("ROOT_B"),
        scenario("U1 cache", "cache", "a"),
        scenario("U2 cache bogus --json", "cache bogus --json", "a"),
        scenario("U3 cache list extra", "cache list extra", "a"),
        scenario("U4 cache list --all", "cache list --all", "a"),
        scenario("U5 cache clear --all --root a --json", "cache clear --all --json --root", "a")
            .arg("ROOT_A"),
        scenario("U6 cache list --older-than 3d", "cache list --older-than 3d", "a"),
        scenario("U7 cache prune --older-than bad --json", "cache prune --older-than bad --json", "a"),
        scenario("U8 cache prune --older-than=", "cache prune --older-than=", "a"),
        scenario("U9 cache prune --older-than 1.5d", "cache prune --older-than 1.5d", "a"),
        scenario(
            "U10 cache prune --older-than 99999999999999999d",
            "cache prune --older-than 99999999999999999d",
            "a",
        ),
        scenario("U12 cache clear --root missing --json", "cache clear --json --root", "a")
            .arg("/nonexistent/m2a/nope"),
        scenario("U11 cache list --root missing --json", "cache list --json --root", "a")
            .arg("/nonexistent/m2a/nope")
            .sizes(),
        scenario("U13 cache list --all=false (text)", "cache list --all=false", "a").sizes(),
        scenario("K9 cache clear, ACE_ROOT missing", "cache clear", "a")
            .env(|_| vec![var("ACE_ROOT", "/nonexistent/m2a/nope")]),
        scenario("K10 cache list --json, ACE_ROOT missing", "cache list --json", "a")
            .env(|_| vec![var("ACE_ROOT", "/nonexistent/m2a/nope")])
            .sizes(),
        scenario("B2 cache clear --root other --json", "cache clear --json --root", "a")
            .arg("ROOT_OTHER"),
        scenario("D4 cache clear --root local --json (repo-local)", "cache clear --json --root", "a")
            .arg("ROOT_LOCAL")
            .env(|ctx| vec![unset("ACE_INDEX_DIR"), var("XDG_CACHE_HOME", text(&ctx.path("xdg")))]),
        scenario("K8 cache clear --json with ACE_ROOT=b from the base", "cache clear --json", "a")
            .cwd(|ctx| ctx.base.to_path_buf())
            .env(|ctx| vec![var("ACE_ROOT", text(&ctx.root("b")))]),
        scenario("K1 cache clear --json (cwd a)", "cache clear --json", "a"),
        scenario("K2 cache clear text (cwd a, nothing cached)", "cache clear", "a"),
        scenario("K4a cache clear --all --json (real indexes)", "cache clear --all --json", "b"),
        scenario("L1 cache list --json (synthetic)", "cache list --json", "b").side(|ctx| {
            let idx = ctx.idx();
            let b = ctx.root("b");
            let now = iso(now_ms());
            write_cache_dir(&idx, "0000000000000001", Some(meta(&b, &now)), &[]);
            write_cache_dir(
                &idx,
                "0000000000000002",
                Some(r#"{"root":5,"createdAt":"x","lastUsedAt":"y"}"#.to_string()),
                &[("index.db", 3)],
            );
            write_cache_dir(
                &idx,
                "0000000000000003",
                Some(meta(&b, &now)),
                &[("index.db", 5), ("index.db-wal", 7)],
            );
            write_cache_dir(&idx, "ABCDEF0123456789", Some(meta(&b, &now)), &[("index.db", 1)]);
            write_cache_dir(&idx, "notahash", Some(meta(&b, &now)), &[("index.db", 1)]);
            std::fs::write(idx.join("00000000000000ff"), "file").expect("file");
        }),
        scenario("L2 cache list (synthetic, text)", "cache list", "b"),
        scenario("P1 cache list --json (extra keys, garbage date)", "cache list --json", "b").side(
            |ctx| {
                let a = ctx.root("a");
                write_cache_dir(
                    &ctx.idx(),
                    "00000000000000a1",
                    Some(format!(
                        r#"{{"extra":1,"root":{},"createdAt":"c","lastUsedAt":"garbage"}}"#,
                        Value::String(text(&a))
                    )),
                    &[("index.db", 4)],
                );
            },
        ),
        scenario("P2 cache prune --older-than 50d --json", "cache prune --older-than 50d --json", "b")
            .side(|ctx| {
                let old = iso(now_ms() - 40 * 86_400_000);
                write_cache_dir(
                    &ctx.idx(),
                    "00000000000000b1",
                    Some(meta(&ctx.root("b"), &old)),
                    &[("index.db", 2)],
                );
                write_cache_dir(
                    &ctx.idx(),
                    "00000000000000b2",
                    Some(meta(&ctx.base.join("roots/gone"), &old)),
                    &[("index.db", 2), ("index.db-wal", 1)],
                );
            }),
        scenario("P3 cache prune (default 30d, text)", "cache prune", "b"),
        scenario("P4 cache list (text)", "cache list", "b"),
        scenario("K12 cache prune --older-than 007d --json", "cache prune --older-than 007d --json", "b"),
        scenario("K11 cache prune --older-than 0d", "cache prune --older-than 0d", "b"),
        scenario("K4 cache clear --all --json (synthetic)", "cache clear --all --json", "b"),
        scenario("K5 cache clear --all text (nothing left)", "cache clear --all", "b"),
        scenario("K7 cache list, base missing (text)", "cache list", "b")
            .env(|ctx| vec![var("ACE_INDEX_DIR", text(&ctx.path("missing")))]),
        scenario("K6 cache list --json, base missing", "cache list --json", "b")
            .env(|ctx| vec![var("ACE_INDEX_DIR", text(&ctx.path("missing")))]),
        scenario("I1 cache list, base is a file (text)", "cache list", "b")
            .env(|ctx| vec![var("ACE_INDEX_DIR", text(&ctx.base.join("basefile")))])
            .explained("registered: the internal error text is the Rust I/O message, not Node's ENOTDIR text"),
        scenario("I2 cache list --json, base is a file", "cache list --json", "b")
            .env(|ctx| vec![var("ACE_INDEX_DIR", text(&ctx.base.join("basefile")))])
            .explained("registered: the internal error text is the Rust I/O message, not Node's ENOTDIR text"),
        scenario("E2 cache list --json, ACE_INDEX_DIR empty", "cache list --json", "b")
            .cwd(|ctx| ctx.path("cwdbase"))
            .env(|_| vec![var("ACE_INDEX_DIR", "")])
            .side(|ctx| {
                write_cache_dir(
                    &ctx.path("cwdbase"),
                    "00000000000000e1",
                    Some(meta(&ctx.root("b"), &iso(now_ms()))),
                    &[("index.db", 6)],
                );
            }),
        scenario("E3 cache clear --all, ACE_INDEX_DIR empty", "cache clear --all", "b")
            .cwd(|ctx| ctx.path("cwdbase"))
            .env(|_| vec![var("ACE_INDEX_DIR", "")])
            .explained("decision (a): Rust refuses to delete directories from the working directory; the oracle deletes every 16-hex directory there"),
    ]
}

fn substitute(arg: &str, ctx: &Ctx) -> String {
    match arg {
        "ROOT_A" => text(&ctx.root("a")),
        "ROOT_B" => text(&ctx.root("b")),
        "ROOT_OTHER" => text(&ctx.root("other")),
        "ROOT_LOCAL" => text(&ctx.root("local")),
        other => other.to_string(),
    }
}

fn variables(ctx: &Ctx, scenario: &Scenario) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    vars.insert("ACE_NO_DAEMON".to_string(), "1".to_string());
    vars.insert("HOME".to_string(), text(&ctx.path("home")));
    vars.insert("ACE_INDEX_DIR".to_string(), text(&ctx.idx()));
    vars.insert("ACE_THREADS".to_string(), "2".to_string());
    for (name, value) in (scenario.env)(ctx) {
        match value {
            Some(value) => vars.insert(name, value),
            None => vars.remove(&name),
        };
    }
    vars
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn run_node(argv: &[String], cwd: &Path, vars: &BTreeMap<String, String>) -> maint_cli::Output {
    let output = Command::new("node")
        .arg(repo_root().join("dist/cli.js"))
        .args(argv)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(vars)
        .output()
        .expect("run node");
    maint_cli::Output {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

struct Masks {
    side: Regex,
    ms: Regex,
    iso: Regex,
    bytes: Regex,
}

impl Masks {
    fn new() -> Masks {
        Masks {
            side: Regex::new(r"-(node|rust)\b").expect("re"),
            ms: Regex::new(r"\d+ms\b").expect("re"),
            iso: Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").expect("re"),
            bytes: Regex::new(r"\d+ bytes").expect("re"),
        }
    }

    fn string(&self, text: &str, side: Side, sizes: bool) -> String {
        let mut out = self.side.replace_all(text, "-SIDE").into_owned();
        if side == Side::Node {
            out = out.replace("/index.db", "/ace.db");
        }
        out = self.ms.replace_all(&out, "Nms").into_owned();
        out = self.iso.replace_all(&out, "<TS>").into_owned();
        if sizes {
            out = self.bytes.replace_all(&out, "N bytes").into_owned();
        }
        out
    }

    fn value(&self, value: &mut Value, side: Side, sizes: bool) {
        match value {
            Value::String(text) => *text = self.string(text, side, sizes),
            Value::Array(items) => items
                .iter_mut()
                .for_each(|item| self.value(item, side, sizes)),
            Value::Object(map) => {
                map.shift_remove("schemaVersion");
                for (key, item) in map.iter_mut() {
                    if key == "elapsedMs" || (sizes && key == "sizeBytes") {
                        *item = Value::from(0);
                    } else {
                        self.value(item, side, sizes);
                    }
                }
            }
            _ => {}
        }
    }

    fn stdout(&self, text: &str, side: Side, sizes: bool) -> String {
        match serde_json::from_str::<Value>(text) {
            Ok(mut value) if text.trim_start().starts_with('{') => {
                self.value(&mut value, side, sizes);
                format!("{value:#}\n")
            }
            _ => self.string(text, side, sizes),
        }
    }
}

fn prepare_fixture(base: &Path) {
    let roots = base.join("roots");
    for (path, content) in [
        ("a/a1.ts", "export const a1 = 1;\n"),
        ("a/a2.ts", "export function a2() { return 2; }\n"),
        ("b/b.ts", "export class B {}\n"),
        ("other/o.ts", "export const o = 1;\n"),
        ("other/.ace.json", "{\"indexDir\":\"other\"}"),
        ("local/l.ts", "export const l = 1;\n"),
        ("local/.ace.json", "{\"indexDir\":\".\"}"),
        ("local/.ace-index.db", "local"),
        ("local/.ace.db", "local"),
    ] {
        let file = roots.join(path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(file, content).expect("write");
    }
    std::fs::create_dir_all(roots.join("empty")).expect("empty");
    std::fs::write(base.join("basefile"), "x").expect("basefile");
    for side in ["node", "rust"] {
        std::fs::create_dir_all(base.join(format!("cwdbase-{side}"))).expect("cwdbase");
    }
}

#[test]
#[ignore = "needs node and dist/cli.js (the oracle)"]
fn maintenance_commands_match_the_oracle() {
    let base = ace_engine::platform::canonicalize(&std::env::temp_dir())
        .expect("canonical temp dir")
        .join(format!("m2a-oracle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("base");
    let base = ace_engine::platform::canonicalize(&base).expect("canonical");
    prepare_fixture(&base);
    let masks = Masks::new();
    let mut equal = 0;
    let mut explained = Vec::new();
    let mut unexplained = Vec::new();
    for scenario in scenarios() {
        if let Some(shared) = &scenario.shared {
            shared(&base);
        }
        let mut outputs = Vec::new();
        for side in [Side::Node, Side::Rust] {
            let ctx = Ctx { base: &base, side };
            if let Some(setup) = &scenario.side {
                setup(&ctx);
            }
            let argv: Vec<String> = scenario
                .argv
                .iter()
                .map(|arg| substitute(arg, &ctx))
                .collect();
            let cwd = (scenario.cwd)(&ctx);
            let vars = variables(&ctx, &scenario);
            let output = match side {
                Side::Node => run_node(&argv, &cwd, &vars),
                Side::Rust => {
                    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                    // The oracle's behaviour: every registered deviation off.
                    deviation::scoped(deviation::ALL, || maint_cli::run(&argv, &cwd, &vars))
                }
            };
            outputs.push(maint_cli::Output {
                code: output.code,
                stdout: masks.stdout(&output.stdout, side, scenario.mask_sizes),
                stderr: masks.string(&output.stderr, side, scenario.mask_sizes),
            });
        }
        let (node, rust) = (&outputs[0], &outputs[1]);
        if node == rust {
            equal += 1;
            println!("same       {}", scenario.id);
            if std::env::var_os("ACE_DIFF_VERBOSE").is_some() {
                println!("  both: {rust:?}");
            }
        } else if let Some(why) = scenario.explained {
            println!(
                "explained  {} ({why})\n  node: {node:?}\n  rust: {rust:?}",
                scenario.id
            );
            explained.push(scenario.id);
        } else {
            println!(
                "DIFFERENT  {}\n  node: {node:?}\n  rust: {rust:?}",
                scenario.id
            );
            unexplained.push(scenario.id);
        }
    }
    // The oracle's `clear --all` in E3 deleted the hex directory of its cwd; ours is still there.
    assert!(!base.join("cwdbase-node/00000000000000e1").exists());
    assert!(base.join("cwdbase-rust/00000000000000e1").exists());
    // Repo-local files survive both builds' `cache clear` (D4).
    assert_eq!(
        std::fs::read_to_string(base.join("roots/local/.ace.db")).expect("local"),
        "local"
    );
    println!(
        "{equal} same, {} explained, {} unexplained",
        explained.len(),
        unexplained.len()
    );
    let _ = std::fs::remove_dir_all(&base);
    assert!(
        unexplained.is_empty(),
        "unexplained differences: {unexplained:?}"
    );
}
