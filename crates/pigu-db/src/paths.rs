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
        let home_dir = resolve_home_dir();
        let data_dir = resolve_data_dir(&home_dir);
        let config_dir = resolve_config_dir(&home_dir);
        let db_path = std::env::var_os("PIGU_DB_PATH")
            .filter(|v| !v.is_empty())
            .map_or_else(|| data_dir.join("pigu.db"), PathBuf::from);
        let legacy_data = resolve_legacy_data_dir(&home_dir);
        let legacy_db_path = Some(resolve_legacy_db_path(&legacy_data));
        let legacy_data_dir = Some(legacy_data);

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

fn resolve_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from)
}

fn resolve_data_dir(home: &Path) -> PathBuf {
    if let Some(explicit) = std::env::var_os("PIGU_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("pigu");
    }
    home.join(".local").join("share").join("pigu")
}

fn resolve_config_dir(home: &Path) -> PathBuf {
    if let Some(explicit) = std::env::var_os("PIGU_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("pigu");
    }
    home.join(".config").join("pigu")
}

fn resolve_legacy_data_dir(home: &Path) -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg).join("opencode")
    } else {
        home.join(".local").join("share").join("opencode")
    }
}

/// Resolves the legacy `OpenCode` `SQLite` source path, honoring `OPENCODE_DB` (for example
/// `opencode-local.db` on Linux SSH servers) and falling back between `opencode-local.db`
/// and `opencode.db` by choosing whichever existing database holds the larger history.
fn resolve_legacy_db_path(legacy_data: &Path) -> PathBuf {
    if let Some(env_db) = std::env::var_os("OPENCODE_DB").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(&env_db);
        let candidate = if p.is_absolute() {
            p
        } else {
            legacy_data.join(p)
        };
        if candidate.is_file() {
            return candidate;
        }
    }

    let primary = legacy_data.join("opencode.db");
    let local = legacy_data.join("opencode-local.db");
    match (primary.is_file(), local.is_file()) {
        (true, true) => {
            let primary_sz = std::fs::metadata(&primary).map_or(0, |m| m.len());
            let local_sz = std::fs::metadata(&local).map_or(0, |m| m.len());
            if local_sz > primary_sz {
                local
            } else {
                primary
            }
        }
        (false, true) => local,
        (true | false, false) => primary,
    }
}
