//! End-to-end tests for `ace setup` in isolated user and project directories.

use std::path::PathBuf;
use std::process::{Command, Output};

struct Sandbox {
    _base: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("home");
        let project = base.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        Self {
            _base: base,
            home,
            project,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ace"));
        cmd.arg("setup")
            .current_dir(&self.project)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("LOCALAPPDATA", self.home.join("local"))
            .env("XDG_CACHE_HOME", self.home.join("cache"))
            .env_remove("ACE_ROOT")
            .env_remove("ACE_INDEX_DIR");
        cmd
    }

    fn run(&self, agent: &str, flags: &[&str]) -> Output {
        self.command()
            .args(["--agent", agent])
            .args(flags)
            .output()
            .unwrap()
    }
}

fn success(out: &Output) {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn preview_is_read_only_and_check_tracks_application() {
    for agent in ["codex", "claude"] {
        let s = Sandbox::new();
        let preview = s.run(agent, &[]);
        success(&preview);
        assert!(!s.home.join(".codex").exists());
        assert!(!s.home.join(".claude").exists());
        assert!(!s.project.join("AGENTS.md").exists());
        assert!(!s.project.join("CLAUDE.md").exists());
        assert!(!s.run(agent, &["--check"]).status.success());
        success(&s.run(agent, &["--apply"]));
        success(&s.run(agent, &["--check"]));
    }
}

#[test]
fn apply_is_idempotent_and_rollback_restores_original_files() {
    let s = Sandbox::new();
    let config = s.home.join(".codex/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "# user config\n").unwrap();
    success(&s.run("codex", &["--apply"]));
    let config_applied = std::fs::read(&config).unwrap();
    success(&s.run("codex", &["--apply"]));
    assert_eq!(std::fs::read(&config).unwrap(), config_applied);
    let skill = s.home.join(".agents/skills/ace-code-navigation/SKILL.md");
    assert!(skill.is_file());
    success(&s.run("codex", &["--rollback"]));
    assert_eq!(std::fs::read_to_string(config).unwrap(), "# user config\n");
    assert!(!skill.exists());
}

#[test]
fn project_files_are_only_managed_with_project_flag() {
    let s = Sandbox::new();
    success(&s.run("claude", &["--apply"]));
    assert!(!s.project.join("CLAUDE.md").exists());
    success(&s.run("claude", &["--rollback"]));
    success(&s.run("claude", &["--project", "--apply"]));
    assert!(s.project.join("CLAUDE.md").is_file());
    success(&s.run("claude", &["--project", "--rollback"]));
    assert!(!s.project.join("CLAUDE.md").exists());
}

#[test]
fn rejects_malformed_agent_settings_without_overwriting_them() {
    let s = Sandbox::new();
    let settings = s.home.join(".claude/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "{ malformed").unwrap();
    let out = s.run("claude", &["--apply"]);
    assert!(!out.status.success());
    assert_eq!(std::fs::read_to_string(settings).unwrap(), "{ malformed");
}

#[test]
fn rollback_preserves_user_edits_to_managed_file() {
    let s = Sandbox::new();
    success(&s.run("codex", &["--apply"]));
    let skill = s.home.join(".agents/skills/ace-code-navigation/SKILL.md");
    std::fs::write(&skill, "user edit\n").unwrap();
    assert!(!s.run("codex", &["--rollback"]).status.success());
    assert_eq!(std::fs::read_to_string(skill).unwrap(), "user edit\n");
    assert!(s.home.join(".codex/config.toml").is_file());
}

#[test]
fn detects_agents_but_never_implicitly_applies() {
    let s = Sandbox::new();
    std::fs::create_dir(s.home.join(".codex")).unwrap();
    let preview = s.command().output().unwrap();
    success(&preview);
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(text.contains("codex (") && !text.contains("claude ("));
    for flags in [
        &["--apply"][..],
        &["--rollback"],
        &["--agent", "codex", "--check", "--apply"],
        &["--agent", "other", "--apply"],
    ] {
        assert_eq!(
            s.command().args(flags).output().unwrap().status.code(),
            Some(2)
        );
    }
    assert!(!s.home.join(".codex/config.toml").exists());
}

#[test]
fn custom_locations_and_project_notes_round_trip() {
    let s = Sandbox::new();
    let dir = s.home.join("other agent");
    let cache = s.home.join("index location");
    let instructions = s.project.join("AGENTS.md");
    let original = "My instructions\r\n";
    std::fs::write(&instructions, original).unwrap();
    let run = |mode: &str| {
        s.command()
            .env("CODEX_HOME", &dir)
            .env("ACE_INDEX_DIR", &cache)
            .args(["--agent", "codex", "--project", mode])
            .output()
            .unwrap()
    };
    success(&run("--apply"));
    success(&run("--apply"));
    let doc = std::fs::read_to_string(&instructions).unwrap();
    assert!(doc.starts_with(original));
    assert_eq!(doc.matches("<!-- ace-code-navigation -->").count(), 1);
    let config = std::fs::read_to_string(dir.join("config.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    assert_eq!(
        config["sandbox_workspace_write"]["writable_roots"][0].as_str(),
        cache.to_str()
    );
    success(&run("--rollback"));
    assert_eq!(std::fs::read_to_string(instructions).unwrap(), original);
}
