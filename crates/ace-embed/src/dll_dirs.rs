//! Where Windows' loader looks first for a DLL the `ace` binary delay-loads: the executable's own
//! directory, then the system directory (`<Windows>\System32`).
//!
//! A delay-loaded DLL that is missing at first use ends the process, so `runtime_ort` registers
//! DirectML only when [`DllDirs::contains`] finds `DirectML.dll`. The Windows directory comes from
//! the front end ([`set_windows_dir`]): it is a property of the process that loads the DLL, not of
//! a request, and library code reads no process environment.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// This process's Windows directory, recorded once by the front end.
static WINDOWS_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Records this process's Windows directory (`SystemRoot`, else `windir`). The first non-empty
/// value wins; `None` or empty leaves it unknown, and only the executable's directory is searched.
pub fn set_windows_dir(dir: Option<OsString>) {
    if let Some(dir) = dir.filter(|dir| !dir.is_empty()) {
        let _ = WINDOWS_DIR.set(PathBuf::from(dir));
    }
}

/// The directories searched for a delay-loaded DLL, first match wins.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DllDirs {
    /// The directory of the running executable.
    pub exe_dir: Option<PathBuf>,
    /// `<Windows>\System32`.
    pub system_dir: Option<PathBuf>,
}

impl DllDirs {
    /// This process's directories: [`std::env::current_exe`]'s parent and `System32` under the
    /// directory [`set_windows_dir`] recorded.
    pub fn current() -> DllDirs {
        DllDirs {
            exe_dir: std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf)),
            system_dir: WINDOWS_DIR.get().map(|dir| dir.join("System32")),
        }
    }

    /// The directories in search order.
    pub fn dirs(&self) -> impl Iterator<Item = &Path> {
        [self.exe_dir.as_deref(), self.system_dir.as_deref()]
            .into_iter()
            .flatten()
    }

    /// `name` is a file in one of the directories.
    pub fn contains(&self, name: &str) -> bool {
        self.dirs().any(|dir| dir.join(name).is_file())
    }

    /// The directories, for a message: `"<exe dir>" or "<system dir>"`.
    pub fn describe(&self) -> String {
        let names: Vec<String> = self
            .dirs()
            .map(|dir| format!("\"{}\"", dir.display()))
            .collect();
        if names.is_empty() {
            "(no directory known)".to_string()
        } else {
            names.join(" or ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_looks_in_each_directory() {
        let base = std::env::temp_dir().join(format!("ace-dll-dirs-{}", std::process::id()));
        let empty = base.join("empty");
        let system = base.join("system");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&system).unwrap();
        std::fs::write(system.join("Some.dll"), b"").unwrap();
        let dirs = DllDirs {
            exe_dir: Some(empty.clone()),
            system_dir: Some(system),
        };
        assert!(dirs.contains("Some.dll"));
        assert!(!dirs.contains("Other.dll"));
        let only_empty = DllDirs {
            exe_dir: Some(empty),
            system_dir: None,
        };
        assert!(!only_empty.contains("Some.dll"));
        assert_eq!(DllDirs::default().describe(), "(no directory known)");
        let _ = std::fs::remove_dir_all(&base);
    }
}
