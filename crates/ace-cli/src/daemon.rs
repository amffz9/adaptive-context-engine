//! `ace daemon`: `run` (hidden: a daemon in the foreground), `status`, `stop`, `jobs`, `cancel`.
//! The work is in `ace_daemon::lifecycle` and `ace_daemon::control`; this parses the arguments,
//! builds the daemon's core, and prints.

use crate::{help, new_core, with_worker};
use ace_daemon::control::{self, Printed, Target};
use ace_daemon::endpoint::{self, Carriers, StartSettings};
use ace_daemon::lifecycle::{self, DaemonSettings, Identity, RunEnd};
use ace_daemon::protocol::CancelRequest;
use ace_daemon::{CoreSettings, DAEMON_ROLE};
use ace_engine::commands::EnvVars;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// One parsed `ace daemon` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonArgs {
    command: DaemonCommand,
    root: Option<String>,
    json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DaemonCommand {
    Run,
    Status,
    Stop { now: bool },
    Jobs { all: bool },
    Cancel(CancelRequest),
    Help,
}

const USAGE: &str = "Usage: ace daemon status [--json] | stop [--now] | jobs [--all] [--json] | cancel <id> | cancel --all";

/// `argv` without its leading `daemon`.
fn parse(argv: &[String]) -> Result<DaemonArgs, String> {
    let mut words = argv.iter().skip(1);
    let mut command = None;
    let mut root = None;
    let (mut json, mut now, mut all) = (false, false, false);
    let mut job = None;
    while let Some(word) = words.next() {
        match word.as_str() {
            "--json" => json = true,
            "--now" => now = true,
            "--all" => all = true,
            "--help" | "-h" => command = Some("help"),
            "--quiet" | "--no-daemon" => {}
            "--root" => root = Some(words.next().ok_or("Missing value for --root")?.clone()),
            other if other.starts_with("--root=") => {
                root = Some(other["--root=".len()..].to_string())
            }
            other if other.starts_with('-') => return Err(format!("Unknown flag: {other}")),
            other if command.is_none() => {
                command = Some(match other {
                    "run" => "run",
                    "status" => "status",
                    "stop" => "stop",
                    "jobs" => "jobs",
                    "cancel" => "cancel",
                    "help" => "help",
                    _ => return Err(format!("Unknown daemon command: {other}")),
                });
            }
            other if command == Some("cancel") && job.is_none() => {
                job = Some(
                    other
                        .parse::<u64>()
                        .map_err(|_| format!("Not a job id: {other}"))?,
                );
            }
            other => return Err(format!("Unexpected argument: {other}")),
        }
    }
    let command = match command {
        None | Some("help") => DaemonCommand::Help,
        Some("run") => DaemonCommand::Run,
        Some("status") => DaemonCommand::Status,
        Some("stop") => DaemonCommand::Stop { now },
        Some("jobs") => DaemonCommand::Jobs { all },
        _ => match (job, all) {
            (Some(job), false) => DaemonCommand::Cancel(CancelRequest::Job { job }),
            (None, true) => DaemonCommand::Cancel(CancelRequest::All),
            _ => return Err("ace daemon cancel takes a job id or --all".to_string()),
        },
    };
    Ok(DaemonArgs {
        command,
        root,
        json,
    })
}

/// A whole number of milliseconds from `vars`, or `default`.
fn millis(vars: &EnvVars, name: &str, default: Duration) -> Duration {
    vars.get(name)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(default, Duration::from_millis)
}

/// `ace daemon ...`; the exit code.
pub fn main(argv: &[String], cwd: &Path, vars: &EnvVars, exe: Option<PathBuf>) -> i32 {
    let args = match parse(argv) {
        Ok(args) => args,
        Err(message) => {
            println!("{message}\n{USAGE}");
            return 2;
        }
    };
    if args.command == DaemonCommand::Help {
        println!("{}", help::help_text(Some("daemon")));
        return 0;
    }
    let Some(exe) = exe else {
        eprintln!("[ace] error: cannot find this executable's path");
        return 1;
    };
    let build = match endpoint::build_id(&exe) {
        Ok(build) => build,
        Err(error) => {
            eprintln!("[ace] error: cannot read {}: {error}", exe.display());
            return 1;
        }
    };
    let target = Target {
        directory: endpoint::daemon_directory(cwd, vars, args.root.as_deref()),
        host: endpoint::host_name(vars),
        build,
        carriers: Carriers::from_vars(vars),
    };
    let printed = match args.command {
        DaemonCommand::Run => return run(&target, exe, vars),
        DaemonCommand::Status => control::status(&target, args.json),
        DaemonCommand::Stop { now } => control::stop(&target, now, &mut |line: &str| {
            eprintln!("{line}");
        }),
        DaemonCommand::Jobs { all } => control::jobs(&target, all, args.json),
        DaemonCommand::Cancel(which) => control::cancel(&target, which),
        DaemonCommand::Help => Printed {
            stdout: String::new(),
            code: 0,
        },
    };
    let mut stdout = std::io::stdout().lock();
    let _ = stdout
        .write_all(printed.stdout.as_bytes())
        .and_then(|()| stdout.flush());
    printed.code
}

