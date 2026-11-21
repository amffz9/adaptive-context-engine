//! One function per command: typed request in, envelope out.

mod debug;
mod embed;
mod grep;
mod inspect;
mod locate;
mod ls;
mod query;
mod refs;
mod search;
mod shared;
mod stats;

pub use debug::dump_index;

use crate::embed::EmbedSettings;
use crate::errors::{internal, store_error};
use crate::host::{IndexHost, OneShotIndex};
use crate::indexer::{self, IndexHooks, IndexOptions, IndexSummary};
use crate::location::{self, Env};
use ace_core::envelope::{CliError, Envelope};
use ace_core::request::{Command, Request};
use ace_embed::{DefaultLoader, EmbedderLoader};
use ace_store::Store;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// One command per file; `run_with` dispatches to them.
use embed::{cmd_benchmark, cmd_embed};
use grep::cmd_grep;
use inspect::cmd_inspect;
use locate::cmd_locate;
use ls::cmd_ls;
use query::cmd_query;
use refs::{cmd_refs, cmd_refs_many};
use search::cmd_search;
use stats::cmd_stats;

/// Everything a command reads from the process environment, so tests can pass their own.
#[derive(Debug, Clone, Default)]
pub struct RunEnv {
    pub env: Env,
    pub index: IndexOptions,
    /// Embedder settings (`ACE_EMBEDDER`, `ACE_EMBED_MODEL`, `ACE_MODEL_CACHE`, `ACE_THREADS`).
    pub embed: EmbedSettings,
}

/// A request's environment variables (name to value; entries not valid Unicode are dropped).
pub type EnvVars = std::collections::BTreeMap<String, String>;

impl RunEnv {
    /// `ACE_ROOT`, `ACE_INDEX_DIR`, `XDG_CACHE_HOME`, `HOME`, the discovery `GIT_*` variables,
    /// `ACE_THREADS`, `ACE_TRACE_STAGES`, `ACE_NO_GITIGNORE`, the embedder settings and the
    /// download endpoint and proxies from `vars` (`cwd` resolves a relative `ACE_MODEL_CACHE` or
    /// `HOME`). The engine reads its environment nowhere else, so one process can serve requests
    /// that each carry their own.
    pub fn from_vars(cwd: &Path, vars: &EnvVars) -> Self {
        let var = |name: &str| vars.get(name).cloned();
        RunEnv {
            env: Env {
                ace_root: var("ACE_ROOT"),
                ace_index_dir: var("ACE_INDEX_DIR"),
                xdg_cache_home: var("XDG_CACHE_HOME"),
                home: var("HOME"),
                git_discovery: vars
                    .iter()
                    .filter(|(name, _)| location::has_git_discovery_var([name.as_str()]))
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect(),
            },
            index: IndexOptions::from_vars(var),
            embed: EmbedSettings::from_vars(cwd, var),
        }
    }

    /// [`RunEnv::from_vars`] over the process environment.
    pub fn from_process(cwd: &Path) -> Self {
        RunEnv::from_vars(cwd, &process_vars())
    }
}

