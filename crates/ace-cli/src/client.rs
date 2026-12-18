//! The client path of every command but `daemon` and `mcp` (which offers each tool call the same
//! way, through [`destination`]): offer the command to the daemon of this build when the daemon
//! is on for its root (`ace_daemon::remote::switched_on`), else, or when the daemon cannot answer
//! it, run it one-shot ([`crate::execute`]). A client that finds no daemon starts one (on Unix;
//! `ace_daemon::launcher`), from a copy of its own executable in `<cache>/ace/daemon-bin/` (in
//! repo-local mode under the daemon directory, so nothing outside the repository is written).
//!
//! Help and argument errors never reach a daemon: they are what the client prints before it has
//! anything to send. In repo-local mode `uninit` stops the repository's daemons and then removes
//! `.ace/` one-shot, since a daemon cannot remove the directory it lives in.
//! `ACE_DAEMON_TRACE=1` ends stderr with one line: how the command was answered and how long it
//! took.

use crate::{Outcome, args, emit, execute_resolved, parse_failure};
use ace_core::request::Command;
use ace_daemon::control::{self, Target};
use ace_daemon::endpoint::{self, Carriers, DaemonDirectory, Location};
use ace_daemon::launcher::{self, Origin};
use ace_daemon::remote::{self, Answer, Call, Interruption, Interrupts, Miss, Settings};
use ace_engine::commands::EnvVars;
use ace_engine::host::ResolvedRoot;
use ace_engine::location::{self, Env};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Runs one command line from the client's `cwd` with its variables; the exit code.
pub fn run(argv: &[String], cwd: &Path, vars: &EnvVars, exe: Option<&Path>) -> i32 {
    let started = Instant::now();
    // `ace inspect -` reads its paths here, so the daemon and one-shot get the same command line.
    let (code, route) = match args::expand_stdin(argv, || std::io::read_to_string(std::io::stdin()))
    {
        Ok(argv) => route(&argv, cwd, vars, exe),
        Err(error) => (
            emit(&parse_failure(argv, &cwd.to_string_lossy(), &error.message)),
            "local (help or usage)".to_string(),
        ),
    };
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

/// One-shot (with the root [`destination`] resolved, if it did), and what the trace says of it.
fn one_shot(
    argv: &[String],
    cwd: &Path,
    vars: &EnvVars,
    root: Option<ResolvedRoot>,
    route: String,
) -> (i32, String) {
    (emit(&execute_resolved(argv, cwd, vars, root)), route)
}

/// Runs the command where it belongs; its exit code and route.
fn route(argv: &[String], cwd: &Path, vars: &EnvVars, exe: Option<&Path>) -> (i32, String) {
    let mut stderr = |text: &str| {
        let _ = std::io::stderr().write_all(text.as_bytes());
    };
    let daemon = match destination(argv, cwd, vars, exe, &mut stderr) {
        Ok(daemon) => daemon,
        Err(local) => return one_shot(argv, cwd, vars, local.root.map(|root| *root), local.route),
    };
    let answer = daemon.run(&watch_interrupts(), &mut stderr);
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
            let _ = writeln!(std::io::stderr(), "{}", cancelled_line(job));
            (1, route)
        }
        Answer::Interrupted => exit_interrupted(),
        Answer::Miss(_) => one_shot(argv, cwd, vars, daemon.root, route),
    }
}

/// A command for the daemon: where the daemon is, how to reach or start it, and the request.
#[derive(Debug, Clone)]
pub struct ForDaemon {
    location: Location,
    settings: Settings,
    call: Call,
    /// The root resolved on the way, for a one-shot run after a miss.
    root: Option<ResolvedRoot>,
}

/// A command the client runs itself ([`destination`]'s `Err`): what the trace says of it, and
/// the root resolved on the way, which the one-shot run uses instead of resolving it again.
#[derive(Debug, Clone)]
pub struct Local {
    pub route: String,
    /// Boxed: it would make every `Err` of [`destination`] large.
    pub root: Option<Box<ResolvedRoot>>,
}

