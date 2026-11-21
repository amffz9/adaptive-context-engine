//! The few operating-system specific facts the engine reads (file times, file identity, device,
//! ownership). Unix values are the reference; Windows values only need to be self-consistent.

use std::fs::Metadata;

/// File mtime in milliseconds: `sec * 1000 + nsec / 1e6`, in doubles.
pub fn mtime_ms(metadata: &Metadata) -> f64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.mtime() as f64 * 1000.0 + metadata.mtime_nsec() as f64 / 1e6
    }
    #[cfg(not(unix))]
    {
        use std::time::UNIX_EPOCH;
        match metadata.modified() {
            Ok(time) => match time.duration_since(UNIX_EPOCH) {
                Ok(after) => {
                    after.as_secs() as f64 * 1000.0 + f64::from(after.subsec_nanos()) / 1e6
                }
                Err(before) => {
                    let before = before.duration();
                    -(before.as_secs() as f64 * 1000.0 + f64::from(before.subsec_nanos()) / 1e6)
                }
            },
            Err(_) => 0.0,
        }
    }
}

/// An identity of the file that changes when it is replaced (the inode on unix, the creation time
/// on Windows).
pub fn file_id(metadata: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.ino()
    }
    #[cfg(not(unix))]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.creation_time()
    }
}

/// The device the file lives on (Windows: one device; the walk stops at the volume root anyway).
pub fn device_id(metadata: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

/// Whether the current user owns the file (always true on Windows, where cache directories are
/// per user already).
pub fn owned_by_current_user(metadata: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.uid() == rustix::process::getuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

/// Creates `directory` (and parents) private to the user: mode 0700 on unix.
pub fn create_private_dir(directory: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)
}

/// The code and text for the errors a stat can report (Windows: from the error kind).
#[cfg(not(unix))]
pub fn os_error_code(error: &std::io::Error) -> Option<(&'static str, &'static str)> {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => Some(("EACCES", "permission denied")),
        _ => None,
    }
}

#[cfg(unix)]
pub fn os_error_code(error: &std::io::Error) -> Option<(&'static str, &'static str)> {
    use rustix::io::Errno;
    error.raw_os_error().and_then(|raw| {
        let errno = Errno::from_raw_os_error(raw);
        let known = [
            (Errno::PERM, "EPERM", "operation not permitted"),
            (Errno::IO, "EIO", "i/o error"),
            (Errno::NOMEM, "ENOMEM", "not enough memory"),
            (Errno::ACCESS, "EACCES", "permission denied"),
            (Errno::MFILE, "EMFILE", "too many open files"),
            (Errno::NAMETOOLONG, "ENAMETOOLONG", "name too long"),
            (Errno::LOOP, "ELOOP", "too many symbolic links encountered"),
            (
                Errno::OVERFLOW,
                "EOVERFLOW",
                "value too large for defined data type",
            ),
        ];
        known
            .iter()
            .find(|(candidate, _, _)| *candidate == errno)
            .map(|(_, code, text)| (*code, *text))
    })
}

/// The current user's home directory from the password database (`os.homedir()` with `HOME`
/// unset). Reads the `files` source (`/etc/passwd`) only: no unsafe `getpwuid_r` call, so an
/// account known only to another NSS source (LDAP, systemd-homed) gets `None`.
#[cfg(not(unix))]
#[expect(
    clippy::disallowed_methods,
    reason = "the account's profile directory, the same for every request of this user"
)]
pub fn password_database_home() -> Option<String> {
    // Windows has no passwd file: the profile directory is the home.
    std::env::var("USERPROFILE")
        .ok()
        .filter(|home| !home.is_empty())
}

/// See the non-unix variant above.
#[cfg(unix)]
pub fn password_database_home() -> Option<String> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let bytes = std::fs::read("/etc/passwd").ok()?;
    home_for_uid(&String::from_utf8_lossy(&bytes), &uid)
}

/// True where the native path separator is `/`; paths the engine stores and prints relative to a
/// root always use `/`, so elsewhere they are rebuilt component by component.
pub const SEPARATOR_IS_SLASH: bool = std::path::MAIN_SEPARATOR == '/';

/// `fs::canonicalize` with the Windows verbatim prefix removed (`\\?\C:\x` becomes `C:\x`,
/// `\\?\UNC\h\s` becomes `\\h\s`), so a canonical path compares and prints like the path a user
/// typed. Unix: exactly `fs::canonicalize`.
pub fn canonicalize(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    Ok(strip_verbatim(std::fs::canonicalize(path)?))
}

#[cfg(not(windows))]
fn strip_verbatim(path: std::path::PathBuf) -> std::path::PathBuf {
    path
}

#[cfg(windows)]
fn strip_verbatim(path: std::path::PathBuf) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return std::path::PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => std::path::PathBuf::from(rest),
        _ => path,
    }
}

/// The path as text with `/` separators (Windows: `\` becomes `/`).
pub fn slash_text(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if SEPARATOR_IS_SLASH {
        text
    } else {
        text.replace('\\', "/")
    }
}

/// The home field (6th) of the first `passwd(5)` line whose uid field (3rd) is `uid`.
pub fn home_for_uid(passwd: &str, uid: &str) -> Option<String> {
    passwd
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.split(':').collect::<Vec<_>>())
        .find(|fields| fields.len() >= 6 && fields[2] == uid)
        .map(|fields| fields[5].to_string())
        .filter(|home| !home.is_empty())
}
