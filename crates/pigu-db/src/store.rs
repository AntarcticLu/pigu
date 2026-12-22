//! Thread-safe SQLite repository operations for projects, worktrees, KV, and sessions.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pigu_schema::project::{
    ProjectCommands, ProjectIcon, ProjectInfo, ProjectTime, ProjectUpdateInput,
};
use pigu_schema::session::SessionSummary;
use pigu_schema::worktree::WorktreeDirectory;
use rusqlite::{Connection, OptionalExtension, params};
use sha1::{Digest, Sha1};

use crate::error::{DbError, DbResult};
use crate::migrate::{MigrationOutcome, OpenOptions, now_millis, open_and_prepare};
use crate::paths::PiguPaths;

/// High-level diagnostic counters for `pigu db status`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DbStats {
    /// Active database file path.
    pub path: String,
    /// Database file size in bytes.
    pub size_bytes: u64,
    /// Total projects stored.
    pub projects: i64,
    /// Total sessions stored.
    pub sessions: i64,
    /// Total messages stored.
    pub messages: i64,
    /// Total worktree rows stored.
    pub worktrees: i64,
    /// Optional provenance path if this DB was migrated from a legacy database.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migrated_from: Option<String>,
}

/// Input parameters for upserting a project row.
#[derive(Debug, Clone)]
pub struct ProjectUpsert {
    /// Project ID (`global` or stable hash).
    pub id: String,
    /// Canonical worktree/root directory.
    pub canonical: String,
    /// Optional VCS provider name (`"git"`).
    pub vcs: Option<String>,
    /// Optional display name.
    pub name: Option<String>,
}

/// Input parameters for upserting a discovered external CLI session.
#[derive(Debug, Clone)]
pub struct ExternalSessionUpsert {
    /// Deterministic Pigu session ID (`ses_ext_<source>_<sha1>`).
    pub id: String,
    /// Source engine slug (`codex`, `claude`, `agy`, `deepseek-harness`, etc.).
    pub source: String,
    /// Raw upstream conversation ID.
    pub external_id: String,
    /// Working directory path.
    pub directory: String,
    /// Cleaned title.
    pub title: String,
    /// Optional model identifier.
    pub model: Option<String>,
    /// Creation timestamp (ms).
    pub created_at: i64,
    /// Last modification timestamp (ms).
    pub updated_at: i64,
    /// Synced transcript byte size.
    pub synced_file_size: u64,
    /// Synced transcript mtime (ms).
    pub synced_mtime_ms: i64,
    /// Transcript file path on disk.
    pub file_path: String,
}

/// Pure Pigu SQLite database handle.
#[derive(Clone)]
pub struct PiguDb {
    path: PathBuf,
    conn: Arc<Mutex<Connection>>,
    migration: MigrationOutcome,
}

impl PiguDb {
    /// Opens the default `~/.local/share/pigu/pigu.db`, performing one-time legacy migration if applicable.
    pub fn open_default() -> DbResult<Self> {
        let paths = PiguPaths::resolve();
        Self::open(&OpenOptions::with_legacy_migration(
            paths.db_path,
            paths.legacy_db_path,
        ))
    }

    /// Opens `pigu.db` according to explicit `options`.
    pub fn open(options: &OpenOptions) -> DbResult<Self> {
        let (conn, migration) = open_and_prepare(options)?;
        Ok(Self {
            path: options.db_path.clone(),
            conn: Arc::new(Mutex::new(conn)),
            migration,
        })
    }

