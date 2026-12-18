//! Resolved roots remembered per request shape, so a core does not walk up to `.git` (or ask
//! `git`) on every command while the repository stays where it is.
//!
//! The key is the working directory, `--root`, `ACE_ROOT` and the values of the variables that
//! change Git's repository discovery. A remembered root is used while it is still a directory and,
//! when it was found by its `.git` marker, while that marker still exists; otherwise the root is
//! resolved afresh. Roots that came from neither (no repository: the working directory) are not
//! remembered.

use ace_core::envelope::CliError;
use ace_engine::location::{self, Env, GIT_DISCOVERY_VARS};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

/// Entries kept before the memo starts over.
const MAX_ENTRIES: usize = 256;

/// The variables of one request that can change its root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RootVars {
    ace_root: Option<String>,
    /// `(name, value)` of each set discovery variable, in [`GIT_DISCOVERY_VARS`] order.
    discovery: Vec<(String, String)>,
}

impl RootVars {
    pub fn from_vars(vars: &ace_engine::commands::EnvVars) -> RootVars {
        RootVars {
            ace_root: vars.get("ACE_ROOT").cloned(),
            discovery: GIT_DISCOVERY_VARS
                .iter()
                .filter_map(|name| Some((name.to_string(), vars.get(*name)?.clone())))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    cwd: PathBuf,
    root_arg: Option<String>,
    vars: RootVars,
}

/// Why a remembered root still holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Basis {
    /// It has a `.git` entry.
    GitMarker,
    /// `--root` or `ACE_ROOT` named it.
    Named,
}

/// The memo.
#[derive(Debug, Default)]
pub struct RootMemo {
    entries: Mutex<HashMap<Key, (PathBuf, Basis)>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl RootMemo {
    /// [`location::resolve_root`], answered from memory while the remembered root holds.
    pub fn resolve(
        &self,
        vars: &RootVars,
        cwd: &Path,
        env: &Env,
        root_arg: Option<&str>,
    ) -> Result<PathBuf, CliError> {
        let key = Key {
            cwd: cwd.to_path_buf(),
            root_arg: root_arg.map(str::to_string),
            vars: vars.clone(),
        };
        let remembered = self
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned();
        if let Some((root, basis)) = remembered
            && still_holds(&root, basis)
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(root);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let root = location::resolve_root(cwd, env, root_arg)?;
        let named = root_arg.is_some_and(|value| !value.is_empty())
            || env
                .ace_root
                .as_deref()
                .is_some_and(|value| !value.is_empty());
        let basis = if named {
            Some(Basis::Named)
        } else if root.join(".git").exists() {
            Some(Basis::GitMarker)
        } else {
            None
        };
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match basis {
            Some(basis) => {
                if entries.len() >= MAX_ENTRIES {
                    entries.clear();
                }
                entries.insert(key, (root.clone(), basis));
            }
            None => {
                entries.remove(&key);
            }
        }
        Ok(root)
    }

    /// `(answered from memory, resolved afresh)`.
    pub fn counts(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
}

fn still_holds(root: &Path, basis: Basis) -> bool {
    root.is_dir()
        && match basis {
            Basis::GitMarker => root.join(".git").exists(),
            Basis::Named => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ace-roots-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("repo/src")).unwrap();
        ace_engine::platform::canonicalize(&dir).unwrap()
    }

    #[test]
    fn a_git_root_is_remembered_while_its_marker_exists() {
        let dir = scratch("git");
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let memo = RootMemo::default();
        let env = Env::default();
        let cwd = repo.join("src");
        let first = memo
            .resolve(&RootVars::default(), &cwd, &env, None)
            .unwrap();
        let second = memo
            .resolve(&RootVars::default(), &cwd, &env, None)
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(first, location::resolve_root(&cwd, &env, None).unwrap());
        assert_eq!(memo.counts(), (1, 1));

        // The marker goes: resolved afresh, and the answer is one-shot's.
        std::fs::remove_dir_all(repo.join(".git")).unwrap();
        let third = memo
            .resolve(&RootVars::default(), &cwd, &env, None)
            .unwrap();
        assert_eq!(third, location::resolve_root(&cwd, &env, None).unwrap());
        assert_eq!(memo.counts(), (1, 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn other_variables_are_other_keys_and_named_roots_are_checked() {
        let dir = scratch("named");
        let repo = dir.join("repo");
        let memo = RootMemo::default();
        let env = Env::default();
        let arg = repo.to_string_lossy().into_owned();
        memo.resolve(&RootVars::default(), &dir, &env, Some(&arg))
            .unwrap();
        memo.resolve(&RootVars::default(), &dir, &env, Some(&arg))
            .unwrap();
        assert_eq!(memo.counts(), (1, 1));
        let vars = RootVars::from_vars(
            &[("GIT_DIR".to_string(), "x".to_string())]
                .into_iter()
                .collect(),
        );
        memo.resolve(&vars, &dir, &env, Some(&arg)).unwrap();
        assert_eq!(memo.counts(), (1, 2));
        // A named root that is gone gives one-shot's error.
        std::fs::remove_dir_all(&repo).unwrap();
        let error = memo
            .resolve(&RootVars::default(), &dir, &env, Some(&arg))
            .unwrap_err();
        assert_eq!(
            error.message,
            location::resolve_root(&dir, &env, Some(&arg))
                .unwrap_err()
                .message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
