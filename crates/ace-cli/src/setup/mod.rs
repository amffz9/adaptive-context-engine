//! Agent setup is local-only. Never dispatch these writes to a daemon or MCP host.
mod config;
mod files;

use ace_engine::{
    commands::EnvVars,
    location::{self, Env},
};
use files::Change;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const USAGE: &str =
    "Usage: ace setup [--agent codex|claude] [--project] [--check | --apply | --rollback]
Preview by default. --check exits 1 for pending changes.
--apply installs the skill and grants cache write access. --project adds instructions here.
--rollback restores the last changed files. Both write modes require --agent.";
const SKILL: &str = "skills/ace-code-navigation";
const ASSETS: [(&str, &str); 3] = [
    (
        "SKILL.md",
        include_str!("../../../../skills/ace-code-navigation/SKILL.md"),
    ),
    (
        "references/sandbox-setup.md",
        include_str!("../../../../skills/ace-code-navigation/references/sandbox-setup.md"),
    ),
    (
        "agents/openai.yaml",
        include_str!("../../../../skills/ace-code-navigation/agents/openai.yaml"),
    ),
];
const NOTE: &str = "<!-- ace-code-navigation -->
Use the ace-code-navigation skill for code discovery. Start with `ace query` for concepts,
`ace search` for names and `ace inspect` for targeted reads.
<!-- /ace-code-navigation -->";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Preview,
    Check,
    Apply,
    Rollback,
}

struct Options<'a> {
    agent: Option<&'a str>,
    project: bool,
    mode: Mode,
}

