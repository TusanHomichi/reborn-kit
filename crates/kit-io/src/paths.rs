//! Cross-platform user-data directory resolution and opt-in portable data
//! roots, parameterized over environment values so callers can test every OS
//! rule deterministically without mutating process state.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Target operating system family for user-data directory layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostOs {
    /// Linux / BSD (`$XDG_DATA_HOME`, else `$HOME/.local/share`).
    Linux,
    /// macOS (`$HOME/Library/Application Support`).
    MacOs,
    /// Windows (`%APPDATA%`, else `%USERPROFILE%\AppData\Roaming`).
    Windows,
}

impl HostOs {
    /// Returns the host operating system family compiled for.
    #[must_use]
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }
}

/// Snapshot of environment variables consulted by [`user_data_dir`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EnvDirs {
    /// `$XDG_DATA_HOME` (Linux).
    pub xdg_data_home: Option<OsString>,
    /// `$HOME` (Linux, macOS).
    pub home: Option<OsString>,
    /// `%APPDATA%` (Windows).
    pub appdata: Option<OsString>,
    /// `%USERPROFILE%` (Windows).
    pub userprofile: Option<OsString>,
}

impl EnvDirs {
    /// Captures the relevant environment variables from the current process.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            xdg_data_home: std::env::var_os("XDG_DATA_HOME"),
            home: std::env::var_os("HOME"),
            appdata: std::env::var_os("APPDATA"),
            userprofile: std::env::var_os("USERPROFILE"),
        }
    }
}

fn non_empty_path(raw: Option<&OsStr>) -> Option<PathBuf> {
    raw.filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub(crate) fn is_single_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains('\0')
}

/// Resolves the platform per-user data directory for `app_name`:
/// - Linux: `$XDG_DATA_HOME/<app_name>`, else `$HOME/.local/share/<app_name>`
/// - macOS: `$HOME/Library/Application Support/<app_name>`
/// - Windows: `%APPDATA%\<app_name>`, else `%USERPROFILE%\AppData\Roaming\<app_name>`
/// - Fallback: `<fallback_root>/<app_name>` when all relevant env vars are unset/empty
///
/// Returns `None` if `app_name` is empty or contains path separators, or if no
/// base directory is available.
#[must_use]
pub fn user_data_dir(
    app_name: &str,
    os: HostOs,
    env: &EnvDirs,
    fallback_root: Option<&Path>,
) -> Option<PathBuf> {
    if !is_single_name(app_name) {
        return None;
    }
    let resolved = match os {
        HostOs::Linux => non_empty_path(env.xdg_data_home.as_deref())
            .or_else(|| non_empty_path(env.home.as_deref()).map(|h| h.join(".local/share"))),
        HostOs::MacOs => non_empty_path(env.home.as_deref())
            .map(|h| h.join("Library").join("Application Support")),
        HostOs::Windows => non_empty_path(env.appdata.as_deref()).or_else(|| {
            non_empty_path(env.userprofile.as_deref()).map(|u| u.join("AppData").join("Roaming"))
        }),
    };
    resolved
        .or_else(|| fallback_root.map(Path::to_path_buf))
        .map(|base| base.join(app_name))
}

/// Resolves the active host's per-user data directory for `app_name` from the
/// current process environment.
#[must_use]
pub fn current_user_data_dir(app_name: &str, fallback_root: Option<&Path>) -> Option<PathBuf> {
    user_data_dir(
        app_name,
        HostOs::current(),
        &EnvDirs::from_env(),
        fallback_root,
    )
}

/// Resolves an opt-in portable data root:
/// 1. `explicit_env` when set and non-empty.
/// 2. The directory containing `executable` when a regular file named
///    `sentinel` exists beside it (for example `"portable.txt"`).
///
/// Returns `None` when neither is active or `sentinel` is not a plain file
/// name.
#[must_use]
pub fn portable_root(
    explicit_env: Option<&OsStr>,
    executable: Option<&Path>,
    sentinel: &str,
) -> Option<PathBuf> {
    if let Some(dir) = explicit_env.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if !is_single_name(sentinel) {
        return None;
    }
    let exe_dir = executable?.parent()?;
    exe_dir
        .join(sentinel)
        .is_file()
        .then(|| exe_dir.to_path_buf())
}
