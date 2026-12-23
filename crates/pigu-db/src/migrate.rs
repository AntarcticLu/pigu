//! Safe, non-destructive one-time SQLite online backup migration from legacy DB to `pigu.db`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags, params};
use tracing::info;

use crate::error::{DbError, DbResult};
use crate::schema::init_schema;

/// Configuration for opening `pigu.db`.
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// Destination path of `pigu.db`.
    pub db_path: PathBuf,
    /// Optional legacy database path to migrate once when `db_path` does not yet exist.
    pub legacy_source: Option<PathBuf>,
    /// Whether automatic one-time migration is enabled.
    pub auto_migrate: bool,
}

impl OpenOptions {
    /// Opens `db_path` with automatic legacy migration disabled.
    #[must_use]
    pub fn fresh(db_path: PathBuf) -> Self {
        Self {
            db_path,
            legacy_source: None,
            auto_migrate: false,
        }
    }

    /// Opens `db_path`, migrating once from `legacy_source` if `db_path` does not exist yet.
    #[must_use]
    pub fn with_legacy_migration(db_path: PathBuf, legacy_source: Option<PathBuf>) -> Self {
        Self {
            db_path,
            legacy_source,
            auto_migrate: true,
        }
    }
}

/// Result of opening or migrating `pigu.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// `pigu.db` already existed and was opened directly.
    AlreadyPresent {
        /// Path to `pigu.db`.
        target: PathBuf,
    },
    /// `pigu.db` did not exist and was atomically cloned via SQLite Online Backup from the legacy DB.
    MigratedFromLegacy {
        /// Read-only legacy source path.
        source: PathBuf,
        /// Newly created `pigu.db` path.
        target: PathBuf,
        /// Size in bytes of the migrated database.
        bytes: u64,
    },
    /// No legacy database was present (or migration was disabled); a fresh `pigu.db` was created.
    InitializedFresh {
        /// Newly created `pigu.db` path.
        target: PathBuf,
    },
}

/// Performs atomic one-time migration if needed and returns an initialized SQLite connection.
pub(crate) fn open_and_prepare(options: &OpenOptions) -> DbResult<(Connection, MigrationOutcome)> {
    if let Some(parent) = options.db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let should_migrate_empty_existing = options.auto_migrate
        && options.db_path.is_file()
        && options
            .legacy_source
            .as_ref()
            .is_some_and(|p| p.is_file() && std::fs::metadata(p).map_or(0, |m| m.len()) > 16_384)
        && is_unmigrated_empty_db(&options.db_path);

    let outcome = if options.db_path.is_file() && !should_migrate_empty_existing {
        MigrationOutcome::AlreadyPresent {
            target: options.db_path.clone(),
        }
    } else if options.auto_migrate
        && let Some(source) = options.legacy_source.as_ref().filter(|p| p.is_file())
    {
        if should_migrate_empty_existing {
            // Remove stale WAL/SHM sidecars of the empty shell DB before atomic rename so SQLite
            // does not replay an older empty WAL on top of the newly cloned legacy database.
            let _ = std::fs::remove_file(format!("{}-wal", options.db_path.display()));
            let _ = std::fs::remove_file(format!("{}-shm", options.db_path.display()));
        }
        let bytes = backup_legacy_atomically(source, &options.db_path)?;
        info!(
            source = %source.display(),
            target = %options.db_path.display(),
            bytes,
            "migrated legacy database into pure pigu.db"
        );
        MigrationOutcome::MigratedFromLegacy {
            source: source.clone(),
            target: options.db_path.clone(),
            bytes,
        }
    } else {
        MigrationOutcome::InitializedFresh {
            target: options.db_path.clone(),
        }
    };

    let conn = Connection::open(&options.db_path)?;
    init_schema(&conn)?;
    record_meta(&conn, &outcome)?;
    Ok((conn, outcome))
}

fn backup_legacy_atomically(source: &Path, target: &Path) -> DbResult<u64> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pigu.db");
    let temp_path = parent.join(format!("{file_name}.migrating.{}", std::process::id()));

    let cleanup = || {
        let _ = std::fs::remove_file(&temp_path);
        let _ = std::fs::remove_file(format!("{}-wal", temp_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", temp_path.display()));
    };
    cleanup();

    let copy_result: Result<(), String> = (|| {
        let src_conn = Connection::open_with_flags(
            source,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| e.to_string())?;
        let mut dst_conn = Connection::open(&temp_path).map_err(|e| e.to_string())?;
        let backup = Backup::new(&src_conn, &mut dst_conn).map_err(|e| e.to_string())?;
        backup
            .run_to_completion(2048, Duration::from_millis(2), None)
            .map_err(|e| e.to_string())?;
        Ok(())
    })();

    if let Err(reason) = copy_result {
        cleanup();
        return Err(DbError::Migration {
            source_path: source.to_path_buf(),
            target_path: target.to_path_buf(),
            reason,
        });
    }

    if let Err(err) = std::fs::rename(&temp_path, target) {
        cleanup();
        return Err(DbError::Io(err));
    }

    let bytes = std::fs::metadata(target).map_or(0, |m| m.len());
    Ok(bytes)
}

fn record_meta(conn: &Connection, outcome: &MigrationOutcome) -> DbResult<()> {
    let now = now_millis();
    conn.execute(
        "INSERT INTO pigu_meta (key, value, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params!["schema_version", "1", now],
    )?;

    if let MigrationOutcome::MigratedFromLegacy { source, .. } = outcome {
        conn.execute(
            "INSERT INTO pigu_meta (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO NOTHING",
            params!["migrated_from", source.display().to_string(), now],
        )?;
    }

    Ok(())
}

fn is_unmigrated_empty_db(db_path: &Path) -> bool {
    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let already_migrated: bool = conn
        .query_row(
            "SELECT 1 FROM pigu_meta WHERE key = 'migrated_from' LIMIT 1",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if already_migrated {
        return false;
    }
    let msg_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_message", [], |r| r.get(0))
        .unwrap_or(1);
    msg_count == 0
}

pub(crate) fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
