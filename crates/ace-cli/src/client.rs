//! The client path of every command but `daemon` and `mcp`: offer the command to the daemon of
//! this build when the daemon is on for its root (`ace_daemon::remote::switched_on`), else, or
//! when the daemon cannot answer it, run it one-shot ([`crate::execute`]). A client that finds
//! no daemon starts one (on Unix; `ace_daemon::launcher`), from a copy of its own executable in
//! `<cache>/ace/daemon-bin/` (in repo-local mode under the daemon directory, so nothing outside
//! the repository is written).
//!
//! Help and argument errors never reach a daemon: they are what the client prints before it has
//! anything to send. In repo-local mode `uninit` stops the repository's daemons and then removes
//! `.ace/` one-shot, since a daemon cannot remove the directory it lives in.
//! `ACE_DAEMON_TRACE=1` ends stderr with one line: how the command was answered and how long it
//! took.

use crate::{Outcome, args, emit, execute};
use ace_core::request::Command;
use ace_daemon::control::{self, Target};
use ace_daemon::endpoint::{self, Carriers, DaemonDirectory};
use ace_daemon::launcher::{self, Origin};
use ace_daemon::remote::{self, Answer, Call, Interruption, Interrupts, Miss, Settings};
use ace_engine::commands::{EnvVars, RunEnv};
use ace_engine::location;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Runs one command line from the client's `cwd` with its variables; the exit code.
pub fn run(argv: &[String], cwd: &Path, vars: &EnvVars, exe: Option<&Path>) -> i32 {
    let started = Instant::now();
    let (code, route) = route(argv, cwd, vars, exe);
    if vars
        .get("ACE_DAEMON_TRACE")
        .is_some_and(|value| value == "1")
    {
        let _ = writeln!(
            std::io::stderr(),
            "{}",
            remote::trace_line(&route, started.elapsed())
        );
    }
    code
}

/// One-shot, and what the trace says of it.
fn one_shot(argv: &[String], cwd: &Path, vars: &EnvVars, route: String) -> (i32, String) {
    (emit(&execute(argv, cwd, vars)), route)
}

/// Runs the command where it belongs; its exit code and route.
fn route(argv: &[String], cwd: &Path, vars: &EnvVars, exe: Option<&Path>) -> (i32, String) {
    let request = match args::parse_args(argv) {
        Ok(request) if !matches!(request.command, Command::Help { .. }) => request,
        _ => return one_shot(argv, cwd, vars, "local (help or usage)".to_string()),
    };
    let env = RunEnv::from_vars(cwd, vars).env;
    let root = location::resolve_root(cwd, &env, request.global.root.as_deref()).ok();
    if !remote::switched_on(args::no_daemon(argv), vars, root.as_deref()) {
        return one_shot(argv, cwd, vars, Answer::Miss(Miss::Disabled).describe());
    }
    let Some(exe) = exe else {
        return one_shot(argv, cwd, vars, "off (no build id)".to_string());
    };
    let Ok(build) = endpoint::build_id(exe) else {
        return one_shot(argv, cwd, vars, "off (no build id)".to_string());
    };
    let directory = endpoint::daemon_directory_for(cwd, vars, root.as_deref());
    let host = endpoint::host_name(vars);
    if matches!(request.command, Command::Uninit(_)) && directory.repo_local {
        let force = matches!(&request.command, Command::Uninit(uninit) if uninit.force);
        stop_repository_daemons(directory, host, build, vars, force);
        return one_shot(
            argv,
            cwd,
            vars,
            "local (uninit removes the repository's daemons)".to_string(),
        );
    }
    let location = match endpoint::locate(&directory, &host, &build) {
        Ok(location) => location,
        Err(unusable) => {
            let _ = writeln!(
                std::io::stderr(),
                "[ace] blocked: using {} ({unusable}). Running without the daemon. Set ACE_DAEMON_DIR to a directory of your own that ace can write.",
                directory.dir.display()
            );
            return one_shot(
                argv,
                cwd,
                vars,
                "off (daemon directory unusable)".to_string(),
            );
        }
    };
    let images = if directory.repo_local {
        location.dir.join("bin")
    } else {
        launcher::shared_images(&location::user_cache_directory(cwd, &env))
    };
    let settings = Settings {
        origin: Some(Origin {
            build,
            source: exe.to_path_buf(),
            images,
        }),
        ..Settings::from_vars(vars)
    };
    let interrupts = watch_interrupts();
    let call = Call {
        argv: argv.to_vec(),
        cwd: cwd.to_path_buf(),
        env: remote::request_vars(vars),
        long: matches!(request.command, Command::Embed(_) | Command::Reindex),
        quiet: request.global.quiet,
    };
    let answer = remote::run(
        &location,
        &settings,
        &call,
        &interrupts,
        &mut |text: &str| {
            let _ = std::io::stderr().write_all(text.as_bytes());
        },
    );
    let route = answer.describe();
    match answer {
        Answer::Outcome { stdout, code, .. } => (
            emit(&Outcome {
                stdout,
                stderr: String::new(),
                code,
            }),
            route,
        ),
        Answer::Cancelled { job, .. } => {
            let _ = writeln!(std::io::stderr(), "[ace] error: cancelled (job {job})");
            (1, route)
        }
        Answer::Interrupted => exit_interrupted(),
        Answer::Miss(_) => one_shot(argv, cwd, vars, route),
    }
}

/// `uninit` in repo-local mode: the repository's daemons stop first (a bulk build is let finish
/// unless `--force`), so the one-shot `uninit` can remove `.ace/` with their directory.
fn stop_repository_daemons(
    directory: DaemonDirectory,
    host: String,
    build: String,
    vars: &EnvVars,
    force: bool,
) {
    let target = Target {
        directory,
        host,
        build,
        carriers: Carriers::from_vars(vars),
    };
    let _ = control::stop(&target, force, &mut |line: &str| {
        let _ = writeln!(std::io::stderr(), "{line}");
    });
}

/// How often the interrupt watcher looks at its flag.
const INTERRUPT_POLL: Duration = Duration::from_millis(25);

/// Watches for Ctrl-C from now on: what it does depends on the request in flight (see
/// [`Interrupts::interrupt`]); between requests it exits as an interrupted one-shot would.
fn watch_interrupts() -> Arc<Interrupts> {
    let interrupts = Arc::new(Interrupts::default());
    let flag = Arc::new(AtomicBool::new(false));
    if signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&flag)).is_err() {
        return interrupts;
    }
    let watched = Arc::clone(&interrupts);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(INTERRUPT_POLL);
            if flag.swap(false, Ordering::SeqCst) && watched.interrupt() == Interruption::Exit {
                exit_interrupted();
            }
        }
    });
    interrupts
}

/// Ends the process as Ctrl-C ends a one-shot command.
fn exit_interrupted() -> ! {
    #[cfg(unix)]
    {
        let _ = signal_hook::low_level::emulate_default_handler(signal_hook::consts::SIGINT);
        std::process::exit(130);
    }
    #[cfg(not(unix))]
    {
        // STATUS_CONTROL_C_EXIT.
        std::process::exit(0xC000_013A_u32.cast_signed());
    }
}