    /// Returns the resolved `pigu.db` path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the migration status recorded when opening this handle.
    #[must_use]
    pub fn migration_outcome(&self) -> &MigrationOutcome {
        &self.migration
    }

    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> DbResult<T>) -> DbResult<T> {
        let guard = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        f(&guard)
    }

    pub(crate) fn with_conn_mut<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> DbResult<T>,
    ) -> DbResult<T> {
        let mut guard = self.conn.lock().map_err(|_| DbError::LockPoisoned)?;
        f(&mut guard)
    }

    /// Returns diagnostic database statistics.
    pub fn stats(&self) -> DbResult<DbStats> {
        let size_bytes = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        self.with_conn(|conn| {
            let projects = count_table(conn, "project")?;
            let sessions = count_table(conn, "session_v2")?;
            let messages = count_table(conn, "session_message")?;
            let worktrees = count_table(conn, "worktree")?;
            let migrated_from: Option<String> = conn
                .query_row(
                    "SELECT value FROM pigu_meta WHERE key = 'migrated_from'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(DbStats {
                path: self.path.display().to_string(),
                size_bytes,
                projects,
                sessions,
                messages,
                worktrees,
                migrated_from,
            })
        })
    }

    /// Lists stored projects, excluding archived ones unless `include_archived` is true.
    pub fn list_projects(&self, include_archived: bool) -> DbResult<Vec<ProjectInfo>> {
        self.with_conn(|conn| {
            let sql = if include_archived {
                "SELECT id, worktree, vcs, name, icon_url, icon_url_override, icon_color,
                        time_created, time_updated, time_active, time_archived, sandboxes, commands
                 FROM project
                 ORDER BY time_active DESC, time_updated DESC, id ASC"
            } else {
                "SELECT id, worktree, vcs, name, icon_url, icon_url_override, icon_color,
                        time_created, time_updated, time_active, time_archived, sandboxes, commands
                 FROM project
                 WHERE time_archived IS NULL
                 ORDER BY time_active DESC, time_updated DESC, id ASC"
            };
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map([], map_project_row)?;
            let mut projects = Vec::new();
            for row in rows {
                projects.push(row?);
            }
            Ok(projects)
        })
    }

    /// Fetches one project by ID.
    pub fn get_project(&self, project_id: &str) -> DbResult<Option<ProjectInfo>> {
        self.with_conn(|conn| get_project_inner(conn, project_id))
    }

    /// Finds an active project whose canonical worktree matches `directory`.
    pub fn find_project_by_directory(&self, directory: &str) -> DbResult<Option<ProjectInfo>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, worktree, vcs, name, icon_url, icon_url_override, icon_color,
                        time_created, time_updated, time_active, time_archived, sandboxes, commands
                 FROM project
                 WHERE worktree = ?1
                 LIMIT 1",
            )?;
            stmt.query_row(params![directory], map_project_row)
                .optional()
                .map_err(DbError::from)
        })
    }

    /// Inserts or updates a project record and returns the stored `ProjectInfo`.
    pub fn upsert_project(&self, input: &ProjectUpsert) -> DbResult<ProjectInfo> {
        let now = now_millis();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO project (id, worktree, vcs, name, time_created, time_updated, time_active, sandboxes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?5, '[]')
                 ON CONFLICT(id) DO UPDATE SET
                   worktree = excluded.worktree,
                   vcs = COALESCE(excluded.vcs, project.vcs),
                   name = COALESCE(excluded.name, project.name),
                   time_updated = excluded.time_updated,
                   time_archived = NULL",
                params![input.id, input.canonical, input.vcs, input.name, now],
            )?;
            get_project_inner(conn, &input.id)?
                .ok_or_else(|| DbError::ProjectNotFound(input.id.clone()))
        })
    }

    /// Updates mutable project fields (`canonical`, `name`, `icon`, `commands`).
    pub fn update_project(
        &self,
        project_id: &str,
        patch: &ProjectUpdateInput,
    ) -> DbResult<Option<ProjectInfo>> {
        let now = now_millis();
        self.with_conn(|conn| {
            let Some(existing) = get_project_inner(conn, project_id)? else {
                return Ok(None);
            };
            let canonical = patch.canonical.as_deref().unwrap_or(&existing.canonical);
            let name = match &patch.name {
                Some(v) if v.is_empty() => None,
                Some(v) => Some(v.as_str()),
                None => existing.name.as_deref(),
            };
            let (icon_url, icon_override, icon_color) = match &patch.icon {
                Some(icon) => (
                    icon.url.as_deref(),
                    icon.icon_override.as_deref(),
                    icon.color.as_deref(),
                ),
                None => existing.icon.as_ref().map_or((None, None, None), |icon| {
                    (
                        icon.url.as_deref(),
                        icon.icon_override.as_deref(),
                        icon.color.as_deref(),
                    )
                }),
            };
            let commands_json = match &patch.commands {
                Some(cmds) => Some(serde_json::to_string(cmds)?),
                None => existing
                    .commands
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
            };
            conn.execute(
                "UPDATE project
                 SET worktree = ?1,
                     name = ?2,
                     icon_url = ?3,
                     icon_url_override = ?4,
                     icon_color = ?5,
                     commands = ?6,
                     time_updated = ?7
                 WHERE id = ?8",
                params![
                    canonical,
                    name,
                    icon_url,
                    icon_override,
                    icon_color,
                    commands_json,
                    now,
                    project_id,
                ],
            )?;
            get_project_inner(conn, project_id)
        })
    }

    /// Removes a project and cascades deletion to its worktrees and sessions.
    pub fn remove_project(&self, project_id: &str) -> DbResult<bool> {
        self.with_conn(|conn| {
            let affected =
                conn.execute("DELETE FROM project WHERE id = ?1", params![project_id])?;
            Ok(affected > 0)
        })
    }

    /// Lists saved worktrees for a project (fails with `ProjectNotFound` if the project does not exist).
    pub fn list_worktrees(&self, project_id: &str) -> DbResult<Vec<WorktreeDirectory>> {
        self.with_conn(|conn| {
            if get_project_inner(conn, project_id)?.is_none() {
                return Err(DbError::ProjectNotFound(project_id.to_owned()));
            }
            let mut stmt = conn.prepare(
                "SELECT directory, strategy
                 FROM worktree
                 WHERE project_id = ?1
                 ORDER BY time_created DESC, directory ASC",
            )?;
            let rows = stmt.query_map(params![project_id], |row| {
                Ok(WorktreeDirectory {
                    directory: row.get(0)?,
                    strategy: row.get(1)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Looks up one saved worktree entry.
    pub fn find_worktree(
        &self,
        project_id: &str,
        directory: &str,
    ) -> DbResult<Option<WorktreeDirectory>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT directory, strategy
                 FROM worktree
                 WHERE project_id = ?1 AND directory = ?2",
            )?;
            stmt.query_row(params![project_id, directory], |row| {
                Ok(WorktreeDirectory {
                    directory: row.get(0)?,
                    strategy: row.get(1)?,
                })
            })
            .optional()
            .map_err(DbError::from)
        })
    }

    /// Inserts or updates a saved worktree row. Returns `true` if a row was inserted or modified.
    pub fn upsert_worktree(
        &self,
        project_id: &str,
        directory: &str,
        strategy: Option<&str>,
        replace: bool,
    ) -> DbResult<bool> {
        let now = now_millis();
        self.with_conn(|conn| {
            let affected = if replace {
                conn.execute(
                    "INSERT INTO worktree (project_id, directory, strategy, time_created)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(project_id, directory) DO UPDATE SET strategy = excluded.strategy",
                    params![project_id, directory, strategy, now],
                )?
            } else if strategy.is_some() {
                conn.execute(
                    "INSERT INTO worktree (project_id, directory, strategy, time_created)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(project_id, directory) DO UPDATE SET strategy = excluded.strategy
                     WHERE worktree.strategy IS NULL",
                    params![project_id, directory, strategy, now],
                )?
            } else {
                conn.execute(
                    "INSERT OR IGNORE INTO worktree (project_id, directory, strategy, time_created)
                     VALUES (?1, ?2, NULL, ?3)",
                    params![project_id, directory, now],
                )?
            };
            Ok(affected > 0)
        })
    }

    /// Deletes a saved worktree row.
    pub fn remove_worktree(&self, project_id: &str, directory: &str) -> DbResult<bool> {
        self.with_conn(|conn| {
            let affected = conn.execute(
                "DELETE FROM worktree WHERE project_id = ?1 AND directory = ?2",
                params![project_id, directory],
            )?;
            Ok(affected > 0)
        })
    }

    /// Reads one value from the `kv` table.
    pub fn kv_get(&self, key: &str) -> DbResult<Option<String>> {
        self.with_conn(|conn| {
            conn.query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(DbError::from)
        })
    }

    /// Upserts one value in the `kv` table.
    pub fn kv_set(&self, key: &str, value: &str) -> DbResult<()> {
        let now = now_millis();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO kv (key, value, time_created, time_updated)
                 VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, time_updated = excluded.time_updated",
                params![key, value, now],
            )?;
            Ok(())
        })
    }

    /// Lists recent sessions, optionally filtered by `project_id`.
    pub fn list_sessions(
        &self,
        project_id: Option<&str>,
        limit: usize,
    ) -> DbResult<Vec<SessionSummary>> {
        let limit_i64 = i64::try_from(limit).unwrap_or(100);
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn.prepare(
                    "SELECT id, project_id, parent_id, slug, directory, title, time_created, time_updated
                     FROM session_v2
                     WHERE project_id = ?1 AND time_archived IS NULL
                     ORDER BY time_updated DESC
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![pid, limit_i64], map_session_row)?;
                for row in rows {
                    out.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, project_id, parent_id, slug, directory, title, time_created, time_updated
                     FROM session_v2
                     WHERE time_archived IS NULL
                     ORDER BY time_updated DESC
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit_i64], map_session_row)?;
                for row in rows {
                    out.push(row?);
                }
            }
            Ok(out)
        })
    }

    /// Upserts a discovered external CLI session if it is new or its transcript mtime/size changed.
    /// Returns `true` when the row was inserted or updated, `false` when skipped as unchanged.
    pub fn upsert_external_session(&self, item: &ExternalSessionUpsert) -> DbResult<bool> {
        self.with_conn(|conn| {
            let existing_meta: Option<String> = conn
                .query_row(
                    "SELECT metadata FROM session_v2 WHERE id = ?1",
                    params![item.id],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(raw_meta) = existing_meta
                && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw_meta)
            {
                let same_size = parsed
                    .get("syncedFileSize")
                    .and_then(serde_json::Value::as_u64)
                    == Some(item.synced_file_size);
                let same_mtime = parsed
                    .get("syncedMtimeMs")
                    .and_then(serde_json::Value::as_i64)
                    == Some(item.synced_mtime_ms);
                if same_size && same_mtime {
                    return Ok(false);
                }
            }

            let project_id = ensure_project_for_directory(conn, &item.directory)?;
            let metadata = serde_json::json!({
                "externalSource": item.source,
                "externalID": item.external_id,
                "externalFilePath": item.file_path,
                "syncedFileSize": item.synced_file_size,
                "syncedMtimeMs": item.synced_mtime_ms,
                "parserEngine": "pigu-rust"
            });
            let metadata_str = serde_json::to_string(&metadata)?;
            let slug = format!("ext-{}", item.id.chars().take(24).collect::<String>());
            let version = env!("CARGO_PKG_VERSION");

            conn.execute(
                "INSERT INTO session_v2 (
                    id, project_id, slug, directory, title, version, metadata, model, time_created, time_updated
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    project_id = excluded.project_id,
                    directory = excluded.directory,
                    title = excluded.title,
                    metadata = excluded.metadata,
                    model = COALESCE(excluded.model, session_v2.model),
                    time_updated = MAX(session_v2.time_updated, excluded.time_updated)",
                params![
                    item.id,
                    project_id,
                    slug,
                    item.directory,
                    item.title,
                    version,
                    metadata_str,
                    item.model,
                    item.created_at,
                    item.updated_at,
                ],
            )?;
            Ok(true)
        })
    }
}

