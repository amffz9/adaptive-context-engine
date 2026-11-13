//! Per-OS test helpers (symlinks, permission bits). The only place tests touch `std::os::*`.
//! Tests that depend on Unix semantics start with `if !os::UNIX_SEMANTICS { return; }`.

use std::io;
use std::path::Path;

/// True where symlinks, permission bits and POSIX path strings behave as the tests assume.
pub const UNIX_SEMANTICS: bool = cfg!(unix);

/// The path as text with `/` separators, as the engine prints paths relative to a root.
#[allow(
    dead_code,
    reason = "each test crate uses a different subset of this module"
)]
pub fn slash(path: impl AsRef<Path>) -> String {
    let text = path.as_ref().to_string_lossy().into_owned();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text
    }
}

/// True where `Dist` and `dist` name different directories (macOS volumes default to
/// case-insensitive).
#[allow(
    dead_code,
    reason = "each test crate uses a different subset of this module"
)]
pub const CASE_SENSITIVE_FS: bool = cfg!(all(unix, not(target_os = "macos")));

/// Creates a symbolic link `link` pointing at `target`.
pub fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if target.as_ref().is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Sets the permission bits (`chmod`); a no-op where the OS has none.
pub fn set_mode(path: impl AsRef<Path>, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// The permission bits (`mode & 0o777`); 0 where the OS has none.
pub fn mode_of(path: impl AsRef<Path>) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|meta| meta.permissions().mode() & 0o777)
            .unwrap_or(0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0
    }
}
