//! Where a model's files are read from, with no sandbox, agent or permission setting.
//!
//! First match:
//! 0. An explicit `ACE_MODEL_CACHE`, or a root outside repo-local mode: the user cache, as
//!    before.
//! 1. `<root>/.ace/models/` holds every required file: use it (re-linked first when the user
//!    cache holds a different copy).
//! 2. The user cache holds every required file and is readable: use it, and hard-link its files
//!    into `.ace/models/` so a later process that cannot read the user cache finds them at rule
//!    1. Linking that fails is skipped silently; nothing is ever copied.
//! 3. Neither, and downloading is allowed: download into the user cache when it is writable,
//!    otherwise into `.ace/models/`.
//! 4. Nothing reachable: the user cache (the loader reports the missing file), plus a
//!    [`Blocked`] when the user cache could not be read.

use crate::files::model_file_path;
use ace_core::embedding::EmbedModel;
use std::path::{Path, PathBuf};

/// Where models may come from for one request.
#[derive(Debug, Clone, Copy)]
pub struct ModelSources<'a> {
    /// The user cache (`ACE_MODEL_CACHE`, else `<home>/.cache/ace/models`).
    pub user_cache: &'a Path,
    /// `ACE_MODEL_CACHE` was set: use only it.
    pub explicit: bool,
    /// `<root>/.ace/models` in repo-local mode.
    pub repo_models: Option<&'a Path>,
}

/// The operation of a refused read of the model cache.
pub const READING_MODEL_CACHE: &str = "reading the model cache";

/// Every operation a [`Blocked`] names.
const OPERATIONS: [&str; 1] = [READING_MODEL_CACHE];

/// The operation named `name` (one sent over a pipe), or reading the model cache for a name this
/// build does not know.
pub fn operation_named(name: &str) -> &'static str {
    OPERATIONS
        .into_iter()
        .find(|operation| *operation == name)
        .unwrap_or(READING_MODEL_CACHE)
}

/// An operation the environment refused, reported on stderr every time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// What was attempted, e.g. `reading the model cache`.
    pub operation: &'static str,
    /// The path refused.
    pub path: PathBuf,
    /// The OS error text.
    pub error: String,
}

/// The directory to load from (and download into) and what was blocked on the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub dir: PathBuf,
    pub blocked: Vec<Blocked>,
}

/// How one directory holds a model's files.
#[derive(Debug)]
enum Holding {
    /// Every file is there and opens for reading.
    Complete,
    /// A file is absent.
    Missing,
    /// A file could not be read for a reason other than absence.
    Refused { path: PathBuf, error: String },
}

fn holding(dir: &Path, model: &EmbedModel, files: &[&str]) -> Holding {
    for file in files {
        let path = model_file_path(dir, model, file);
        match std::fs::File::open(&path) {
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Holding::Missing;
            }
            Err(error) => {
                return Holding::Refused {
                    path,
                    error: error.to_string(),
                };
            }
        }
    }
    Holding::Complete
}

/// Length and modification time: a hard link shares both with its source.
fn stamp(path: &Path) -> Option<(u64, Option<std::time::SystemTime>)> {
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
}

/// Links every file of the user cache's copy into `repo_models` where it is absent or differs.
/// On the first failure the links made by this call are removed and `false` returned.
fn link_into(
    user_cache: &Path,
    repo_models: &Path,
    model: &EmbedModel,
    files: &[&str],
    link: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
) -> bool {
    let mut made = Vec::new();
    for file in files {
        let source = model_file_path(user_cache, model, file);
        let target = model_file_path(repo_models, model, file);
        if stamp(&source).is_some() && stamp(&source) == stamp(&target) {
            continue;
        }
        let linked = target
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| match std::fs::remove_file(&target) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => link(&source, &target),
            });
        if linked.is_err() {
            for path in &made {
                let _ = std::fs::remove_file(path);
            }
            return false;
        }
        made.push(target);
    }
    true
}

/// True when a file can be created in `<dir>/<repo>/` (the directory is created for the probe).
fn writable(dir: &Path, model: &EmbedModel) -> bool {
    let repo_dir = model_file_path(dir, model, "");
    if std::fs::create_dir_all(&repo_dir).is_err() {
        return false;
    }
    let probe = repo_dir.join(format!(".ace-write-probe-{}", std::process::id()));
    let created = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    created
}