pub(crate) fn ensure_project_for_directory(conn: &Connection, directory: &str) -> DbResult<String> {
    if let Some(existing_id) = conn
        .query_row(
            "SELECT id FROM project WHERE worktree = ?1 LIMIT 1",
            params![directory],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(existing_id);
    }

    let mut hasher = Sha1::new();
    hasher.update(directory.as_bytes());
    let project_id = hex::encode(hasher.finalize());
    let now = now_millis();
    let has_git = Path::new(directory).join(".git").exists();
    let vcs = has_git.then_some("git");
    conn.execute(
        "INSERT OR IGNORE INTO project (id, worktree, vcs, time_created, time_updated, time_active, sandboxes)
         VALUES (?1, ?2, ?3, ?4, ?4, ?4, '[]')",
        params![project_id, directory, vcs, now],
    )?;
    Ok(project_id)
}

fn count_table(conn: &Connection, table: &str) -> DbResult<i64> {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    let count: i64 = conn.query_row(&sql, [], |row| row.get(0))?;
    Ok(count)
}

fn get_project_inner(conn: &Connection, project_id: &str) -> DbResult<Option<ProjectInfo>> {
    let mut stmt = conn.prepare(
        "SELECT id, worktree, vcs, name, icon_url, icon_url_override, icon_color,
                time_created, time_updated, time_active, time_archived, sandboxes, commands
         FROM project
         WHERE id = ?1",
    )?;
    stmt.query_row(params![project_id], map_project_row)
        .optional()
        .map_err(DbError::from)
}