/// `ace daemon run`: a daemon in the foreground for this build, until it exits (stop, a replaced
/// executable, idle). Its log is this process's stderr.
fn run(target: &Target, exe: PathBuf, vars: &EnvVars) -> i32 {
    let location = match endpoint::locate(&target.directory, &target.host, &target.build) {
        Ok(location) => location,
        Err(error) => {
            eprintln!("[ace] error: {error}");
            return 1;
        }
    };
    let trace = vars.get("ACE_DAEMON_TRACE").map(String::as_str) == Some("1");
    let core_settings = CoreSettings {
        role: DAEMON_ROLE,
        ..CoreSettings::from_vars(vars)
    };
    let core = Arc::new(with_worker(new_core(core_settings), exe.clone(), trace));
    let defaults = DaemonSettings::default();
    let idle = millis(vars, "ACE_DAEMON_IDLE_MS", defaults.idle);
    let settings = DaemonSettings {
        idle,
        carriers: target.carriers,
        start: StartSettings {
            idle_ms: u64::try_from(idle.as_millis()).unwrap_or(u64::MAX),
            gpu_idle_ms: u64::try_from(core_settings.worker.gpu_idle.as_millis())
                .unwrap_or(u64::MAX),
            cache_mb: core_settings.cache_bytes / (1024 * 1024),
        },
        ..defaults
    };
    let identity = Identity {
        build: target.build.clone(),
        source: exe,
    };
    let log = |line: &str| eprintln!("{line}");
    let ended = lifecycle::run(&location, &identity, Arc::clone(&core), &settings, &log);
    if trace {
        eprintln!("{}", core.report());
    }
    match ended {
        Ok(RunEnd::Exited(_)) => 0,
        Ok(RunEnd::AlreadyRunning) => {
            eprintln!(
                "[ace] a daemon of this build is already running in {}",
                location.dir.display()
            );
            0
        }
        Err(error) => {
            eprintln!("[ace] error: daemon: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(words: &[&str]) -> Result<DaemonArgs, String> {
        let argv: Vec<String> = std::iter::once("daemon")
            .chain(words.iter().copied())
            .map(str::to_string)
            .collect();
        parse(&argv)
    }

    #[test]
    fn daemon_command_lines_parse() {
        assert_eq!(
            parsed(&["status", "--json"]).unwrap().command,
            DaemonCommand::Status
        );
        assert!(parsed(&["status", "--json"]).unwrap().json);
        assert_eq!(
            parsed(&["stop", "--now"]).unwrap().command,
            DaemonCommand::Stop { now: true }
        );
        assert_eq!(
            parsed(&["jobs", "--all"]).unwrap().command,
            DaemonCommand::Jobs { all: true }
        );
        assert_eq!(
            parsed(&["cancel", "7"]).unwrap().command,
            DaemonCommand::Cancel(CancelRequest::Job { job: 7 })
        );
        assert_eq!(
            parsed(&["cancel", "--all"]).unwrap().command,
            DaemonCommand::Cancel(CancelRequest::All)
        );
        assert_eq!(
            parsed(&["run", "--root", "x"]).unwrap(),
            DaemonArgs {
                command: DaemonCommand::Run,
                root: Some("x".into()),
                json: false
            }
        );
        assert_eq!(parsed(&[]).unwrap().command, DaemonCommand::Help);
        assert!(parsed(&["cancel"]).is_err());
        assert!(parsed(&["cancel", "x"]).is_err());
        assert!(parsed(&["bogus"]).is_err());
        assert!(parsed(&["status", "--bogus"]).is_err());
    }
}