impl ForDaemon {
    /// The sink gets the lines the command does not print too ([`Call::announced`]).
    pub fn announced(mut self) -> ForDaemon {
        self.call.announced = true;
        self
    }

    /// Sends the command and follows it to its end ([`remote::run`]); `sink` gets the job's
    /// stderr as it comes.
    pub fn run(&self, interrupts: &Interrupts, sink: &mut dyn FnMut(&str)) -> Answer {
        remote::run(&self.location, &self.settings, &self.call, interrupts, sink)
    }
}

/// Where one command line, run from the client's `cwd` with its variables, goes: to the daemon
/// of this build when the daemon is on for the command's root (started from `exe` when none runs
/// and the system allows it), else `Err` ([`Local`]) with what the trace says of running it in
/// the client: help or a usage error, the daemon off, no build id, no usable daemon directory
/// (said on `blocked` as an `[ace] blocked:` line), or repo-local `uninit` (whose daemons this
/// stops). Either way the root resolved here goes along, so a one-shot run does not resolve it
/// again. Shared by the CLI and `ace mcp`.
pub fn destination(
    argv: &[String],
    cwd: &Path,
    vars: &EnvVars,
    exe: Option<&Path>,
    blocked: &mut dyn FnMut(&str),
) -> Result<ForDaemon, Local> {
    let request = match args::parse_args(argv) {
        Ok(request) if !matches!(request.command, Command::Help { .. }) => request,
        _ => {
            return Err(Local {
                route: "local (help or usage)".to_string(),
                root: None,
            });
        }
    };
    let env = Env::from_vars(vars);
    let root_arg = request.global.root.clone();
    let resolved = location::resolve_root(cwd, &env, root_arg.as_deref())
        .ok()
        .map(|root| ResolvedRoot {
            cwd: cwd.to_path_buf(),
            env: env.clone(),
            root_arg,
            root,
        });
    let root = resolved.as_ref().map(|resolved| resolved.root.as_path());
    let local = |route: String| Local {
        route,
        root: resolved.clone().map(Box::new),
    };
    if !remote::switched_on(args::no_daemon(argv), vars, root) {
        return Err(local(Answer::Miss(Miss::Disabled).describe()));
    }
    let no_build = || local("off (no build id)".to_string());
    let exe = exe.ok_or_else(no_build)?;
    let build = endpoint::build_id(exe).map_err(|_| no_build())?;
    let directory = endpoint::daemon_directory_for(cwd, vars, root);
    let host = endpoint::host_name(vars);
    if matches!(request.command, Command::Uninit(_)) && directory.repo_local {
        let force = matches!(&request.command, Command::Uninit(uninit) if uninit.force);
        stop_repository_daemons(directory, host, build, vars, force);
        return Err(local(
            "local (uninit removes the repository's daemons)".to_string(),
        ));
    }
    let location = endpoint::locate(&directory, &host, &build).map_err(|unusable| {
        blocked(&format!(
            "[ace] blocked: using {} ({unusable}). Running without the daemon. Set ACE_DAEMON_DIR to a directory of your own that ace can write.
",
            directory.dir.display()
        ));
        local("off (daemon directory unusable)".to_string())
    })?;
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
    let call = Call {
        argv: argv.to_vec(),
        cwd: cwd.to_path_buf(),
        env: remote::request_vars(vars),
        long: matches!(request.command, Command::Embed(_) | Command::Reindex),
        quiet: request.global.quiet,
        announced: false,
    };
    Ok(ForDaemon {
        location,
        settings,
        call,
        root: resolved,
    })
}

/// What a client prints when someone else cancelled its job (`ace daemon cancel`, `stop`).
pub fn cancelled_line(job: u64) -> String {
    format!("[ace] error: cancelled (job {job})")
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