/// The directory `model`'s `files` load from, by the rules in the module documentation. `link`
/// is [`std::fs::hard_link`] in production (a seam for tests).
pub fn resolve(
    model: &EmbedModel,
    files: &[&str],
    sources: &ModelSources<'_>,
    allow_download: bool,
    link: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
) -> Resolved {
    let user_cache = sources.user_cache.to_path_buf();
    let user = holding(&user_cache, model, files);
    let mut blocked = Vec::new();
    if let Holding::Refused { path, error } = &user {
        blocked.push(Blocked {
            operation: READING_MODEL_CACHE,
            path: path.clone(),
            error: error.clone(),
        });
    }
    let repo_models = match sources.repo_models {
        Some(dir) if !sources.explicit => dir,
        _ => {
            return Resolved {
                dir: user_cache,
                blocked,
            };
        }
    };
    if matches!(user, Holding::Complete) {
        link_into(&user_cache, repo_models, model, files, link);
        return Resolved {
            dir: user_cache,
            blocked,
        };
    }
    if matches!(holding(repo_models, model, files), Holding::Complete) {
        // Found locally: whatever blocked the user cache did not change the outcome.
        return Resolved {
            dir: repo_models.to_path_buf(),
            blocked: Vec::new(),
        };
    }
    if allow_download && !writable(&user_cache, model) {
        return Resolved {
            dir: repo_models.to_path_buf(),
            blocked,
        };
    }
    Resolved {
        dir: user_cache,
        blocked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::embedding::embed_model;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Temp {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "ace-resolve-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const FILES: [&str; 2] = ["config.json", "onnx/model_quantized.onnx"];

    fn model() -> &'static EmbedModel {
        embed_model("Snowflake/snowflake-arctic-embed-xs").unwrap()
    }

    fn fill(dir: &Path, text: &str) {
        for file in FILES {
            let path = model_file_path(dir, model(), file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    fn hard(source: &Path, target: &Path) -> std::io::Result<()> {
        std::fs::hard_link(source, target)
    }

    fn refuse(_: &Path, _: &Path) -> std::io::Result<()> {
        Err(std::io::Error::other("cross-device link"))
    }

    #[test]
    fn outside_repo_local_mode_the_user_cache_is_used() {
        let temp = Temp::new();
        let cache = temp.0.join("cache");
        let sources = ModelSources {
            user_cache: &cache,
            explicit: false,
            repo_models: None,
        };
        let got = resolve(model(), &FILES, &sources, true, &hard);
        assert_eq!(got.dir, cache);
        assert!(got.blocked.is_empty());
    }

    #[test]
    fn local_models_win_over_a_missing_cache() {
        let temp = Temp::new();
        let cache = temp.0.join("cache");
        let local = temp.0.join("repo/.ace/models");
        fill(&local, "local");
        let sources = ModelSources {
            user_cache: &cache,
            explicit: false,
            repo_models: Some(&local),
        };
        assert_eq!(resolve(model(), &FILES, &sources, false, &hard).dir, local);
    }

    #[test]
    fn an_explicit_cache_is_used_alone() {
        let temp = Temp::new();
        let cache = temp.0.join("cache");
        let local = temp.0.join("repo/.ace/models");
        fill(&local, "local");
        let sources = ModelSources {
            user_cache: &cache,
            explicit: true,
            repo_models: Some(&local),
        };
        assert_eq!(resolve(model(), &FILES, &sources, false, &hard).dir, cache);
    }

    #[test]
    fn the_user_cache_is_linked_into_the_repository() {
        let temp = Temp::new();
        let cache = temp.0.join("cache");
        let local = temp.0.join("repo/.ace/models");
        fill(&cache, "cached");
        let sources = ModelSources {
            user_cache: &cache,
            explicit: false,
            repo_models: Some(&local),
        };
        let got = resolve(model(), &FILES, &sources, false, &hard);
        assert_eq!(got.dir, cache);
        for file in FILES {
            let target = model_file_path(&local, model(), file);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "cached");
        }
        // Replaced in the cache: the stamps differ, so it is linked again.
        std::fs::remove_file(model_file_path(&cache, model(), FILES[0])).unwrap();
        std::fs::write(model_file_path(&cache, model(), FILES[0]), "newer!").unwrap();
        resolve(model(), &FILES, &sources, false, &hard);
        assert_eq!(
            std::fs::read_to_string(model_file_path(&local, model(), FILES[0])).unwrap(),
            "newer!"
        );
    }

    #[test]
    fn a_failed_link_leaves_no_copy() {
        let temp = Temp::new();
        let cache = temp.0.join("cache");
        let local = temp.0.join("repo/.ace/models");
        fill(&cache, "cached");
        let sources = ModelSources {
            user_cache: &cache,
            explicit: false,
            repo_models: Some(&local),
        };
        assert_eq!(
            resolve(model(), &FILES, &sources, false, &refuse).dir,
            cache
        );
        for file in FILES {
            assert!(!model_file_path(&local, model(), file).exists());
        }
    }

    #[test]
    fn downloads_go_to_the_repository_when_the_cache_is_not_writable() {
        let temp = Temp::new();
        // A file where the cache directory should be: nothing can be created under it.
        let cache = temp.0.join("cache");
        std::fs::write(&cache, "not a directory").unwrap();
        let local = temp.0.join("repo/.ace/models");
        let sources = ModelSources {
            user_cache: &cache,
            explicit: false,
            repo_models: Some(&local),
        };
        assert_eq!(resolve(model(), &FILES, &sources, true, &hard).dir, local);
        // Without download the loader reports the cache's missing file.
        assert_eq!(resolve(model(), &FILES, &sources, false, &hard).dir, cache);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_cache_is_reported_and_local_models_still_win() {
        use std::os::unix::fs::PermissionsExt;
        let temp = Temp::new();
        let cache = temp.0.join("cache");
        let local = temp.0.join("repo/.ace/models");
        fill(&cache, "cached");
        let first = model_file_path(&cache, model(), FILES[0]);
        std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&first).is_ok() {
            return; // running as root: permissions do not apply
        }
        let sources = ModelSources {
            user_cache: &cache,
            explicit: false,
            repo_models: Some(&local),
        };
        let got = resolve(model(), &FILES, &sources, false, &hard);
        assert_eq!(got.dir, cache);
        assert_eq!(got.blocked.len(), 1);
        assert_eq!(got.blocked[0].path, first);
        fill(&local, "local");
        let got = resolve(model(), &FILES, &sources, false, &hard);
        assert_eq!(got.dir, local);
        assert!(got.blocked.is_empty());
    }

    #[test]
    fn downloads_go_to_a_writable_cache() {
        let temp = Temp::new();
        let cache = temp.0.join("cache");
        let local = temp.0.join("repo/.ace/models");
        let sources = ModelSources {
            user_cache: &cache,
            explicit: false,
            repo_models: Some(&local),
        };
        assert_eq!(resolve(model(), &FILES, &sources, true, &hard).dir, cache);
    }
}
