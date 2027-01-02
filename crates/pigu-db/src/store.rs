//! Thread-safe SQLite repository operations for projects, worktrees, KV, and sessions.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pigu_schema::project::{
    ProjectCommands, ProjectIcon, ProjectInfo, ProjectTime, ProjectUpdateInput,
};
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{
    AssistantContent, AssistantTime, CreatedTime, ExternalSessionSummary, ExternalSourceApp,
    ExternalTranscriptEntry, SessionError, SessionMessage, SessionSummary, TokenUsage,
    ToolCallState, ToolOutputContent, ToolTime,
};
use pigu_schema::worktree::WorktreeDirectory;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};

use crate::error::{DbError, DbResult};
use crate::migrate::{MigrationOutcome, OpenOptions, now_millis, open_and_prepare};
use crate::paths::{PiguPaths, strip_windows_verbatim_prefix};

/// Current Rust external session parser version stored in `session_v2.metadata.parserVersion`.
pub const EXTERNAL_PARSER_VERSION: i64 = 9;
const EXTERNAL_MESSAGE_SEQ_BASE: i64 = 1_000_000;

/// Metadata snapshot used to decide whether an external session needs on-demand transcript refresh.
#[derive(Debug, Clone)]
pub struct ExternalRefreshTarget {
    /// Source engine slug (`codex`, `claude`, `agy`, `deepseek-harness`, ...).
    pub source: ExternalSourceApp,
    /// Upstream conversation/thread ID.
    pub external_id: String,
    /// Stored transcript file path on disk (already stripped of `\\?\` prefix).
    pub file_path: String,
    /// Stored working directory.
    pub directory: String,
    /// Stored session title, if any.
    pub title: Option<String>,
    /// Last synced file byte size.
    pub synced_file_size: u64,
    /// Last synced file mtime (Unix ms).
    pub synced_mtime_ms: i64,
    /// Stored `metadata.parserVersion` (0 when absent).
    pub parser_version: i64,
    /// Current message count in `session_message`.
    pub message_count: i64,
    /// Whether the user explicitly detached/reverted this external session inside Pigu.
    pub native_detached: bool,
}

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
    /// Source engine slug (`codex`, `claude`, `agy`, `pi`, `deepseek-harness`, etc.).
    pub source: String,
    /// Human-readable source label stored in `metadata.sourceLabel` (`Codex`, `Claude`, `AGY`, `Pi`, `DSH`, ...).
    pub source_label: String,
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
    /// Parsed conversation turns from the external transcript.
    pub entries: Vec<ExternalTranscriptEntry>,
}

impl ExternalSessionUpsert {
    /// Builds an [`ExternalSessionUpsert`] directly from a discovered [`ExternalSessionSummary`].
    #[must_use]
    pub fn from_summary(summary: &ExternalSessionSummary) -> Self {
        let synced_mtime_ms = if !summary.file_path.is_empty()
            && let Ok(meta) = std::fs::metadata(&summary.file_path)
            && let Ok(modified) = meta.modified()
            && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            i64::try_from(dur.as_millis()).unwrap_or(summary.updated_at)
        } else {
            summary.updated_at
        };
        Self {
            id: summary.id.clone(),
            source: summary.source.as_str().to_owned(),
            source_label: summary.source_label.clone(),
            external_id: summary.external_id.clone(),
            directory: summary.cwd.clone(),
            title: summary.title.clone(),
            model: summary.model.clone(),
            created_at: summary.created_at,
            updated_at: summary.updated_at,
            synced_file_size: summary.file_size,
            synced_mtime_ms,
            file_path: summary.file_path.clone(),
            entries: summary.entries.clone(),
        }
    }
}