/// The process environment as [`EnvVars`]: the one place the engine reads it.
#[expect(
    clippy::disallowed_methods,
    reason = "the sanctioned read of the process environment"
)]
pub fn process_vars() -> EnvVars {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// The opened index for one resolved root.
#[derive(Debug)]
pub struct Context {
    pub root: PathBuf,
    pub store: Store,
    pub init: IndexSummary,
    /// Where the store came from and goes back to, and where the vector matrix is decoded.
    pub host: Arc<dyn IndexHost>,
}

/// Runs one parsed request against the index for the resolved root (process environment, the
/// default embedder loader).
pub fn run(
    request: &Request,
    cwd: &Path,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    run_with(
        request,
        cwd,
        &RunEnv::from_process(cwd),
        &DefaultLoader,
        hooks,
    )
}

/// Resolves the root, opens its index and (except for `inspect`) brings it up to date.
pub fn open_context(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
    initialize: bool,
) -> Result<Context, CliError> {
    open_context_in(request, cwd, env, hooks, initialize, &one_shot())
}

/// The one-shot host: a new connection per command.
fn one_shot() -> Arc<dyn IndexHost> {
    Arc::new(OneShotIndex)
}

/// [`open_context`] with the root and the connection from `host`. A failed refresh gives the
/// connection back to `host` before returning the error.
pub fn open_context_in(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
    initialize: bool,
    host: &Arc<dyn IndexHost>,
) -> Result<Context, CliError> {
    let root = host.resolve_root(cwd, &env.env, request.global.root.as_deref())?;
    hooks.root(&root);
    let index = location::locate_index(&root, cwd, &env.env)?;
    if let Some(line) = &index.notice {
        hooks.notice(line);
    }
    let mut store = host.checkout(&root, &index.db_path).map_err(store_error)?;
    store.set_command(format!("ace {}", request.command.name()));
    let refreshed = store
        .bind(hooks.token())
        .map_err(store_error)
        .and_then(|()| {
            if !initialize {
                return Ok(IndexSummary::default());
            }
            let summary = indexer::index_project_with(&root, &mut store, hooks, &env.index)?;
            if summary.indexed > 0 {
                hooks.indexed(&summary);
            }
            Ok(summary)
        });
    match refreshed {
        Ok(init) => Ok(Context {
            root,
            store,
            init,
            host: Arc::clone(host),
        }),
        Err(error) => {
            host.checkin(store);
            Err(error)
        }
    }
}

/// [`run`] with an explicit environment and embedder loader (`embed` and `query` load through it).
pub fn run_with(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    run_in(request, cwd, env, loader, hooks, &one_shot())
}

/// [`run_with`] with the root, the index connection and the vector matrix from `host`; the
/// connection goes back to `host` when the command ends.
pub fn run_in(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
    host: &Arc<dyn IndexHost>,
) -> Result<Envelope, CliError> {
    let initialize = !matches!(request.command, Command::Inspect(_));
    match &request.command {
        Command::Help { .. } => Err(internal("help is handled by the front end")),
        Command::DumpIndex => Err(internal("debug dump-index is handled by dump_index")),
        Command::Reindex => crate::maintenance::cmd_reindex(
            &crate::maintenance::ReindexRequest {
                root: request.global.root.clone(),
            },
            cwd,
            env,
            hooks,
            host,
        ),
        Command::Cache(cache) => {
            crate::maintenance::run_cache(cache, cwd, &env.env, location::now_ms(), hooks, host)
        }
        Command::Uninit(uninit) => {
            crate::maintenance::cmd_uninit(uninit, cwd, &env.env, hooks, host)
        }
        command => {
            let mut context = open_context_in(request, cwd, env, hooks, initialize, host)?;
            let result = match command {
                Command::Inspect(inspect) => cmd_inspect(&mut context, inspect, env, hooks),
                Command::Locate(query) => cmd_locate(&context, query),
                Command::Search(query) => cmd_search(&context, query),
                Command::Refs(refs) if !refs.more.is_empty() => cmd_refs_many(&context, refs),
                Command::Refs(refs) => cmd_refs(&context, refs),
                Command::Query(query) => cmd_query(&mut context, query, env, loader, hooks),
                Command::Grep(grep) => cmd_grep(&context, grep),
                Command::Embed(embed) => cmd_embed(&mut context, embed, env, loader, hooks),
                Command::Benchmark(bench) => cmd_benchmark(&context, bench, env, loader),
                Command::Ls(ls) => cmd_ls(&context, ls),
                Command::Stats => cmd_stats(&context),
                Command::Help { .. }
                | Command::DumpIndex
                | Command::Reindex
                | Command::Cache(_)
                | Command::Uninit(_) => Err(internal("unreachable command")),
            };
            context.host.checkin(context.store);
            result
        }
    }
}