fn parse(args: &[String]) -> Option<Options<'_>> {
    let mut args = args.iter().map(String::as_str);
    let mut opts = Options {
        agent: None,
        project: false,
        mode: Mode::Preview,
    };
    while let Some(arg) = args.next() {
        match arg {
            "--agent" if opts.agent.is_none() => {
                opts.agent = Some(match args.next()? {
                    a @ ("codex" | "claude") => a,
                    _ => return None,
                })
            }
            "--project" if !opts.project => opts.project = true,
            _ if opts.mode == Mode::Preview => {
                opts.mode = match arg {
                    "--apply" => Mode::Apply,
                    "--rollback" => Mode::Rollback,
                    "--check" => Mode::Check,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    (opts.agent.is_some() || matches!(opts.mode, Mode::Preview | Mode::Check)).then_some(opts)
}

fn home(vars: &EnvVars) -> io::Result<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    vars.get(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(std::env::home_dir)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("Cannot determine home directory"))
}

fn agent_dir(agent: &str, vars: &EnvVars, home: &Path) -> io::Result<PathBuf> {
    let key = if agent == "codex" {
        "CODEX_HOME"
    } else {
        "CLAUDE_CONFIG_DIR"
    };
    let path = vars
        .get(key)
        .map_or_else(|| home.join(format!(".{agent}")), PathBuf::from);
    if !path.is_absolute() {
        return Err(io::Error::other(format!("{key} must be absolute")));
    }
    Ok(path)
}

fn targets(agent: &str, dir: &Path, home: &Path, project: Option<&Path>) -> Vec<PathBuf> {
    let codex = agent == "codex";
    let mut paths = vec![dir.join(if codex {
        "config.toml"
    } else {
        "settings.json"
    })];
    let legacy = dir.join(SKILL);
    let skill = if codex && !legacy.join("SKILL.md").is_file() {
        home.join(".agents").join(SKILL)
    } else {
        legacy
    };
    paths.extend(
        ASSETS
            .iter()
            .map(|(name, _)| skill.join(name).components().collect::<PathBuf>()),
    );
    if let Some(project) = project {
        paths.push(project.join(if codex { "AGENTS.md" } else { "CLAUDE.md" }));
    }
    paths
}

fn plan(agent: &str, paths: Vec<PathBuf>, cache: &str) -> io::Result<Vec<Change>> {
    let mut changes = Vec::new();
    for (index, path) in paths.into_iter().enumerate() {
        let before = files::read(&path)?;
        let input = before.as_deref().unwrap_or_default();
        let after = if index == 0 {
            let edit = if agent == "codex" {
                config::codex
            } else {
                config::claude
            };
            edit(input, cache).map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?
        } else if let Some((_, asset)) = ASSETS.get(index - 1) {
            asset.to_string()
        } else if input.contains("<!-- ace-code-navigation -->") {
            input.to_string()
        } else {
            let sep = if input.is_empty() { "" } else { "\n\n" };
            format!("{input}{sep}{NOTE}\n")
        };
        let status = if input == after {
            "ok"
        } else if before.is_some() {
            "update"
        } else {
            "create"
        };
        println!("  {status} {}", path.display());
        if input != after {
            changes.push(Change {
                path,
                before,
                after,
            });
        }
    }
    Ok(changes)
}

fn run(opts: Options<'_>, cwd: &Path, vars: &EnvVars) -> io::Result<bool> {
    let home = home(vars)?;
    let env = Env::from_vars(vars);
    let cache = if env.ace_index_dir.is_some() {
        location::cache_directory(cwd, &env)
    } else {
        location::user_cache_directory(cwd, &env).join("ace")
    };
    if opts.mode != Mode::Rollback
        && (cache.parent().is_none() || home.starts_with(&cache) || cache == cwd)
    {
        return Err(io::Error::other(
            "Refusing a broad cache grant. Choose a dedicated ACE_INDEX_DIR.",
        ));
    }
    let cache = cache
        .to_str()
        .ok_or_else(|| io::Error::other("Non-UTF-8 cache directory"))?;
    let mut found = false;
    let mut pending = false;
    for agent in ["codex", "claude"] {
        if opts.agent.is_some_and(|a| a != agent) {
            continue;
        }
        let dir = agent_dir(agent, vars, &home)?;
        if opts.agent.is_none() && !dir.is_dir() {
            continue;
        }
        found = true;
        let paths = targets(agent, &dir, &home, opts.project.then_some(cwd));
        let journal = dir.join("ace-setup-backup.json");
        println!("{agent} ({})", dir.display());
        let _lock = if matches!(opts.mode, Mode::Apply | Mode::Rollback) {
            if opts.mode == Mode::Apply {
                fs::create_dir_all(&dir)?;
            }
            let lock = fs::File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join("ace-setup.lock"))?;
            lock.try_lock()
                .map_err(|_| io::Error::other("Cannot lock agent setup"))?;
            Some(lock)
        } else {
            None
        };
        if opts.mode == Mode::Rollback {
            files::rollback(&journal, &paths)?;
            continue;
        }
        println!(
            "  {} should include {cache}",
            if agent == "codex" {
                "sandbox_workspace_write.writable_roots"
            } else {
                "sandbox.filesystem.allowWrite"
            }
        );
        let changes = plan(agent, paths, cache)?;
        if changes.is_empty() {
            continue;
        }
        pending = true;
        if opts.mode == Mode::Apply {
            files::apply(&journal, &changes)?;
            println!("Applied. Backup: {}", journal.display());
        } else {
            println!(
                "Run ace setup --agent {agent}{} --apply to install.",
                if opts.project { " --project" } else { "" }
            );
        }
    }
    if !found {
        println!("No agent directories detected. Preview with --agent codex or --agent claude.");
    }
    Ok(opts.mode != Mode::Check || (found && !pending))
}

pub(super) fn main(args: &[String], cwd: &Path, vars: &EnvVars) -> i32 {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--help" | "-h"))
    {
        println!("{USAGE}");
        return 0;
    }
    let Some(opts) = parse(args) else {
        eprintln!("{USAGE}");
        return 2;
    };
    match run(opts, cwd, vars) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            eprintln!("ace setup: {e}");
            1
        }
    }
}