/// Summary counters produced by [`PiguDb::repair_v120_corrupted_external_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalRepairReport {
    /// Number of empty/duplicate `v1.2.0` ghost rows removed.
    pub deleted_ghosts: usize,
    /// Number of corrupted rows restored from legacy DB or metadata/messages.
    pub repaired_rows: usize,
    /// Number of orphaned fallback `~/.pigu/projects/*` entries cleaned up.
    pub cleaned_projects: usize,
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

    /// Returns the set of external session IDs and transcript file paths owned by active
    /// Pigu native/external sessions (both Rust `session_v2.metadata` and legacy TS `kv`
    /// `plugin:%:session:%`), so external sync never resurrects Pigu-owned child CLI rollouts
    /// as standalone sessions.
    pub fn list_owned_external_child_refs(&self) -> DbResult<(HashSet<String>, HashSet<String>)> {
        self.with_conn(|conn| {
            let mut active_owners = HashSet::new();
            let mut owned_ids = HashSet::new();
            let mut owned_paths = HashSet::new();

            let mut owner_stmt = conn.prepare("SELECT id, metadata FROM session_v2")?;
            let owner_rows = owner_stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            for (id, raw_meta) in owner_rows.flatten() {
                if let Some(meta_str) = raw_meta.as_deref()
                    && let Ok(meta_val) = serde_json::from_str::<Value>(meta_str)
                {
                    extract_owned_child_refs_from_session_metadata(
                        &id,
                        &meta_val,
                        &mut owned_ids,
                        &mut owned_paths,
                    );
                }
                active_owners.insert(id);
            }

            let mut stmt =
                conn.prepare("SELECT key, value FROM kv WHERE key LIKE 'plugin:%:session:%'")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for (key, raw_val) in rows.flatten() {
                let Some(idx) = key.find(":session:") else {
                    continue;
                };
                let owner_id = &key[idx + ":session:".len()..];
                if owner_id.is_empty() || !active_owners.contains(owner_id) {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(&raw_val) else {
                    continue;
                };
                extract_owned_child_refs_from_kv(&val, owner_id, &mut owned_ids, &mut owned_paths);
            }
            Ok((owned_ids, owned_paths))
        })
    }

    /// Deletes auto-synced `ses_ext_*` rows that duplicate an upstream CLI thread already owned
    /// by another active Pigu session, preserving any external row that has native Pigu messages.
    ///
    /// Returns the deleted `(session_id, directory)` pairs so callers can notify SSE subscribers.
    pub fn prune_owned_external_duplicate_sessions(
        &self,
        owned_ids: &HashSet<String>,
        owned_paths: &HashSet<String>,
    ) -> DbResult<Vec<(String, String)>> {
        if owned_ids.is_empty() && owned_paths.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn_mut(|conn| {
            let mut candidates: Vec<(String, String)> = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT id, directory, metadata
                     FROM session_v2
                     WHERE id LIKE 'ses_ext_%'",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?;

                for (id, directory, raw_meta) in rows.flatten() {
                    let meta_obj = raw_meta
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .and_then(|v| match v {
                            Value::Object(map) => Some(map),
                            _ => None,
                        });
                    let matches_id = owned_ids.contains(&id)
                        || meta_obj.as_ref().is_some_and(|map| {
                            let src = map
                                .get("source")
                                .or_else(|| map.get("externalSource"))
                                .and_then(Value::as_str)
                                .and_then(ExternalSourceApp::from_slug)
                                .or_else(|| ExternalSourceApp::from_session_id(&id));
                            let ext_id = map
                                .get("externalID")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            matches!(
                                (src, ext_id),
                                (Some(s), Some(eid))
                                    if owned_ids.contains(&external_session_id_for(s, eid))
                            )
                        });
                    let matches_path = meta_obj.as_ref().is_some_and(|map| {
                        map.get("filePath")
                            .or_else(|| map.get("externalFilePath"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_some_and(|fp| owned_paths.contains(fp))
                    });

                    if !matches_id && !matches_path {
                        continue;
                    }

                    let native_msg_count: i64 = conn.query_row(
                        "SELECT COUNT(*)
                         FROM session_message
                         WHERE session_id = ?1 AND id NOT LIKE 'msg_ext_%'",
                        params![&id],
                        |r| r.get(0),
                    )?;
                    if native_msg_count == 0 {
                        candidates.push((id, directory));
                    }
                }
            }

            if candidates.is_empty() {
                return Ok(Vec::new());
            }

            let tx = conn.unchecked_transaction()?;
            let mut pruned = Vec::with_capacity(candidates.len());
            for (id, directory) in candidates {
                let deleted = tx.execute("DELETE FROM session_v2 WHERE id = ?1", params![&id])?;
                if deleted > 0 {
                    pruned.push((id, directory));
                }
            }
            tx.commit()?;
            Ok(pruned)
        })
    }

    /// Upserts a discovered external CLI session if it is new, corrupted by `v1.2.0`,
    /// missing messages, or its transcript mtime/size changed.
    /// Returns `true` when the row was inserted or updated, `false` when skipped as unchanged.
    pub fn upsert_external_session(&self, item: &ExternalSessionUpsert) -> DbResult<bool> {
        self.with_conn_mut(|conn| {
            let existing: Option<ExistingExternalSessionRow> = conn
                .query_row(
                    "SELECT project_id, directory, title, metadata, model, time_updated
                     FROM session_v2
                     WHERE id = ?1",
                    params![item.id],
                    |row| {
                        Ok(ExistingExternalSessionRow {
                            project_id: row.get(0)?,
                            directory: row.get(1)?,
                            title: row.get(2)?,
                            metadata: row.get(3)?,
                            model: row.get(4)?,
                            time_updated: row.get(5)?,
                        })
                    },
                )
                .optional()?;

            let (existing_msg_count, has_native_msgs, existing_has_rich_parts, existing_max_time, existing_max_seq): (i64, bool, bool, i64, i64) =
                if existing.is_some() {
                    let total: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM session_message WHERE session_id = ?1",
                        params![item.id],
                        |r| r.get(0),
                    )?;
                    let native: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM session_message WHERE session_id = ?1 AND id NOT LIKE 'msg_ext_%'",
                        params![item.id],
                        |r| r.get(0),
                    )?;
                    let rich: i64 = conn.query_row(
                        "SELECT COUNT(*) FROM session_message
                         WHERE session_id = ?1
                           AND (type = 'compaction' OR instr(data, '\"type\":\"tool\"') > 0)",
                        params![item.id],
                        |r| r.get(0),
                    )?;
                    let (max_t, max_s): (i64, i64) = conn.query_row(
                        "SELECT COALESCE(MAX(time_created), 0), COALESCE(MAX(seq), 0)
                         FROM session_message WHERE session_id = ?1",
                        params![item.id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    (total, native > 0, rich > 0, max_t, max_s)
                } else {
                    (0, false, false, 0, 0)
                };

            let clean_item_dir = strip_windows_verbatim_prefix(&item.directory);
            let clean_file_path = strip_windows_verbatim_prefix(&item.file_path);

            let mut existing_meta_obj: Map<String, Value> = Map::new();
            let mut is_corrupted_v120 = false;
            let mut needs_parser_upgrade = false;
            if let Some(ref prev) = existing {
                if let Some(meta_str) = prev.metadata.as_deref()
                    && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(meta_str)
                {
                    let is_v120 = is_corrupted_v120_metadata(&map);
                    is_corrupted_v120 =
                        is_v120 || prev.title.as_deref().is_some_and(is_broken_fallback_title);

                    // Once a user explicitly reverts/detaches an imported external session inside
                    // Pigu, never resurrect reverted turns from the untouched upstream transcript.
                    if !is_corrupted_v120
                        && map.get("nativeSessionDetached").and_then(Value::as_bool) == Some(true)
                    {
                        return Ok(false);
                    }

                    let stored_pv = map
                        .get("parserVersion")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    needs_parser_upgrade = stored_pv < EXTERNAL_PARSER_VERSION;
                    let has_verbatim_dir = prev.directory.starts_with(r"\\?\")
                        || prev.directory.starts_with("//?/");
                    let same_size = map.get("syncedFileSize").and_then(Value::as_u64)
                        == Some(item.synced_file_size);
                    let same_mtime = map.get("syncedMtimeMs").and_then(Value::as_i64)
                        == Some(item.synced_mtime_ms);
                    let incoming_len = i64::try_from(item.entries.len()).unwrap_or(i64::MAX);
                    let needs_messages = !item.entries.is_empty() && existing_msg_count == 0;
                    let incoming_richer = incoming_len > existing_msg_count;
                    if !is_corrupted_v120
                        && !has_verbatim_dir
                        && !needs_parser_upgrade
                        && same_size
                        && same_mtime
                        && !needs_messages
                        && !incoming_richer
                    {
                        return Ok(false);
                    }
                    existing_meta_obj = map;
                } else {
                    is_corrupted_v120 = true;
                }
            }

            // Preserve non-fallback existing directory if the newly discovered one is a fallback dir.
            let (final_project_id, final_directory) = if let Some(ref prev) = existing
                && !prev.directory.starts_with(r"\\?\")
                && !prev.directory.starts_with("//?/")
                && !is_fallback_project_dir(&prev.directory)
                && Path::new(&prev.directory).is_dir()
                && is_fallback_project_dir(&clean_item_dir)
            {
                (prev.project_id.clone(), prev.directory.clone())
            } else {
                let pid = ensure_project_for_directory(conn, &clean_item_dir)?;
                (pid, clean_item_dir.clone())
            };

            // Preserve intentional non-fallback titles on already healthy rows; repair broken fallback titles.
            let final_title = if let Some(ref prev) = existing
                && let Some(ref prev_title) = prev.title
                && !is_corrupted_v120
                && !prev_title.trim().is_empty()
                && !is_broken_fallback_title(prev_title)
            {
                prev_title.clone()
            } else {
                item.title.clone()
            };

            let canonical_source_label = if item.source_label.trim().is_empty() {
                ExternalSourceApp::from_slug(&item.source)
                    .map_or_else(|| item.source.clone(), |s| s.source_label().to_owned())
            } else {
                item.source_label.clone()
            };

            // Build canonical TS-compatible `metadata` (stripping broken v1.2.0 keys).
            existing_meta_obj.remove("externalSource");
            existing_meta_obj.remove("externalFilePath");
            existing_meta_obj.remove("parserEngine");
            existing_meta_obj.insert("source".to_owned(), Value::String(item.source.clone()));
            existing_meta_obj.insert(
                "sourceLabel".to_owned(),
                Value::String(canonical_source_label),
            );
            existing_meta_obj.insert(
                "externalID".to_owned(),
                Value::String(item.external_id.clone()),
            );
            existing_meta_obj.insert("filePath".to_owned(), Value::String(clean_file_path));
            existing_meta_obj.insert(
                "parserVersion".to_owned(),
                Value::Number(EXTERNAL_PARSER_VERSION.into()),
            );
            existing_meta_obj.insert(
                "syncedFileSize".to_owned(),
                Value::Number(item.synced_file_size.into()),
            );
            existing_meta_obj.insert(
                "syncedMtimeMs".to_owned(),
                Value::Number(item.synced_mtime_ms.into()),
            );
            let metadata_str = serde_json::to_string(&Value::Object(existing_meta_obj))?;

            let model_ref = build_local_model_ref(&item.source, item.model.as_deref());
            let model_json = serde_json::to_string(&model_ref)?;
            let final_model_json = if let Some(ref prev) = existing
                && let Some(ref prev_model_raw) = prev.model
                && !is_corrupted_v120
                && serde_json::from_str::<ModelRef>(prev_model_raw)
                    .is_ok_and(|m| m.provider_id != "default" && m.provider_id != "native-cli")
            {
                prev_model_raw.clone()
            } else {
                model_json
            };

            let final_updated = if let Some(ref prev) = existing {
                if has_native_msgs {
                    prev.time_updated.max(item.updated_at)
                } else if is_corrupted_v120 {
                    item.updated_at
                } else {
                    prev.time_updated.max(item.updated_at)
                }
            } else {
                item.updated_at
            };

            let slug = format!("ext-{}", item.id.chars().take(24).collect::<String>());
            let version = env!("CARGO_PKG_VERSION");

            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO session_v2 (
                    id, project_id, slug, directory, title, version, metadata, agent, model,
                    time_created, time_updated, time_idle, time_viewed, idle_outcome
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'build', ?8, ?9, ?10, ?10, ?10, 'succeeded')
                 ON CONFLICT(id) DO UPDATE SET
                    project_id = excluded.project_id,
                    directory = excluded.directory,
                    title = excluded.title,
                    metadata = excluded.metadata,
                    model = excluded.model,
                    time_updated = excluded.time_updated,
                    time_idle = COALESCE(session_v2.time_idle, excluded.time_idle)",
                params![
                    item.id,
                    final_project_id,
                    slug,
                    final_directory,
                    final_title,
                    version,
                    metadata_str,
                    final_model_json,
                    item.created_at,
                    final_updated,
                ],
            )?;

            // Populate `session_message` safely without ever destroying richer existing history
            // (such as TS-imported tool calls/compactions or longer transcripts), while upgrading
            // earlier single-sentence stubs when parser v9 extracts a fuller conversation.
            if !item.entries.is_empty() {
                let incoming_len = i64::try_from(item.entries.len()).unwrap_or(i64::MAX);
                let replace_ext_messages = !has_native_msgs
                    && ((!existing_has_rich_parts && incoming_len >= existing_msg_count)
                        || (needs_parser_upgrade && incoming_len > existing_msg_count));
                if existing_msg_count == 0 {
                    insert_external_entries_in_tx(
                        &tx,
                        &item.id,
                        &item.source,
                        &model_ref,
                        &item.entries,
                        EXTERNAL_MESSAGE_SEQ_BASE,
                    )?;
                } else if replace_ext_messages {
                    tx.execute(
                        "DELETE FROM session_part WHERE session_id = ?1 AND message_id LIKE 'msg_ext_%'",
                        params![item.id],
                    )?;
                    tx.execute(
                        "DELETE FROM session_message WHERE session_id = ?1 AND id LIKE 'msg_ext_%'",
                        params![item.id],
                    )?;
                    insert_external_entries_in_tx(
                        &tx,
                        &item.id,
                        &item.source,
                        &model_ref,
                        &item.entries,
                        EXTERNAL_MESSAGE_SEQ_BASE,
                    )?;
                } else if !has_native_msgs {
                    // Existing history is richer (e.g. TS-imported tools/compactions) without Pigu
                    // native turns: append only genuinely newer transcript entries without wiping
                    // existing messages. Once a `ses_ext_*` session has native Pigu turns, Pigu
                    // owns subsequent turns directly so external sync never duplicates them.
                    let newer: Vec<ExternalTranscriptEntry> = item
                        .entries
                        .iter()
                        .filter(|e| external_entry_time(e) > existing_max_time)
                        .cloned()
                        .collect();
                    if !newer.is_empty() {
                        let base_seq = existing_max_seq.max(EXTERNAL_MESSAGE_SEQ_BASE);
                        insert_external_entries_in_tx(
                            &tx,
                            &item.id,
                            &item.source,
                            &model_ref,
                            &newer,
                            base_seq,
                        )?;
                    }
                }
            }

            tx.execute(
                "UPDATE project
                 SET time_active = MAX(COALESCE(time_active, 0), ?1)
                 WHERE id = ?2",
                params![final_updated, final_project_id],
            )?;

            tx.commit()?;
            Ok(true)
        })
    }

    /// Automatically heals any `session_v2` rows damaged by the initial `v1.2.0` external scanner:
    /// 1. Removes empty duplicate `v1.2.0` ghost rows (e.g. wrong-hash `"Pi Session"` rows with 0 messages)
    ///    not present in `valid_discovered_ids`.
    /// 2. Restores remaining corrupted rows (which still hold messages) from `legacy_db_path` when available,
    ///    otherwise repairs `metadata.source`/`sourceLabel`/`filePath`, JSON `model`, and recovers titles
    ///    from the first user message in `session_message`.
    /// 3. Cleans up orphaned `~/.pigu/projects/*` fallback projects left with zero sessions.
    pub fn repair_v120_corrupted_external_sessions(
        &self,
        valid_discovered_ids: &HashSet<String>,
        legacy_db_path: Option<&Path>,
    ) -> DbResult<ExternalRepairReport> {
        let mut report = ExternalRepairReport::default();

        // Collect all rows that still look damaged by v1.2.0 (missing `metadata.source` or `parserEngine = pigu-rust`).
        let damaged: Vec<DamagedExternalSessionRow> = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.id, s.title, s.metadata,
                        (SELECT COUNT(*) FROM session_message m WHERE m.session_id = s.id) AS msg_cnt
                 FROM session_v2 s
                 WHERE s.id LIKE 'ses_ext_%'
                   AND (
                     json_extract(s.metadata, '$.parserEngine') = 'pigu-rust'
                     OR json_extract(s.metadata, '$.source') IS NULL
                     OR (
                       json_extract(s.metadata, '$.externalSource') IS NOT NULL
                       AND json_extract(s.metadata, '$.source') IS NULL
                     )
                   )",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(DamagedExternalSessionRow {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    metadata: r.get(2)?,
                    msg_count: r.get(3)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows.flatten() {
                out.push(row);
            }
            Ok(out)
        })?;

        // Also run a one-time non-destructive restoration for any external session whose rich
        // TS-imported history (tool calls / compactions / older turns) was truncated by the
        // earlier Rust scanner before this guard was added.
        if let Some(legacy_path) = legacy_db_path.filter(|p| p.is_file()) {
            let restored = self
                .restore_truncated_external_messages_from_legacy(legacy_path)
                .unwrap_or(0);
            report.repaired_rows += restored;
        }

        if damaged.is_empty() {
            return Ok(report);
        }

        // Preload intact original rows from `opencode.db` (read-only) if present.
        let need_legacy_ids: Vec<String> = damaged
            .iter()
            .filter(|row| row.msg_count > 0 || valid_discovered_ids.contains(&row.id))
            .map(|row| row.id.clone())
            .collect();
        let legacy_rows = legacy_db_path
            .filter(|p| p.is_file() && !need_legacy_ids.is_empty())
            .map(|p| load_legacy_session_rows(p, &need_legacy_ids))
            .unwrap_or_default();

        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;

            for row in &damaged {
                let id = &row.id;
                let title_opt = &row.title;
                let raw_meta_opt = &row.metadata;
                let msg_count = row.msg_count;
                let meta_obj: Option<Map<String, Value>> = raw_meta_opt
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| v.as_object().cloned());
                let is_v120_rust = meta_obj
                    .as_ref()
                    .and_then(|m| m.get("parserEngine").and_then(Value::as_str))
                    == Some("pigu-rust");

                // 1. Delete empty ghost rows created by broken v1.2.0 scanner (e.g. wrong-hash Pi Session).
                if is_v120_rust && msg_count == 0 && !valid_discovered_ids.contains(id) {
                    tx.execute("DELETE FROM session_v2 WHERE id = ?1", params![id])?;
                    report.deleted_ghosts += 1;
                    continue;
                }

                // 2. Restore intact row from untouched legacy DB (`opencode.db`) if present.
                if let Some(orig) = legacy_rows.get(id) {
                    let project_id = ensure_project_for_directory(&tx, &orig.directory)?;
                    tx.execute(
                        "UPDATE session_v2
                         SET project_id = ?1,
                             directory = ?2,
                             path = ?3,
                             title = ?4,
                             metadata = ?5,
                             model = COALESCE(?6, model),
                             time_updated = ?7
                         WHERE id = ?8",
                        params![
                            project_id,
                            orig.directory,
                            orig.path,
                            orig.title,
                            orig.metadata,
                            orig.model,
                            orig.time_updated,
                            id,
                        ],
                    )?;
                    tx.execute(
                        "UPDATE project SET time_active = MAX(COALESCE(time_active, 0), ?1) WHERE id = ?2",
                        params![orig.time_updated, project_id],
                    )?;
                    report.repaired_rows += 1;
                    continue;
                }

                // 3. Fallback in-place repair: fix metadata keys, model JSON, and recover title from messages.
                let inferred_source = meta_obj
                    .as_ref()
                    .and_then(|m| {
                        m.get("source")
                            .or_else(|| m.get("externalSource"))
                            .and_then(Value::as_str)
                    })
                    .and_then(ExternalSourceApp::from_slug)
                    .or_else(|| ExternalSourceApp::from_session_id(id));

                if let Some(src) = inferred_source {
                    let mut next_meta = meta_obj.unwrap_or_default();
                    let prev_file_path = next_meta
                        .get("filePath")
                        .or_else(|| next_meta.get("externalFilePath"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    next_meta.remove("externalSource");
                    next_meta.remove("externalFilePath");
                    next_meta.remove("parserEngine");
                    next_meta.insert("source".to_owned(), Value::String(src.as_str().to_owned()));
                    next_meta.insert(
                        "sourceLabel".to_owned(),
                        Value::String(src.source_label().to_owned()),
                    );
                    if let Some(fp) = prev_file_path {
                        next_meta.insert("filePath".to_owned(), Value::String(fp));
                    }
                    next_meta.insert(
                        "parserVersion".to_owned(),
                        Value::Number(EXTERNAL_PARSER_VERSION.into()),
                    );
                    let meta_str = serde_json::to_string(&Value::Object(next_meta))?;

                    let repaired_title = if title_opt
                        .as_deref()
                        .is_none_or(|t| t.trim().is_empty() || is_broken_fallback_title(t))
                    {
                        recover_title_from_first_user_message(&tx, id)
                            .or_else(|| title_opt.clone())
                    } else {
                        title_opt.clone()
                    };

                    let model_json = serde_json::to_string(&build_local_model_ref(src.as_str(), None))?;
                    tx.execute(
                        "UPDATE session_v2
                         SET title = ?1,
                             metadata = ?2,
                             model = CASE
                               WHEN model IS NULL OR model = '' OR substr(trim(model), 1, 1) != '{' THEN ?3
                               ELSE model
                             END
                         WHERE id = ?4",
                        params![repaired_title, meta_str, model_json, id],
                    )?;
                    report.repaired_rows += 1;
                }
            }

            // 4. Clean up orphaned fallback `~/.pigu/projects/*` entries left empty after ghost removal / restore.
            let orphan_projects: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT p.id FROM project p
                     WHERE (p.worktree LIKE '%/.pigu/projects/%' OR p.worktree LIKE '%\\.pigu\\projects\\%')
                       AND NOT EXISTS (SELECT 1 FROM session_v2 s WHERE s.project_id = p.id)",
                )?;
                stmt.query_map([], |r| r.get::<_, String>(0))?
                    .flatten()
                    .collect()
            };
            for pid in orphan_projects {
                tx.execute("DELETE FROM project WHERE id = ?1", params![pid])?;
                report.cleaned_projects += 1;
            }

            tx.commit()?;
            Ok(report)
        })
    }
    /// Restores full external session message history from `legacy_db_path` (read-only) for any
    /// `ses_ext_*` session whose `pigu.db` copy has fewer external messages than the untouched
    /// legacy DB (e.g. truncated by the earlier Rust scanner), while preserving any newer native
    /// messages or newer external turns appended after the legacy snapshot.
    fn restore_truncated_external_messages_from_legacy(
        &self,
        legacy_db_path: &Path,
    ) -> DbResult<usize> {
        const RESTORE_META_KEY: &str = "external_history_restored_v1";

        let already_done: bool = self.with_conn(|conn| {
            conn.query_row(
                "SELECT 1 FROM pigu_meta WHERE key = ?1 LIMIT 1",
                params![RESTORE_META_KEY],
                |_| Ok(true),
            )
            .optional()
            .map(|o| o.unwrap_or(false))
            .map_err(DbError::from)
        })?;
        if already_done {
            return Ok(0);
        }

        let Ok(legacy_conn) = Connection::open_with_flags(
            legacy_db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            return Ok(0);
        };

        // Map `session_id -> (ext_msg_count, max_time_created)` in legacy DB.
        let mut legacy_counts: HashMap<String, (i64, i64)> = HashMap::new();
        if let Ok(mut stmt) = legacy_conn.prepare(
            "SELECT session_id, COUNT(*), COALESCE(MAX(time_created), 0)
             FROM session_message
             WHERE session_id LIKE 'ses_ext_%'
             GROUP BY session_id",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) {
            for (sid, cnt, max_t) in rows.flatten() {
                legacy_counts.insert(sid, (cnt, max_t));
            }
        }
        if legacy_counts.is_empty() {
            return Ok(0);
        }

        // Find sessions in `pigu.db` that currently have strictly fewer `msg_ext_%` messages than legacy.
        let to_restore: Vec<(String, i64)> = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.id,
                        (SELECT COUNT(*) FROM session_message m WHERE m.session_id = s.id AND m.id LIKE 'msg_ext_%')
                 FROM session_v2 s
                 WHERE s.id LIKE 'ses_ext_%'",
            )?;
            let mut out = Vec::new();
            for (sid, cur_ext_cnt) in stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                .flatten()
            {
                if let Some(&(leg_cnt, leg_max_t)) = legacy_counts.get(&sid)
                    && leg_cnt > cur_ext_cnt
                {
                    out.push((sid, leg_max_t));
                }
            }
            Ok(out)
        })?;

        let mut restored_sessions = 0_usize;
        if to_restore.is_empty() {
            self.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO pigu_meta (key, value, updated_at) VALUES (?1, '0', ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![RESTORE_META_KEY, now_millis()],
                )?;
                Ok(())
            })?;
            return Ok(0);
        }

        let mut legacy_msg_stmt = legacy_conn.prepare(
            "SELECT id, type, seq, time_created, time_updated, data
             FROM session_message
             WHERE session_id = ?1
             ORDER BY seq ASC",
        )?;

        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            for (sid, leg_max_t) in &to_restore {
                let legacy_msgs: Vec<(String, String, i64, i64, i64, String)> = legacy_msg_stmt
                    .query_map(params![sid], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    })?
                    .flatten()
                    .collect();
                if legacy_msgs.is_empty() {
                    continue;
                }

                // Keep any native messages AND any newer external messages added strictly after legacy snapshot.
                let preserved: Vec<(String, String, i64, i64, String)> = {
                    let mut p_stmt = tx.prepare(
                        "SELECT id, type, time_created, time_updated, data
                         FROM session_message
                         WHERE session_id = ?1
                           AND (id NOT LIKE 'msg_ext_%' OR time_created > ?2)
                         ORDER BY seq ASC",
                    )?;
                    let rows: Vec<_> = p_stmt
                        .query_map(params![sid, leg_max_t], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                        })?
                        .flatten()
                        .collect();
                    rows
                };

                tx.execute("DELETE FROM session_part WHERE session_id = ?1", params![sid])?;
                tx.execute(
                    "DELETE FROM session_message WHERE session_id = ?1",
                    params![sid],
                )?;

                let mut max_seq = 0_i64;
                let mut seen_ids = HashSet::with_capacity(legacy_msgs.len() + preserved.len());
                for (mid, mtype, seq, tc, tu, data) in legacy_msgs {
                    max_seq = max_seq.max(seq);
                    seen_ids.insert(mid.clone());
                    tx.execute(
                        "INSERT OR IGNORE INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![mid, sid, mtype, seq, tc, tu, data],
                    )?;
                }
                for (mid, mtype, tc, tu, data) in preserved {
                    if seen_ids.contains(&mid) {
                        continue;
                    }
                    max_seq += 1;
                    tx.execute(
                        "INSERT OR IGNORE INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![mid, sid, mtype, max_seq, tc, tu, data],
                    )?;
                }
                restored_sessions += 1;
            }
            tx.execute(
                "INSERT INTO pigu_meta (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![RESTORE_META_KEY, restored_sessions.to_string(), now_millis()],
            )?;
            tx.commit()?;
            Ok(())
        })?;

        Ok(restored_sessions)
    }

    /// Cleans any Windows verbatim `\\?\` or `//?/` prefixes stored in `project`, `worktree`, and
    /// `session_v2` by earlier builds, merging duplicate project rows cleanly.
    pub fn repair_windows_verbatim_paths(&self) -> DbResult<usize> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let mut repaired = 0_usize;

            let dirty_sessions: Vec<(String, String, Option<String>)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, directory, metadata
                     FROM session_v2
                     WHERE directory LIKE '\\\\?\\%'
                        OR directory LIKE '//?/%'
                        OR metadata LIKE '%\\\\\\\\?\\\\%'
                        OR metadata LIKE '%//?/%'",
                )?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .flatten()
                    .collect()
            };

            for (sid, dir, meta_opt) in dirty_sessions {
                let clean_dir = strip_windows_verbatim_prefix(&dir);
                let mut next_meta = meta_opt.clone();
                if let Some(raw_meta) = meta_opt.as_deref()
                    && let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(raw_meta)
                    && let Some(fp) = obj.get("filePath").and_then(Value::as_str)
                {
                    let clean_fp = strip_windows_verbatim_prefix(fp);
                    if clean_fp != fp {
                        obj.insert("filePath".to_owned(), Value::String(clean_fp));
                        if let Ok(s) = serde_json::to_string(&Value::Object(obj)) {
                            next_meta = Some(s);
                        }
                    }
                }
                if clean_dir != dir || next_meta != meta_opt {
                    let pid = ensure_project_for_directory(&tx, &clean_dir)?;
                    tx.execute(
                        "UPDATE session_v2 SET project_id = ?1, directory = ?2, metadata = ?3 WHERE id = ?4",
                        params![pid, clean_dir, next_meta, sid],
                    )?;
                    repaired += 1;
                }
            }

            let dirty_projects: Vec<(String, String, i64)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, worktree, time_active
                     FROM project
                     WHERE worktree LIKE '\\\\?\\%' OR worktree LIKE '//?/%'",
                )?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .flatten()
                    .collect()
            };

            for (old_pid, worktree, time_active) in dirty_projects {
                let clean_wt = strip_windows_verbatim_prefix(&worktree);
                if clean_wt == worktree {
                    continue;
                }
                let new_pid = ensure_project_for_directory(&tx, &clean_wt)?;
                if new_pid == old_pid {
                    tx.execute(
                        "UPDATE project SET worktree = ?1 WHERE id = ?2",
                        params![clean_wt, old_pid],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE session_v2 SET project_id = ?1, directory = CASE WHEN directory = ?2 THEN ?3 ELSE directory END WHERE project_id = ?4",
                        params![new_pid, worktree, clean_wt, old_pid],
                    )?;
                    tx.execute(
                        "UPDATE OR IGNORE worktree SET project_id = ?1 WHERE project_id = ?2",
                        params![new_pid, old_pid],
                    )?;
                    tx.execute(
                        "UPDATE OR IGNORE permission SET project_id = ?1 WHERE project_id = ?2",
                        params![new_pid, old_pid],
                    )?;
                    tx.execute(
                        "UPDATE project SET time_active = MAX(COALESCE(time_active, 0), ?1) WHERE id = ?2",
                        params![time_active, new_pid],
                    )?;
                    tx.execute("DELETE FROM project WHERE id = ?1", params![old_pid])?;
                }
                repaired += 1;
            }

            tx.commit()?;
            Ok(repaired)
        })
    }

    /// Reads lightweight external session metadata and message count for on-demand refresh checks.
    pub fn get_external_session_refresh_target(
        &self,
        session_id: &str,
    ) -> DbResult<Option<ExternalRefreshTarget>> {
        if !session_id.starts_with("ses_ext_") {
            return Ok(None);
        }
        self.with_conn(|conn| {
            let row: Option<(String, Option<String>, Option<String>, i64)> = conn
                .query_row(
                    "SELECT s.directory, s.title, s.metadata,
                            (SELECT COUNT(*) FROM session_message m WHERE m.session_id = s.id)
                     FROM session_v2 s
                     WHERE s.id = ?1",
                    params![session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((directory, title, meta_opt, message_count)) = row else {
                return Ok(None);
            };
            let meta_map = meta_opt
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.as_object().cloned());
            let source = meta_map
                .as_ref()
                .and_then(|m| {
                    m.get("source")
                        .or_else(|| m.get("externalSource"))
                        .and_then(Value::as_str)
                })
                .and_then(ExternalSourceApp::from_slug)
                .or_else(|| ExternalSourceApp::from_session_id(session_id));
            let Some(source) = source else {
                return Ok(None);
            };
            let external_id = meta_map
                .as_ref()
                .and_then(|m| m.get("externalID").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let Some(external_id) = external_id else {
                return Ok(None);
            };
            let file_path = meta_map
                .as_ref()
                .and_then(|m| {
                    m.get("filePath")
                        .or_else(|| m.get("externalFilePath"))
                        .and_then(Value::as_str)
                })
                .map(strip_windows_verbatim_prefix)
                .unwrap_or_default();
            let synced_file_size = meta_map
                .as_ref()
                .and_then(|m| m.get("syncedFileSize").and_then(Value::as_u64))
                .unwrap_or(0);
            let synced_mtime_ms = meta_map
                .as_ref()
                .and_then(|m| m.get("syncedMtimeMs").and_then(Value::as_i64))
                .unwrap_or(0);
            let parser_version = meta_map
                .as_ref()
                .and_then(|m| m.get("parserVersion").and_then(Value::as_i64))
                .unwrap_or(0);
            let native_detached = meta_map
                .as_ref()
                .and_then(|m| m.get("nativeSessionDetached").and_then(Value::as_bool))
                == Some(true);

            Ok(Some(ExternalRefreshTarget {
                source,
                external_id,
                file_path,
                directory: strip_windows_verbatim_prefix(&directory),
                title,
                synced_file_size,
                synced_mtime_ms,
                parser_version,
                message_count,
                native_detached,
            }))
        })
    }
}

fn external_entry_time(entry: &ExternalTranscriptEntry) -> i64 {
    match entry {
        ExternalTranscriptEntry::User { time, .. }
        | ExternalTranscriptEntry::Assistant { time, .. }
        | ExternalTranscriptEntry::Compaction { time, .. } => *time,
    }
}

struct ExistingExternalSessionRow {
    project_id: String,
    directory: String,
    title: Option<String>,
    metadata: Option<String>,
    model: Option<String>,
    time_updated: i64,
}

struct DamagedExternalSessionRow {
    id: String,
    title: Option<String>,
    metadata: Option<String>,
    msg_count: i64,
}

struct LegacySessionBackupRow {
    directory: String,
    path: Option<String>,
    title: Option<String>,
    metadata: String,
    model: Option<String>,
    time_updated: i64,
}

fn load_legacy_session_rows(
    legacy_db_path: &Path,
    ids: &[String],
) -> HashMap<String, LegacySessionBackupRow> {
    let Ok(conn) = Connection::open_with_flags(
        legacy_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT directory, path, title, metadata, model, time_updated
         FROM session_v2
         WHERE id = ?1",
    ) else {
        return out;
    };
    for id in ids {
        let row = stmt
            .query_row(params![id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .optional()
            .ok()
            .flatten();
        if let Some((directory, path, title, Some(metadata), model, time_updated)) = row
            && serde_json::from_str::<Value>(&metadata)
                .ok()
                .and_then(|v| v.get("source").and_then(Value::as_str).map(str::to_owned))
                .is_some()
        {
            out.insert(
                id.clone(),
                LegacySessionBackupRow {
                    directory,
                    path,
                    title,
                    metadata,
                    model,
                    time_updated,
                },
            );
        }
    }
    out
}

fn recover_title_from_first_user_message(conn: &Connection, session_id: &str) -> Option<String> {
    let raw: String = conn
        .query_row(
            "SELECT data FROM session_message
             WHERE session_id = ?1 AND type = 'user'
             ORDER BY seq ASC
             LIMIT 1",
            params![session_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()?;
    let val = serde_json::from_str::<Value>(&raw).ok()?;
    let text = val.get("text").and_then(Value::as_str)?;
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('<') && !l.starts_with("```"))?;
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = collapsed.chars().take(64).collect();
    (!title.is_empty()).then_some(title)
}

fn build_local_model_ref(source: &str, detected_model: Option<&str>) -> ModelRef {
    let clean = detected_model
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "<synthetic>");
    let model_id = match clean {
        Some(m) if m.starts_with(&format!("{source}/")) => m.to_owned(),
        Some(m) => format!("{source}/{m}"),
        None => source.to_owned(),
    };
    ModelRef {
        provider_id: "local".to_owned(),
        id: model_id,
        variant: None,
    }
}

fn is_corrupted_v120_metadata(map: &Map<String, Value>) -> bool {
    map.get("parserEngine").and_then(Value::as_str) == Some("pigu-rust")
        || map
            .get("source")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
}

fn is_broken_fallback_title(title: &str) -> bool {
    matches!(
        title.trim(),
        "Pi Session"
            | "Antigravity Session"
            | "Codex Session"
            | "Claude Code Session"
            | "Claude Session"
            | "DSH Session"
            | "OpenCode Session"
            | "Cursor Session"
            | "Grok Session"
            | "WorkBuddy Session"
    )
}

fn is_fallback_project_dir(dir: &str) -> bool {
    let norm = dir.replace('\\', "/").to_ascii_lowercase();
    norm.contains("/.pigu/projects/")
}

fn make_external_message_id(session_id: &str, seq: i64) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{session_id}:{seq}").as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("msg_ext_{digest}_{seq}")
}

fn insert_external_entries_in_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
    source: &str,
    default_model: &ModelRef,
    entries: &[ExternalTranscriptEntry],
    seq_base: i64,
) -> DbResult<()> {
    for (idx, entry) in entries.iter().enumerate() {
        let seq = seq_base + i64::try_from(idx).unwrap_or(0) + 1;
        let msg_id = make_external_message_id(session_id, seq);
        let msg = match entry {
            ExternalTranscriptEntry::User { text, time } => SessionMessage::User {
                id: msg_id.clone(),
                session_id: session_id.to_owned(),
                text: text.clone(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: *time },
            },
            ExternalTranscriptEntry::Assistant {
                text,
                thinking,
                tools,
                model,
                time,
            } => {
                let mut content = Vec::new();
                if let Some(th) = thinking.as_ref().filter(|s| !s.trim().is_empty()) {
                    content.push(AssistantContent::Reasoning {
                        text: th.clone(),
                        native: None,
                        time: Some(pigu_schema::session::ReasoningTime {
                            created: *time,
                            completed: Some(*time),
                        }),
                        created: Some(*time),
                        completed: Some(*time),
                    });
                }
                if let Some(txt) = text.as_ref().filter(|s| !s.trim().is_empty()) {
                    content.push(AssistantContent::Text {
                        text: txt.clone(),
                        native: None,
                        created: Some(*time),
                        completed: Some(*time),
                    });
                }
                for tool in tools {
                    let state = if tool.is_error {
                        ToolCallState::Error {
                            input: tool.input.clone(),
                            error: SessionError {
                                error_type: "tool_error".to_owned(),
                                message: if tool.output.trim().is_empty() {
                                    "Tool execution failed".to_owned()
                                } else {
                                    tool.output.clone()
                                },
                                status: None,
                                response: None,
                                retry_after_ms: None,
                            },
                            content: (!tool.output.trim().is_empty()).then(|| {
                                vec![ToolOutputContent::Text {
                                    text: tool.output.clone(),
                                }]
                            }),
                            metadata: None,
                            started: None,
                            completed: None,
                        }
                    } else {
                        ToolCallState::Completed {
                            input: tool.input.clone(),
                            content: vec![ToolOutputContent::Text {
                                text: if tool.output.trim().is_empty() {
                                    "Done".to_owned()
                                } else {
                                    tool.output.clone()
                                },
                            }],
                            metadata: None,
                            started: None,
                            completed: None,
                        }
                    };
                    content.push(AssistantContent::Tool {
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                        executed: Some(true),
                        native: None,
                        state,
                        time: Some(ToolTime {
                            created: tool.time,
                            ran: Some(tool.time),
                            completed: Some(tool.time),
                        }),
                    });
                }
                if content.is_empty() {
                    continue;
                }
                let item_model = model.as_deref().map_or_else(
                    || default_model.clone(),
                    |m| build_local_model_ref(source, Some(m)),
                );
                let finish =
                    if !tools.is_empty() && text.as_ref().is_none_or(|t| t.trim().is_empty()) {
                        "tool-calls"
                    } else {
                        "stop"
                    };
                SessionMessage::Assistant {
                    id: msg_id.clone(),
                    session_id: session_id.to_owned(),
                    agent: "build".to_owned(),
                    model: item_model,
                    content,
                    snapshot: None,
                    finish: Some(finish.to_owned()),
                    raw_finish: None,
                    native: None,
                    error: None,
                    retry: None,
                    metadata: None,
                    cost: 0.0,
                    tokens: TokenUsage::default(),
                    time: AssistantTime {
                        created: *time,
                        streamed: Some(*time),
                        completed: Some(*time),
                    },
                }
            }
            ExternalTranscriptEntry::Compaction {
                reason,
                summary,
                time,
            } => SessionMessage::Compaction {
                id: msg_id.clone(),
                session_id: session_id.to_owned(),
                status: "completed".to_owned(),
                reason: if reason.trim().is_empty() {
                    "auto".to_owned()
                } else {
                    reason.clone()
                },
                summary: summary.clone(),
                model: Some(default_model.clone()),
                native: None,
                error: None,
                cost: None,
                tokens: None,
                metadata: None,
                time: CreatedTime { created: *time },
            },
        };

        let data_json = serde_json::to_string(&msg)?;
        tx.execute(
            "INSERT OR IGNORE INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
            params![
                msg.id(),
                session_id,
                msg.message_type(),
                seq,
                msg.created_at(),
                data_json,
            ],
        )?;

        if let SessionMessage::Assistant { content, time, .. } = &msg {
            for (ordinal_idx, part) in content.iter().enumerate() {
                let ordinal = i64::try_from(ordinal_idx).unwrap_or(0);
                let (part_type, call_id) = match part {
                    AssistantContent::Text { .. } => ("text", None),
                    AssistantContent::Reasoning { .. } => ("reasoning", None),
                    AssistantContent::Tool { id, .. } => ("tool", Some(id.as_str())),
                };
                let part_json = serde_json::to_string(part)?;
                tx.execute(
                    "INSERT OR IGNORE INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
                    params![msg_id, session_id, ordinal, part_type, call_id, time.created, part_json],
                )?;
            }
        }
    }
    Ok(())
}

fn external_session_id_for(source: ExternalSourceApp, external_id: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{}:{external_id}", source.as_str()).as_bytes());
    format!(
        "ses_ext_{}_{}",
        source.as_str(),
        hex::encode(hasher.finalize())
    )
}

/// Computes deterministic `ses_ext_*` IDs corresponding to an upstream CLI `native_session_id`
/// owned by `owner_id`, excluding `owner_id` itself and its own imported `externalID`.
#[must_use]
pub fn owned_external_ids_for_native_session(
    owner_id: &str,
    own_external_id: Option<&str>,
    source: Option<ExternalSourceApp>,
    native_session_id: &str,
) -> HashSet<String> {
    let mut out = HashSet::new();
    let trimmed = native_session_id.trim();
    if trimmed.is_empty() {
        return out;
    }
    if owner_id.starts_with("ses_ext_") && own_external_id == Some(trimmed) {
        return out;
    }
    if let Some(src) = source {
        let eid = external_session_id_for(src, trimmed);
        if eid != owner_id {
            out.insert(eid);
        }
        return out;
    }
    for &src in ExternalSourceApp::all() {
        let eid = external_session_id_for(src, trimmed);
        if eid != owner_id {
            out.insert(eid);
        }
    }
    out
}

/// Appends `(source, session_id)` to `metadata.ownedNativeSessions` without duplicates so
/// retired or cross-engine upstream CLI threads stay owned by their parent Pigu session.
pub fn record_owned_native_session(
    meta_obj: &mut Map<String, Value>,
    source: Option<ExternalSourceApp>,
    session_id: &str,
) {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let src_slug = source.map(ExternalSourceApp::as_str);
    let entry = meta_obj
        .entry("ownedNativeSessions".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !entry.is_array() {
        *entry = Value::Array(Vec::new());
    }
    let Some(items) = entry.as_array_mut() else {
        return;
    };

    for existing in items.iter_mut() {
        let Some(obj) = existing.as_object_mut() else {
            continue;
        };
        let same_id = obj.get("sessionId").and_then(Value::as_str).map(str::trim) == Some(trimmed);
        if !same_id {
            continue;
        }
        let existing_src = obj
            .get("source")
            .and_then(Value::as_str)
            .and_then(ExternalSourceApp::from_slug)
            .map(ExternalSourceApp::as_str);
        if existing_src == src_slug {
            return;
        }
        if existing_src.is_none()
            && let Some(slug) = src_slug
        {
            obj.insert("source".to_owned(), Value::String(slug.to_owned()));
            return;
        }
    }

    let mut rec = Map::new();
    if let Some(slug) = src_slug {
        rec.insert("source".to_owned(), Value::String(slug.to_owned()));
    }
    rec.insert("sessionId".to_owned(), Value::String(trimmed.to_owned()));
    items.push(Value::Object(rec));
}

fn extract_owned_child_refs_from_session_metadata(
    owner_id: &str,
    meta: &Value,
    owned_ids: &mut HashSet<String>,
    owned_paths: &mut HashSet<String>,
) {
    let Some(obj) = meta.as_object() else {
        return;
    };
    let is_external_owner = owner_id.starts_with("ses_ext_");
    let own_external_id = is_external_owner
        .then(|| {
            obj.get("externalID")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .flatten();
    let own_file_path = is_external_owner
        .then(|| {
            obj.get("filePath")
                .or_else(|| obj.get("externalFilePath"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .flatten();

    if let Some(nsid) = obj
        .get("nativeSessionID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let explicit_source = obj
            .get("nativeSessionSource")
            .and_then(Value::as_str)
            .and_then(ExternalSourceApp::from_slug);
        owned_ids.extend(owned_external_ids_for_native_session(
            owner_id,
            own_external_id,
            explicit_source,
            nsid,
        ));
    }

    if let Some(items) = obj.get("ownedNativeSessions").and_then(Value::as_array) {
        for item in items {
            let Some(rec) = item.as_object() else {
                continue;
            };
            let src = rec
                .get("source")
                .and_then(Value::as_str)
                .and_then(ExternalSourceApp::from_slug);
            let child_id = rec
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut skipped_self = false;
            if let Some(cid) = child_id {
                if is_external_owner && own_external_id == Some(cid) {
                    skipped_self = true;
                } else {
                    let ids =
                        owned_external_ids_for_native_session(owner_id, own_external_id, src, cid);
                    if ids.is_empty() {
                        skipped_self = true;
                    } else {
                        owned_ids.extend(ids);
                    }
                }
            }
            if !skipped_self
                && let Some(fp) = rec
                    .get("filePath")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && own_file_path != Some(fp)
            {
                owned_paths.insert(fp.to_owned());
            }
        }
    }
}

fn extract_owned_child_refs_from_kv(
    val: &Value,
    owner_id: &str,
    owned_ids: &mut HashSet<String>,
    owned_paths: &mut HashSet<String>,
) {
    let mut push = |source_slug: &str, child_id: Option<&str>, child_path: Option<&str>| {
        let ext_id = child_id.and_then(|cid| {
            let src = ExternalSourceApp::from_slug(source_slug)?;
            Some(external_session_id_for(src, cid))
        });
        if let Some(ref eid) = ext_id
            && eid != owner_id
        {
            owned_ids.insert(eid.clone());
        }
        if let Some(fp) = child_path.map(str::trim).filter(|s| !s.is_empty())
            && ext_id.as_deref() != Some(owner_id)
        {
            owned_paths.insert(fp.to_owned());
        }
    };

    push(
        "claude",
        val.get("claudeSessionId").and_then(Value::as_str),
        val.get("claudeFilePath").and_then(Value::as_str),
    );
    push(
        "codex",
        val.get("codexSessionId").and_then(Value::as_str),
        val.get("codexFilePath").and_then(Value::as_str),
    );
    if let Some(retired) = val.get("retiredChildSessions").and_then(Value::as_array) {
        for item in retired {
            if let Some(src) = item.get("source").and_then(Value::as_str) {
                push(
                    src,
                    item.get("sessionId").and_then(Value::as_str),
                    item.get("filePath").and_then(Value::as_str),
                );
            }
        }
    }
    if let Some(engines) = val.get("engines").and_then(Value::as_object) {
        for (src, rec) in engines {
            push(
                src,
                rec.get("sessionId").and_then(Value::as_str),
                rec.get("filePath").and_then(Value::as_str),
            );
        }
    }
}

pub(crate) fn ensure_project_for_directory(conn: &Connection, directory: &str) -> DbResult<String> {
    let clean_dir = strip_windows_verbatim_prefix(directory);
    let directory = clean_dir.as_str();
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
    fn external_session_upsert_skips_unchanged_and_writes_canonical_metadata_and_messages() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let item = ExternalSessionUpsert {
            id: "ses_ext_pi_abc".into(),
            source: "pi".into(),
            source_label: "Pi".into(),
            external_id: "--Users-al-pipe-net--/2026-12-20_abc.jsonl".into(),
            directory: dir.path().display().to_string(),
            title: "Build rust backend".into(),
            model: Some("claude-sonnet-4".into()),
            created_at: 1000,
            updated_at: 2000,
            synced_file_size: 4096,
            synced_mtime_ms: 2000,
            file_path: "/tmp/rollout.jsonl".into(),
            entries: vec![
                ExternalTranscriptEntry::User {
                    text: "Build rust backend".into(),
                    time: 1000,
                },
                ExternalTranscriptEntry::Assistant {
                    text: Some("Working on it!".into()),
                    thinking: None,
                    tools: Vec::new(),
                    model: Some("claude-sonnet-4".into()),
                    time: 1500,
                },
            ],
        };

        assert!(db.upsert_external_session(&item).unwrap());
        assert!(!db.upsert_external_session(&item).unwrap());

        let info = db.get_session("ses_ext_pi_abc").unwrap().unwrap();
        assert_eq!(info.title.as_deref(), Some("Build rust backend"));
        let meta = info.metadata.unwrap();
        assert_eq!(meta["source"], "pi");
        assert_eq!(meta["sourceLabel"], "Pi");
        assert_eq!(meta["filePath"], "/tmp/rollout.jsonl");
        assert!(meta.get("externalSource").is_none());
        let model = info.model.unwrap();
        assert_eq!(model.provider_id, "local");
        assert_eq!(model.id, "pi/claude-sonnet-4");

        let (msgs, _) = db.list_messages("ses_ext_pi_abc", 20, 0, false).unwrap();
        assert_eq!(msgs.len(), 2);

        let mut updated = item;
        updated.synced_file_size = 8192;
        updated.updated_at = 3000;
        assert!(db.upsert_external_session(&updated).unwrap());
    }

    #[test]
    fn repair_v120_removes_empty_pi_ghosts_and_heals_corrupted_rows() {
        let dir = TempDir::new().unwrap();
        let legacy_path = dir.path().join("opencode.db");
        let pigu_path = dir.path().join("pigu.db");

        // Build legacy opencode.db with intact AGY session.
        {
            let legacy = PiguDb::open(&OpenOptions::fresh(legacy_path.clone())).unwrap();
            let intact = ExternalSessionUpsert {
                id: "ses_ext_agy_old1".into(),
                source: "agy".into(),
                source_label: "AGY".into(),
                external_id: "conv-old1".into(),
                directory: dir.path().display().to_string(),
                title: "Original Intact AGY Title".into(),
                model: None,
                created_at: 1000,
                updated_at: 2000,
                synced_file_size: 100,
                synced_mtime_ms: 2000,
                file_path: "/tmp/old.jsonl".into(),
                entries: vec![ExternalTranscriptEntry::User {
                    text: "Original Intact AGY Title".into(),
                    time: 1000,
                }],
            };
            legacy.upsert_external_session(&intact).unwrap();
        }

        // Open pigu.db migrated from legacy, then simulate v1.2.0 damage:
        // 1) Corrupted existing AGY row (overwritten with "Antigravity Session" & externalSource)
        // 2) Duplicate empty v1.2.0 Pi ghost row ("Pi Session" with 0 messages)
        let db = PiguDb::open(&OpenOptions::with_legacy_migration(
            pigu_path,
            Some(legacy_path.clone()),
        ))
        .unwrap();

        let fallback_dir = dir.path().join(".pigu/projects/历史会话");
        std::fs::create_dir_all(&fallback_dir).unwrap();
        let fallback_str = fallback_dir.display().to_string();

        db.with_conn(|conn| {
            let fb_pid = ensure_project_for_directory(conn, &fallback_str)?;
            let broken_agy_meta = serde_json::json!({
                "externalSource": "agy",
                "externalID": "conv-old1",
                "externalFilePath": "/tmp/old.jsonl",
                "parserEngine": "pigu-rust"
            })
            .to_string();
            conn.execute(
                "UPDATE session_v2 SET project_id = ?1, directory = ?2, title = 'Antigravity Session', metadata = ?3 WHERE id = 'ses_ext_agy_old1'",
                params![fb_pid, fallback_str, broken_agy_meta],
            )?;

            let broken_pi_meta = serde_json::json!({
                "externalSource": "pi",
                "externalID": "2026-12-20_ghost",
                "externalFilePath": "/tmp/ghost.jsonl",
                "parserEngine": "pigu-rust"
            })
            .to_string();
            conn.execute(
                "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, metadata, time_created, time_updated)
                 VALUES ('ses_ext_pi_ghost', ?1, 'ext-ghost', ?2, 'Pi Session', '1.2.0', ?3, 1000, 2000)",
                params![fb_pid, fallback_str, broken_pi_meta],
            )?;
            Ok(())
        })
        .unwrap();

        let report = db
            .repair_v120_corrupted_external_sessions(&HashSet::new(), Some(&legacy_path))
            .unwrap();
        assert_eq!(report.deleted_ghosts, 1);
        assert_eq!(report.repaired_rows, 1);
        assert_eq!(report.cleaned_projects, 1);

        // Ghost Pi row is gone.
        assert!(db.get_session("ses_ext_pi_ghost").unwrap().is_none());

        // AGY row is completely restored to original title, directory, and metadata.source!
        let restored = db.get_session("ses_ext_agy_old1").unwrap().unwrap();
        assert_eq!(restored.title.as_deref(), Some("Original Intact AGY Title"));
        assert_eq!(
            restored.location.directory,
            dir.path().display().to_string()
        );
        assert_eq!(restored.metadata.unwrap()["source"], "agy");
    }

    #[test]
    fn repair_windows_verbatim_paths_cleans_and_merges_duplicate_projects() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let clean_dir = r"C:\Users\alice\repo";
        let dirty_dir = r"\\?\C:\Users\alice\repo";

        db.with_conn(|conn| {
            let clean_pid = ensure_project_for_directory(conn, clean_dir)?;
            let mut hasher = Sha1::new();
            hasher.update(dirty_dir.as_bytes());
            let dirty_pid = hex::encode(hasher.finalize());
            conn.execute(
                "INSERT INTO project (id, worktree, vcs, time_created, time_updated, time_active, sandboxes)
                 VALUES (?1, ?2, 'git', 1000, 1000, 5000, '[]')",
                params![dirty_pid, dirty_dir],
            )?;
            let dirty_meta = serde_json::json!({
                "source": "codex",
                "filePath": r"\\?\C:\Users\alice\.codex\sessions\rollout.jsonl",
                "parserVersion": 8
            })
            .to_string();
            conn.execute(
                "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, metadata, time_created, time_updated)
                 VALUES ('ses_ext_codex_win1', ?1, 'ext-win1', ?2, 'Win session', '1.2.6', ?3, 1000, 5000)",
                params![dirty_pid, dirty_dir, dirty_meta],
            )?;
            assert_ne!(clean_pid, dirty_pid);
            Ok(())
        })
        .unwrap();

        let repaired = db.repair_windows_verbatim_paths().unwrap();
        assert!(repaired >= 2);

        let projects = db.list_projects(false).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].canonical, clean_dir);

        let session = db.get_session("ses_ext_codex_win1").unwrap().unwrap();
        assert_eq!(session.location.directory, clean_dir);
        assert_eq!(session.project_id, projects[0].id);
        assert_eq!(
            session.metadata.unwrap()["filePath"],
            r"C:\Users\alice\.codex\sessions\rollout.jsonl"
        );
    }

    #[test]
    fn parser_v9_upgrades_existing_single_sentence_stub_with_full_history() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let stub = ExternalSessionUpsert {
            id: "ses_ext_codex_stub1".into(),
            source: "codex".into(),
            source_label: "Codex".into(),
            external_id: "thread-stub1".into(),
            directory: dir.path().display().to_string(),
            title: "Explain auth".into(),
            model: Some("gpt-5".into()),
            created_at: 1000,
            updated_at: 2000,
            synced_file_size: 4096,
            synced_mtime_ms: 2000,
            file_path: "/tmp/rollout.jsonl.zst".into(),
            entries: vec![ExternalTranscriptEntry::User {
                text: "Explain auth".into(),
                time: 1000,
            }],
        };
        assert!(db.upsert_external_session(&stub).unwrap());

        // Simulate older parserVersion = 8 stored in DB for this 1-sentence stub.
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE session_v2 SET metadata = json_set(metadata, '$.parserVersion', 8) WHERE id = 'ses_ext_codex_stub1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let full = ExternalSessionUpsert {
            entries: vec![
                ExternalTranscriptEntry::User {
                    text: "Explain auth".into(),
                    time: 1000,
                },
                ExternalTranscriptEntry::Assistant {
                    text: None,
                    thinking: Some("Checking auth module".into()),
                    tools: vec![pigu_schema::session::ExternalToolEntry {
                        id: "call_1".into(),
                        name: "read".into(),
                        input: serde_json::json!({ "path": "auth.rs" }),
                        output: "pub fn verify() {}".into(),
                        is_error: false,
                        time: 1200,
                    }],
                    model: Some("gpt-5".into()),
                    time: 1200,
                },
                ExternalTranscriptEntry::Assistant {
                    text: Some("Auth verifies bearer tokens.".into()),
                    thinking: None,
                    tools: Vec::new(),
                    model: Some("gpt-5".into()),
                    time: 1500,
                },
                ExternalTranscriptEntry::Compaction {
                    reason: "auto".into(),
                    summary: "Summarized earlier turns.".into(),
                    time: 1800,
                },
            ],
            ..stub
        };

        // Even with identical synced_file_size & synced_mtime_ms, parser v9 must upgrade the 1-sentence stub!
        assert!(db.upsert_external_session(&full).unwrap());
        let (msgs, _) = db
            .list_messages("ses_ext_codex_stub1", 20, 0, false)
            .unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].message_type(), "user");
        assert_eq!(msgs[1].message_type(), "assistant");
        assert_eq!(msgs[2].message_type(), "assistant");
        assert_eq!(msgs[3].message_type(), "compaction");
    }

    #[test]
    fn list_owned_external_child_refs_reads_session_v2_metadata_and_protects_external_owners() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let workspace = dir.path().display().to_string();

        // 1. Rust-native session with explicit nativeSessionSource + retired ownedNativeSessions.
        let native_s1 = db
            .create_session(
                &pigu_schema::session::SessionCreateInput {
                    metadata: Some(serde_json::json!({
                        "nativeSessionID": "codex-active-1",
                        "nativeSessionSource": "codex",
                        "ownedNativeSessions": [
                            { "source": "codex", "sessionId": "codex-retired-0" },
                            { "source": "codex", "sessionId": "codex-active-1" }
                        ]
                    })),
                    ..pigu_schema::session::SessionCreateInput::default()
                },
                &workspace,
            )
            .unwrap();
        assert!(!native_s1.id.starts_with("ses_ext_"));

        // 2. Legacy v1.2.7 Rust-native session with ONLY `nativeSessionID` (no source key).
        let _legacy_v127 = db
            .create_session(
                &pigu_schema::session::SessionCreateInput {
                    metadata: Some(serde_json::json!({
                        "nativeSessionID": "claude-legacy-127"
                    })),
                    ..pigu_schema::session::SessionCreateInput::default()
                },
                &workspace,
            )
            .unwrap();

        // 3. Imported external session continuing in its own thread AND spawning a cross-engine child.
        let own_codex_id = external_session_id_for(ExternalSourceApp::Codex, "ext-own-1");
        let ext_owner = ExternalSessionUpsert {
            id: own_codex_id.clone(),
            source: "codex".into(),
            source_label: "Codex".into(),
            external_id: "ext-own-1".into(),
            directory: workspace,
            title: "Imported Codex".into(),
            model: Some("gpt-5".into()),
            created_at: 1000,
            updated_at: 2000,
            synced_file_size: 128,
            synced_mtime_ms: 2000,
            file_path: "/tmp/ext-own-1.jsonl".into(),
            entries: vec![ExternalTranscriptEntry::User {
                text: "hi".into(),
                time: 1000,
            }],
        };
        assert!(db.upsert_external_session(&ext_owner).unwrap());
        db.update_session(
            &own_codex_id,
            &pigu_schema::session::SessionUpdateInput {
                metadata: Some(serde_json::json!({
                    "source": "codex",
                    "externalID": "ext-own-1",
                    "filePath": "/tmp/ext-own-1.jsonl",
                    "nativeSessionID": "ext-own-1",
                    "nativeSessionSource": "codex",
                    "ownedNativeSessions": [
                        { "source": "codex", "sessionId": "ext-own-1" },
                        { "source": "claude", "sessionId": "child-claude-from-ext" }
                    ]
                })),
                ..pigu_schema::session::SessionUpdateInput::default()
            },
        )
        .unwrap();

        let (owned_ids, _owned_paths) = db.list_owned_external_child_refs().unwrap();
        assert!(owned_ids.contains(&external_session_id_for(
            ExternalSourceApp::Codex,
            "codex-active-1"
        )));
        assert!(owned_ids.contains(&external_session_id_for(
            ExternalSourceApp::Codex,
            "codex-retired-0"
        )));
        assert!(owned_ids.contains(&external_session_id_for(
            ExternalSourceApp::Claude,
            "claude-legacy-127"
        )));
        assert!(owned_ids.contains(&external_session_id_for(
            ExternalSourceApp::Claude,
            "child-claude-from-ext"
        )));
        assert!(
            !owned_ids.contains(&own_codex_id),
            "imported external session must never classify itself as a duplicate child"
        );
    }

    #[test]
    fn prune_owned_external_duplicate_sessions_deletes_pure_external_duplicates_only() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let workspace = dir.path().display().to_string();

        // Active Pigu native session owns two upstream Codex threads.
        let _owner = db
            .create_session(
                &pigu_schema::session::SessionCreateInput {
                    metadata: Some(serde_json::json!({
                        "nativeSessionID": "dup-pure-1",
                        "nativeSessionSource": "codex",
                        "ownedNativeSessions": [
                            { "source": "codex", "sessionId": "dup-pure-1" },
                            { "source": "codex", "sessionId": "dup-with-native-2" }
                        ]
                    })),
                    ..pigu_schema::session::SessionCreateInput::default()
                },
                &workspace,
            )
            .unwrap();

        let pure_dup_id = external_session_id_for(ExternalSourceApp::Codex, "dup-pure-1");
        let native_touched_id =
            external_session_id_for(ExternalSourceApp::Codex, "dup-with-native-2");
        let unrelated_id = external_session_id_for(ExternalSourceApp::Claude, "unrelated-3");

        for (id, source, ext_id) in [
            (&pure_dup_id, "codex", "dup-pure-1"),
            (&native_touched_id, "codex", "dup-with-native-2"),
            (&unrelated_id, "claude", "unrelated-3"),
        ] {
            db.upsert_external_session(&ExternalSessionUpsert {
                id: id.clone(),
                source: source.into(),
                source_label: source.into(),
                external_id: ext_id.into(),
                directory: workspace.clone(),
                title: format!("Session {ext_id}"),
                model: None,
                created_at: 1000,
                updated_at: 2000,
                synced_file_size: 100,
                synced_mtime_ms: 2000,
                file_path: format!("/tmp/{ext_id}.jsonl"),
                entries: vec![ExternalTranscriptEntry::User {
                    text: "hello".into(),
                    time: 1000,
                }],
            })
            .unwrap();
        }

        // Simulate a user having sent a Pigu-native message into `native_touched_id`.
        db.append_message(
            &native_touched_id,
            &pigu_schema::session::SessionMessage::User {
                id: "msg_native_keep".into(),
                session_id: native_touched_id.clone(),
                text: "keep me".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: pigu_schema::session::CreatedTime { created: 3000 },
            },
        )
        .unwrap();

        let (owned_ids, owned_paths) = db.list_owned_external_child_refs().unwrap();
        let pruned = db
            .prune_owned_external_duplicate_sessions(&owned_ids, &owned_paths)
            .unwrap();

        assert_eq!(pruned.len(), 1);
        assert_eq!(pruned[0].0, pure_dup_id);
        assert!(db.get_session(&pure_dup_id).unwrap().is_none());
        assert!(db.get_session(&native_touched_id).unwrap().is_some());
        assert!(db.get_session(&unrelated_id).unwrap().is_some());
    }
}
