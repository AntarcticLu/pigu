//! Pure Pigu runtime path resolution (`~/.local/share/pigu`, `~/.config/pigu`, legacy fallback).

use std::path::{Path, PathBuf};

/// Resolved filesystem paths for a Pigu installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiguPaths {
    /// User home directory.
    pub home_dir: PathBuf,
    /// Primary Pigu data directory (`~/.local/share/pigu`).
    pub data_dir: PathBuf,
    /// Primary Pigu configuration directory (`~/.config/pigu`).
    pub config_dir: PathBuf,
    /// Primary Pigu SQLite database (`<data_dir>/pigu.db`).
    pub db_path: PathBuf,
    /// Optional legacy database path used solely as a read-only one-time migration source.
    pub legacy_db_path: Option<PathBuf>,
    /// Optional legacy data directory used solely for one-time non-destructive asset reads.
    pub legacy_data_dir: Option<PathBuf>,
}

impl PiguPaths {
    /// Resolves standard Pigu directories from environment variables and OS defaults.
    #[must_use]
    pub fn resolve() -> Self {
        let home_dir = resolve_user_home_dir();
        let data_dir = resolve_data_dir(&home_dir);
        let config_dir = resolve_config_dir(&home_dir);
        let db_path = std::env::var_os("PIGU_DB_PATH")
            .filter(|v| !v.is_empty())
            .map_or_else(|| data_dir.join("pigu.db"), PathBuf::from);
        let legacy_dirs = resolve_legacy_data_dirs(&home_dir);
        let legacy_db_path = resolve_legacy_db_path(&legacy_dirs);
        let legacy_data_dir = legacy_db_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .or_else(|| legacy_dirs.into_iter().next());

        Self {
            home_dir,
            data_dir,
            config_dir,
            db_path,
            legacy_db_path,
            legacy_data_dir,
        }
    }

    /// Constructs isolated paths rooted inside `root` (useful for tests and ephemeral instances).
    #[must_use]
    pub fn under(root: &Path) -> Self {
        let home_dir = root.join("home");
        let data_dir = root.join("data");
        let config_dir = root.join("config");
        let db_path = data_dir.join("pigu.db");
        Self {
            home_dir,
            data_dir,
            config_dir,
            db_path,
            legacy_db_path: None,
            legacy_data_dir: None,
        }
    }
}

/// Resolves the active user's home directory safely across macOS, Linux, and Windows.
///
/// On Windows, prefers `USERPROFILE` (and `HOMEDRIVE` + `HOMEPATH`) over `HOME` so Git Bash /
/// MSYS POSIX paths (`/c/Users/...`) or empty `HOME` strings never redirect Pigu to `%TEMP%`.
#[must_use]
pub fn resolve_user_home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return strip_windows_verbatim_path(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return strip_windows_verbatim_path(PathBuf::from(combined));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let candidate = PathBuf::from(home);
            if candidate.is_dir() || !candidate.to_string_lossy().starts_with('/') {
                return strip_windows_verbatim_path(candidate);
            }
        }
        std::env::temp_dir()
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map_or_else(std::env::temp_dir, PathBuf::from)
    }
}

/// Strips Windows extended-length verbatim path prefixes (`\\?\`, `\\?\UNC\`, `//?/`, `//?/UNC/`).
#[must_use]
pub fn strip_windows_verbatim_prefix(raw: &str) -> String {
    if let Some(unc) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        return format!(r"\\{unc}");
    }
    if let Some(unc) = raw
        .strip_prefix("//?/UNC/")
        .or_else(|| raw.strip_prefix("//?/unc/"))
    {
        return format!("//{unc}");
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return rest.to_owned();
    }
    if let Some(rest) = raw.strip_prefix("//?/") {
        return rest.to_owned();
    }
    raw.to_owned()
}

/// Strips Windows extended-length verbatim prefixes from a [`PathBuf`].
#[must_use]
pub fn strip_windows_verbatim_path(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.starts_with("//?/") {
        PathBuf::from(strip_windows_verbatim_prefix(&raw))
    } else {
        path
    }
}

fn resolve_data_dir(home: &Path) -> PathBuf {
    if let Some(explicit) = std::env::var_os("PIGU_DATA_DIR").filter(|v| !v.is_empty()) {
        return strip_windows_verbatim_path(PathBuf::from(explicit));
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return strip_windows_verbatim_path(PathBuf::from(xdg)).join("pigu");
    }
    home.join(".local").join("share").join("pigu")
}

fn resolve_config_dir(home: &Path) -> PathBuf {
    if let Some(explicit) = std::env::var_os("PIGU_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return strip_windows_verbatim_path(PathBuf::from(explicit));
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return strip_windows_verbatim_path(PathBuf::from(xdg)).join("pigu");
    }
    home.join(".config").join("pigu")
}

fn resolve_legacy_data_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |candidate: PathBuf| {
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    };
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        push_unique(strip_windows_verbatim_path(PathBuf::from(xdg)).join("opencode"));
    }
    push_unique(home.join(".local").join("share").join("opencode"));
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        push_unique(strip_windows_verbatim_path(PathBuf::from(local)).join("opencode"));
    }
    if let Some(roaming) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        push_unique(strip_windows_verbatim_path(PathBuf::from(roaming)).join("opencode"));
    }
    push_unique(home.join("AppData").join("Local").join("opencode"));
    push_unique(home.join("AppData").join("Roaming").join("opencode"));
    dirs
}

/// Resolves the legacy `OpenCode` `SQLite` source path, honoring `OPENCODE_DB` (for example
/// `opencode-local.db` on Linux SSH servers) and falling back across `.local/share/opencode`,
/// `%LOCALAPPDATA%\opencode`, and `%APPDATA%\opencode` by choosing whichever existing database
/// holds the largest history.
fn resolve_legacy_db_path(legacy_dirs: &[PathBuf]) -> Option<PathBuf> {
    if let Some(env_db) = std::env::var_os("OPENCODE_DB").filter(|v| !v.is_empty()) {
        let p = strip_windows_verbatim_path(PathBuf::from(&env_db));
        if p.is_absolute() && p.is_file() {
            return Some(p);
        }
        for dir in legacy_dirs {
            let candidate = dir.join(&p);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let mut best: Option<(u64, PathBuf)> = None;
    for dir in legacy_dirs {
        for name in ["opencode.db", "opencode-local.db"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                let sz = std::fs::metadata(&candidate).map_or(0, |m| m.len());
                if best.as_ref().is_none_or(|(best_sz, _)| sz > *best_sz) {
                    best = Some((sz, candidate));
                }
            }
        }
    }

    best.map(|(_, p)| p)
        .or_else(|| legacy_dirs.first().map(|d| d.join("opencode.db")))
}