fn map_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectInfo> {
    let icon_url: Option<String> = row.get(4)?;
    let icon_override: Option<String> = row.get(5)?;
    let icon_color: Option<String> = row.get(6)?;
    let icon = if icon_url.is_some() || icon_override.is_some() || icon_color.is_some() {
        Some(ProjectIcon {
            url: icon_url,
            icon_override,
            color: icon_color,
        })
    } else {
        None
    };

    let sandboxes_raw: String = row.get(11)?;
    let sandboxes: Vec<String> = serde_json::from_str(&sandboxes_raw).unwrap_or_default();
    let commands_raw: Option<String> = row.get(12)?;
    let commands: Option<ProjectCommands> = commands_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());

    Ok(ProjectInfo {
        id: row.get(0)?,
        canonical: row.get(1)?,
        vcs: row.get(2)?,
        name: row.get(3)?,
        icon,
        commands,
        time: ProjectTime {
            created: row.get(7)?,
            updated: row.get(8)?,
            active: row.get(9)?,
            archived: row.get(10)?,
        },
        sandboxes,
    })
}

fn map_session_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionSummary> {
    Ok(SessionSummary {
        id: row.get(0)?,
        project_id: row.get(1)?,
        parent_id: row.get(2)?,
        slug: row.get(3)?,
        directory: row.get(4)?,
        title: row.get(5)?,
        time_created: row.get(6)?,
        time_updated: row.get(7)?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn initializes_fresh_db_and_supports_project_worktree_crud() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("pigu.db");
        let db = PiguDb::open(&OpenOptions::fresh(db_path)).unwrap();
        assert!(matches!(
            db.migration_outcome(),
            MigrationOutcome::InitializedFresh { .. }
        ));

        let proj = db
            .upsert_project(&ProjectUpsert {
                id: "proj_alpha".into(),
                canonical: "/tmp/alpha".into(),
                vcs: Some("git".into()),
                name: Some("Alpha".into()),
            })
            .unwrap();
        assert_eq!(proj.id, "proj_alpha");
        assert_eq!(proj.canonical, "/tmp/alpha");
        assert_eq!(proj.vcs.as_deref(), Some("git"));

        let listed = db.list_projects(false).unwrap();
        assert_eq!(listed.len(), 1);

        let updated = db
            .update_project(
                "proj_alpha",
                &ProjectUpdateInput {
                    name: Some("Alpha Renamed".into()),
                    commands: Some(ProjectCommands {
                        start: Some("echo hi".into()),
                    }),
                    ..ProjectUpdateInput::default()
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated.name.as_deref(), Some("Alpha Renamed"));
        assert_eq!(
            updated.commands.as_ref().and_then(|c| c.start.as_deref()),
            Some("echo hi")
        );

        assert!(
            db.upsert_worktree("proj_alpha", "/tmp/alpha-wt", Some("git"), true)
                .unwrap()
        );
        let wts = db.list_worktrees("proj_alpha").unwrap();
        assert_eq!(wts.len(), 1);
        assert_eq!(wts[0].directory, "/tmp/alpha-wt");
        assert_eq!(wts[0].strategy.as_deref(), Some("git"));

        assert!(db.remove_worktree("proj_alpha", "/tmp/alpha-wt").unwrap());
        assert_eq!(db.list_worktrees("proj_alpha").unwrap().len(), 0);

        assert!(db.remove_project("proj_alpha").unwrap());
        assert_eq!(db.list_projects(false).unwrap().len(), 0);
    }

    #[test]
    fn migrates_legacy_db_once_non_destructively_and_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let legacy_path = dir.path().join("legacy/opencode.db");
        std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();

        // Seed a legacy DB with one project and one session.
        {
            let legacy_conn = Connection::open(&legacy_path).unwrap();
            crate::schema::init_schema(&legacy_conn).unwrap();
            legacy_conn
                .execute(
                    "INSERT INTO project (id, worktree, vcs, name, time_created, time_updated, time_active, sandboxes)
                     VALUES ('p1', '/tmp/legacy-repo', 'git', 'LegacyRepo', 100, 200, 300, '[]')",
                    [],
                )
                .unwrap();
            legacy_conn
                .execute(
                    "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
                     VALUES ('ses_1', 'p1', 's1', '/tmp/legacy-repo', 'Old Chat', '1.0.0', 100, 200)",
                    [],
                )
                .unwrap();
        }

        let target_path = dir.path().join("pigu/pigu.db");
        let db = PiguDb::open(&OpenOptions::with_legacy_migration(
            target_path.clone(),
            Some(legacy_path.clone()),
        ))
        .unwrap();
        assert!(matches!(
            db.migration_outcome(),
            MigrationOutcome::MigratedFromLegacy { .. }
        ));

        let stats = db.stats().unwrap();
        assert_eq!(stats.projects, 1);
        assert_eq!(stats.sessions, 1);
        assert!(stats.migrated_from.is_some());

        // Mutate pigu.db and confirm legacy DB stays untouched and re-open does not overwrite.
        db.kv_set("pigu_only", "yes").unwrap();
        drop(db);

        let reopened = PiguDb::open(&OpenOptions::with_legacy_migration(
            target_path,
            Some(legacy_path.clone()),
        ))
        .unwrap();
        assert!(matches!(
            reopened.migration_outcome(),
            MigrationOutcome::AlreadyPresent { .. }
        ));
        assert_eq!(
            reopened.kv_get("pigu_only").unwrap().as_deref(),
            Some("yes")
        );

        // Verify legacy DB does NOT contain `pigu_only`.
        let legacy_check = Connection::open(&legacy_path).unwrap();
        let legacy_kv: Option<String> = legacy_check
            .query_row("SELECT value FROM kv WHERE key = 'pigu_only'", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap();
        assert_eq!(legacy_kv, None);
    }

    #[test]
    fn external_session_upsert_skips_unchanged_mtime_and_size() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let item = ExternalSessionUpsert {
            id: "ses_ext_codex_abc".into(),
            source: "codex".into(),
            external_id: "thread-1".into(),
            directory: dir.path().display().to_string(),
            title: "Build rust backend".into(),
            model: Some("gpt-5.4".into()),
            created_at: 1000,
            updated_at: 2000,
            synced_file_size: 4096,
            synced_mtime_ms: 2000,
            file_path: "/tmp/rollout.jsonl".into(),
        };

        assert!(db.upsert_external_session(&item).unwrap());
        assert!(!db.upsert_external_session(&item).unwrap());

        let mut updated = item;
        updated.synced_file_size = 8192;
        updated.updated_at = 3000;
        assert!(db.upsert_external_session(&updated).unwrap());

        let sessions = db.list_sessions(None, 10).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.as_deref(), Some("Build rust backend"));
    }
}
