//! Durable SQLite persistence for sessions, inbox delivery, messages/parts, execution claims, and saved permissions.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use pigu_schema::api::LocationRef;
use pigu_schema::permission::{PermissionRule, PermissionSaved};
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{
    AssistantContent, CreatedTime, ExternalSourceApp, InboxDelivery, SessionCreateInput,
    SessionForkBoundary, SessionForkRef, SessionInfo, SessionMessage, SessionOutcome,
    SessionRevert, SessionTime, SessionUpdateInput, StepSnapshot, TokenCacheUsage, TokenUsage,
    ToolCallState, ToolTime,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::{DbError, DbResult};
use crate::migrate::now_millis;
use crate::store::{PiguDb, ensure_project_for_directory, record_owned_native_session};

const BASE62_CHARS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

static MONOTONIC_MSG_CLOCK: AtomicU64 = AtomicU64::new(0);

/// Generates a chronologically ascending `msg_<12-hex-time-counter><14-base62>` identifier
/// wire-compatible with `@opencode/schema`'s `SessionMessage.ID.create()`.
#[must_use]
pub fn generate_ascending_message_id() -> String {
    let ts_ms = u64::try_from(now_millis().max(0)).unwrap_or(0);
    let candidate = ts_ms.saturating_mul(0x1000).saturating_add(1);
    let mut prev = MONOTONIC_MSG_CLOCK.load(Ordering::Relaxed);
    let packed = loop {
        let next = if candidate > prev {
            candidate
        } else {
            prev.saturating_add(1)
        };
        match MONOTONIC_MSG_CLOCK.compare_exchange_weak(
            prev,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break next,
            Err(actual) => prev = actual,
        }
    };
    let mut id = String::with_capacity(30);
    id.push_str("msg_");
    let bytes = packed.to_be_bytes();
    for byte in &bytes[2..8] {
        use std::fmt::Write;
        let _ = write!(&mut id, "{byte:02x}");
    }
    let rand_bytes = *Uuid::new_v4().as_bytes();
    for byte in &rand_bytes[..14] {
        id.push(char::from(BASE62_CHARS[usize::from(*byte) % 62]));
    }
    id
}

/// Summary returned by [`PiguDb::commit_session_revert`].
#[derive(Debug, Clone, PartialEq)]
pub struct CommitRevertResult {
    /// Boundary message ID that was committed (`to` field of `session.revert.committed`).
    pub boundary_message_id: String,
    /// Number of messages truncated at or after the boundary.
    pub deleted_messages: usize,
    /// Updated session metadata after detaching `nativeSessionID`.
    pub metadata: Option<Value>,
}

/// Aggregated shadow-Git snapshot range for one turn (or turn range) in `session_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnSnapshotRange {
    /// Earliest pre-step shadow-Git tree ID recorded in the turn range.
    pub start_tree: String,
    /// Latest post-step shadow-Git tree ID recorded in the turn range (`None` while step is running).
    pub end_tree: Option<String>,
    /// Deduplicated list of project-relative paths touched across assistant steps in the turn range.
    pub files: Vec<String>,
}

/// Filter parameters for [`PiguDb::list_sessions_full`].
#[derive(Debug, Clone, Default)]
pub struct SessionListFilter {
    /// Filter by owning project ID.
    pub project_id: Option<String>,
    /// Filter by exact multi-tenant / user isolation namespace.
    pub namespace: Option<String>,
    /// Filter by exact workspace directory path.
    pub directory: Option<String>,
    /// Filter by parent session ID (`Some(id)` for children of `id`).
    pub parent_id: Option<String>,
    /// When `true`, only return top-level sessions (`parent_id IS NULL`).
    pub roots_only: bool,
    /// Case-insensitive substring search across title and directory.
    pub search: Option<String>,
    /// Archive filter: `Some(true)` returns archived sessions only; `Some(false)` or `None`
    /// returns active (non-archived) sessions only.
    pub archived: Option<bool>,
    /// Sort oldest-first when `true` (default `false` = newest-first).
    pub ascending: bool,
    /// Maximum rows to return (default 50, capped at 5000).
    pub limit: usize,
    /// Offset for cursor pagination.
    pub offset: usize,
}

/// Outcome returned by [`PiguDb::enqueue_inbox`].
#[derive(Debug, Clone, PartialEq)]
pub enum EnqueueInboxOutcome {
    /// Newly inserted into `session_inbox`.
    Enqueued(pigu_schema::session::SessionInboxItem),
    /// Idempotent retry matching an already-pending item in `session_inbox`.
    AlreadyPending(pigu_schema::session::SessionInboxItem),
    /// Idempotent retry matching an already-delivered `user`/`synthetic` message in `session_message`.
    AlreadyDelivered {
        /// Existing delivered message ID.
        id: String,
    },
}

/// Persisted credential entry (encrypted or plain local token storage).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredCredential {
    /// Credential ID (e.g. provider ID or connector ID).
    pub id: String,
    /// Human-readable label.
    pub label: String,
    /// Secret value (API key / token).
    pub value: String,
    /// Optional integration/provider identifier.
    pub integration_id: Option<String>,
    /// Creation timestamp (ms).
    pub time_created: i64,
    /// Update timestamp (ms).
    pub time_updated: i64,
}

impl PiguDb {
    /// Creates a new session in `session_v2`, or adopts an existing session if `input.id` already exists.
    pub fn create_session(
        &self,
        input: &SessionCreateInput,
        fallback_directory: &str,
    ) -> DbResult<SessionInfo> {
        let now = now_millis();
        self.with_conn(|conn| {
            if let Some(existing_id) = input.id.as_deref()
                && let Some(existing) = get_session_inner(conn, existing_id)?
            {
                return Ok(existing);
            }

            let (directory, parent_project_id, parent_namespace) =
                if let Some(parent_id) = input.parent_id.as_deref() {
                    let parent = get_session_inner(conn, parent_id)?
                        .ok_or_else(|| DbError::SessionNotFound(parent_id.to_owned()))?;
                    (
                        parent.location.directory,
                        Some(parent.project_id),
                        parent.namespace,
                    )
                } else if let Some(loc) = &input.location {
                    (loc.directory.clone(), None, None)
                } else {
                    (fallback_directory.to_owned(), None, None)
                };
            let workspace_id: Option<&str> = None;
            let namespace = input
                .namespace
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or(parent_namespace);

            let project_id = match parent_project_id {
                Some(pid) => pid,
                None => ensure_project_for_directory(conn, &directory)?,
            };

            let id = input
                .id
                .clone()
                .unwrap_or_else(|| format!("ses_{}", Uuid::new_v4().simple()));
            let slug = format!("s-{}", &id[..id.len().min(12)]);
            let model_json = input
                .model
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let metadata_json = input
                .metadata
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let permission_json = input
                .permissions
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let version = env!("CARGO_PKG_VERSION");

            conn.execute(
                "INSERT INTO session_v2 (
                    id, project_id, workspace_id, parent_id, slug, directory, title, version,
                    metadata, permission, agent, model, time_created, time_updated, namespace
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14)",
                params![
                    id,
                    project_id,
                    workspace_id,
                    input.parent_id,
                    slug,
                    directory,
                    input.title,
                    version,
                    metadata_json,
                    permission_json,
                    input.agent,
                    model_json,
                    now,
                    namespace,
                ],
            )?;

            get_session_inner(conn, &id)?.ok_or(DbError::SessionNotFound(id))
        })
    }

    /// Fetches one full [`SessionInfo`] by ID.
    pub fn get_session(&self, session_id: &str) -> DbResult<Option<SessionInfo>> {
        self.with_conn(|conn| get_session_inner(conn, session_id))
    }

    /// Lists full [`SessionInfo`] rows matching `filter`, ordered by `time_updated DESC, id DESC`.
    /// Returns `(rows, has_more)`.
    pub fn list_sessions_full(
        &self,
        filter: &SessionListFilter,
    ) -> DbResult<(Vec<SessionInfo>, bool)> {
        let limit = filter.limit.clamp(1, 5_000);
        let fetch_limit = i64::try_from(limit.saturating_add(1)).unwrap_or(51);
        let offset = i64::try_from(filter.offset).unwrap_or(0);

        self.with_conn(|conn| {
            let mut clauses = Vec::new();
            let mut bound: Vec<String> = Vec::new();

            if filter.archived == Some(true) {
                clauses.push("time_archived IS NOT NULL".to_owned());
            } else {
                clauses.push("time_archived IS NULL".to_owned());
            }
            if let Some(pid) = &filter.project_id {
                bound.push(pid.clone());
                clauses.push(format!("project_id = ?{}", bound.len()));
            }
            if let Some(ns) = &filter.namespace
                && !ns.trim().is_empty()
            {
                bound.push(ns.trim().to_owned());
                clauses.push(format!("namespace = ?{}", bound.len()));
            }
            if let Some(dir) = &filter.directory
                && !dir.trim().is_empty()
            {
                bound.push(dir.trim().to_owned());
                clauses.push(format!("directory = ?{}", bound.len()));
            }
            if let Some(parent_id) = &filter.parent_id {
                bound.push(parent_id.clone());
                clauses.push(format!("parent_id = ?{}", bound.len()));
            } else if filter.roots_only {
                clauses.push("parent_id IS NULL".to_owned());
            }
            if let Some(search) = &filter.search
                && !search.trim().is_empty()
            {
                bound.push(format!("%{}%", search.trim().to_lowercase()));
                let idx = bound.len();
                clauses.push(format!(
                    "(LOWER(COALESCE(title, '')) LIKE ?{idx} OR LOWER(directory) LIKE ?{idx})"
                ));
            }

            let where_sql = if clauses.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", clauses.join(" AND "))
            };
            let order_dir = if filter.ascending { "ASC" } else { "DESC" };
            let limit_idx = bound.len() + 1;
            let offset_idx = bound.len() + 2;

            let sql = format!(
                "SELECT {SESSION_COLUMNS}
                 FROM session_v2
                 {where_sql}
                 ORDER BY time_updated {order_dir}, id {order_dir}
                 LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
            );

            let mut stmt = conn.prepare(&sql)?;
            let mut param_refs: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(bound.len() + 2);
            for value in &bound {
                param_refs.push(value);
            }
            param_refs.push(&fetch_limit);
            param_refs.push(&offset);

            let rows = stmt.query_map(param_refs.as_slice(), map_session_info_row)?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            let has_more = items.len() > limit;
            if has_more {
                items.truncate(limit);
            }
            Ok((items, has_more))
        })
    }

    /// Applies mutable updates (`title`, `metadata`, `permissions`, `archived`) to a session.
    pub fn update_session(
        &self,
        session_id: &str,
        patch: &SessionUpdateInput,
    ) -> DbResult<SessionInfo> {
        let now = now_millis();
        self.with_conn(|conn| {
            let existing = get_session_inner(conn, session_id)?
                .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;

            let title = match &patch.title {
                Some(t) if t.trim().is_empty() => None,
                Some(t) => Some(t.trim().to_owned()),
                None => existing.title.clone(),
            };
            let metadata_json = match &patch.metadata {
                Some(val) => Some(serde_json::to_string(val)?),
                None => existing
                    .metadata
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
            };
            let permission_json = match &patch.permissions {
                Some(rules) => Some(serde_json::to_string(rules)?),
                None => existing
                    .permissions
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?,
            };
            let time_archived = match patch.archived {
                Some(true) => Some(now),
                Some(false) => None,
                None => existing.time.archived,
            };

            conn.execute(
                "UPDATE session_v2
                 SET title = ?1,
                     metadata = ?2,
                     permission = ?3,
                     time_archived = ?4,
                     time_updated = ?5
                 WHERE id = ?6",
                params![
                    title,
                    metadata_json,
                    permission_json,
                    time_archived,
                    now,
                    session_id,
                ],
            )?;

            get_session_inner(conn, session_id)?
                .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))
        })
    }

    /// Updates a session's active agent ID.
    pub fn set_session_agent(&self, session_id: &str, agent: &str) -> DbResult<Option<String>> {
        let now = now_millis();
        self.with_conn(|conn| {
            let existing = get_session_inner(conn, session_id)?
                .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
            conn.execute(
                "UPDATE session_v2 SET agent = ?1, time_updated = ?2 WHERE id = ?3",
                params![agent, now, session_id],
            )?;
            Ok(existing.agent)
        })
    }

    /// Updates a session's active model reference.
    pub fn set_session_model(
        &self,
        session_id: &str,
        model: &ModelRef,
    ) -> DbResult<Option<ModelRef>> {
        let now = now_millis();
        let model_json = serde_json::to_string(model)?;
        self.with_conn(|conn| {
            let existing = get_session_inner(conn, session_id)?
                .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
            conn.execute(
                "UPDATE session_v2 SET model = ?1, time_updated = ?2 WHERE id = ?3",
                params![model_json, now, session_id],
            )?;
            Ok(existing.model)
        })
    }

    /// Marks the viewer's observed idle watermark (never regressing `time_viewed`).
    pub fn mark_session_viewed(&self, session_id: &str, idle_watermark: i64) -> DbResult<()> {
        self.with_conn(|conn| {
            let affected = conn.execute(
                "UPDATE session_v2
                 SET time_viewed = MAX(COALESCE(time_viewed, 0), ?1)
                 WHERE id = ?2",
                params![idle_watermark, session_id],
            )?;
            if affected == 0 {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            Ok(())
        })
    }

    /// Deletes a session and cascades deletion to its messages, parts, and inbox rows.
    pub fn remove_session(&self, session_id: &str) -> DbResult<bool> {
        self.with_conn(|conn| {
            let affected =
                conn.execute("DELETE FROM session_v2 WHERE id = ?1", params![session_id])?;
            Ok(affected > 0)
        })
    }

    /// Returns `session_id` followed by all descendant child session IDs (`parent_id` tree).
    pub fn list_session_tree_ids(&self, session_id: &str) -> DbResult<Vec<(String, String)>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "WITH RECURSIVE tree(id, directory) AS (
                    SELECT id, directory FROM session_v2 WHERE id = ?1
                    UNION ALL
                    SELECT s.id, s.directory FROM session_v2 s
                    JOIN tree t ON s.parent_id = t.id
                 )
                 SELECT id, directory FROM tree",
            )?;
            let rows = stmt.query_map(params![session_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Deletes a batch of sessions in a single transaction.
    pub fn remove_sessions(&self, session_ids: &[String]) -> DbResult<usize> {
        if session_ids.is_empty() {
            return Ok(0);
        }
        self.with_conn_mut(|conn| {
            let tx = conn.unchecked_transaction()?;
            let mut total = 0_usize;
            for sid in session_ids {
                total += tx.execute("DELETE FROM session_v2 WHERE id = ?1", params![sid])?;
            }
            tx.commit()?;
            Ok(total)
        })
    }

    /// Adds step usage and cost to the session totals.
    pub fn record_session_usage(
        &self,
        session_id: &str,
        cost_delta: f64,
        usage: TokenUsage,
    ) -> DbResult<(f64, TokenUsage)> {
        let now = now_millis();
        self.with_conn(|conn| {
            let input_i64 = i64::try_from(usage.input).unwrap_or(i64::MAX);
            let output_i64 = i64::try_from(usage.output).unwrap_or(i64::MAX);
            let reasoning_i64 = i64::try_from(usage.reasoning).unwrap_or(i64::MAX);
            let cache_read_i64 = i64::try_from(usage.cache.read).unwrap_or(i64::MAX);
            let cache_write_i64 = i64::try_from(usage.cache.write).unwrap_or(i64::MAX);
            let affected = conn.execute(
                "UPDATE session_v2
                 SET cost = cost + ?1,
                     tokens_input = tokens_input + ?2,
                     tokens_output = tokens_output + ?3,
                     tokens_reasoning = tokens_reasoning + ?4,
                     tokens_cache_read = tokens_cache_read + ?5,
                     tokens_cache_write = tokens_cache_write + ?6,
                     time_updated = ?7
                 WHERE id = ?8",
                params![
                    cost_delta,
                    input_i64,
                    output_i64,
                    reasoning_i64,
                    cache_read_i64,
                    cache_write_i64,
                    now,
                    session_id,
                ],
            )?;
            if affected == 0 {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            let info = get_session_inner(conn, session_id)?
                .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
            Ok((info.cost, info.tokens))
        })
    }

    /// Writes a process-local write-ahead execution claim (`time_busy` + `time_suspended`) for restart recovery.
    pub fn claim_session_execution(&self, session_id: &str) -> DbResult<u32> {
        let now = now_millis();
        self.with_conn(|conn| {
            let affected = conn.execute(
                "UPDATE session_v2
                 SET time_busy = ?1,
                     time_suspended = ?1,
                     resume_attempts = resume_attempts + 1,
                     time_updated = ?1
                 WHERE id = ?2",
                params![now, session_id],
            )?;
            if affected == 0 {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            let attempts: i64 = conn.query_row(
                "SELECT resume_attempts FROM session_v2 WHERE id = ?1",
                params![session_id],
                |row| row.get(0),
            )?;
            Ok(u32::try_from(attempts.max(0)).unwrap_or(u32::MAX))
        })
    }

    /// Releases the write-ahead execution claim when a session terminates cleanly, fails, or is user-interrupted.
    ///
    /// Note: Graceful daemon shutdown intentionally does NOT call this method so the claim persists for startup recovery.
    pub fn release_session_execution(
        &self,
        session_id: &str,
        outcome: SessionOutcome,
    ) -> DbResult<()> {
        let now = now_millis();
        self.with_conn(|conn| {
            let affected = conn.execute(
                "UPDATE session_v2
                 SET time_busy = NULL,
                     time_suspended = NULL,
                     time_idle = ?1,
                     idle_outcome = ?2,
                     resume_attempts = 0,
                     time_updated = ?1
                 WHERE id = ?3",
                params![now, outcome.as_str(), session_id],
            )?;
            if affected == 0 {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            Ok(())
        })
    }

    /// Returns top-level session IDs carrying an unreleased execution claim (for startup recovery).
    pub fn list_claimed_top_level_sessions(&self, max_attempts: u32) -> DbResult<Vec<String>> {
        let max_i64 = i64::from(max_attempts);
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id
                 FROM session_v2
                 WHERE parent_id IS NULL
                   AND time_suspended IS NOT NULL
                   AND resume_attempts <= ?1
                 ORDER BY time_suspended ASC",
            )?;
            let rows = stmt.query_map(params![max_i64], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Returns top-level session IDs whose recovery attempts exceeded `max_attempts`.
    pub fn list_exhausted_claimed_top_level_sessions(
        &self,
        max_attempts: u32,
    ) -> DbResult<Vec<String>> {
        let max_i64 = i64::from(max_attempts);
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id
                 FROM session_v2
                 WHERE parent_id IS NULL
                   AND time_suspended IS NOT NULL
                   AND resume_attempts > ?1
                 ORDER BY time_suspended ASC",
            )?;
            let rows = stmt.query_map(params![max_i64], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Returns child session IDs (`parent_id IS NOT NULL`) carrying stale execution claims.
    pub fn list_claimed_child_sessions(&self) -> DbResult<Vec<String>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id
                 FROM session_v2
                 WHERE parent_id IS NOT NULL
                   AND time_suspended IS NOT NULL
                 ORDER BY time_suspended ASC",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Durably enqueues an inbox item BEFORE execution wakes.
    ///
    /// Enforces Session Core idempotency rules:
    /// - Reusing a `user` or `synthetic` ID for the same `(session_id, type)` returns the original item
    ///   (whether still pending in `session_inbox` or already delivered in `session_message`).
    /// - Cross-session reuse, cross-type reuse, or duplicate control item IDs (`compaction`/`move`) fail with [`DbError::InboxConflict`].
    pub fn enqueue_inbox(
        &self,
        session_id: &str,
        id: Option<String>,
        item_type: &str,
        payload: &Value,
        delivery: InboxDelivery,
    ) -> DbResult<EnqueueInboxOutcome> {
        let now = now_millis();
        let is_idempotent_kind = matches!(item_type, "user" | "synthetic");
        let item_id = id.unwrap_or_else(generate_ascending_message_id);
        let payload_json = serde_json::to_string(payload)?;

        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;

            if get_session_inner(&tx, session_id)?.is_none() {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }

            // 1. Check pending inbox rows for duplicate ID.
            let pending_hit: Option<(String, String, String, String, i64)> = tx
                .query_row(
                    "SELECT session_id, type, payload, delivery, time_created
                     FROM session_inbox
                     WHERE id = ?1",
                    params![item_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?;

            if let Some((existing_sid, existing_type, existing_payload, existing_del, created)) =
                pending_hit
            {
                if is_idempotent_kind && existing_sid == session_id && existing_type == item_type {
                    let existing = pigu_schema::session::SessionInboxItem {
                        id: item_id,
                        session_id: existing_sid,
                        item_type: existing_type,
                        payload: serde_json::from_str(&existing_payload).unwrap_or(Value::Null),
                        delivery: InboxDelivery::from_db(&existing_del)
                            .unwrap_or(InboxDelivery::Steer),
                        time: CreatedTime { created },
                    };
                    tx.commit()?;
                    return Ok(EnqueueInboxOutcome::AlreadyPending(existing));
                }
                return Err(DbError::InboxConflict {
                    id: item_id,
                    reason: format!(
                        "id already pending with session={existing_sid}, type={existing_type}"
                    ),
                });
            }

            // 2. Check already-delivered messages in `session_message`.
            let delivered_hit: Option<(String, String)> = tx
                .query_row(
                    "SELECT session_id, type FROM session_message WHERE id = ?1",
                    params![item_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;

            if let Some((existing_sid, existing_type)) = delivered_hit {
                if is_idempotent_kind && existing_sid == session_id && existing_type == item_type {
                    tx.commit()?;
                    return Ok(EnqueueInboxOutcome::AlreadyDelivered { id: item_id });
                }
                return Err(DbError::InboxConflict {
                    id: item_id,
                    reason: format!(
                        "id already delivered with session={existing_sid}, type={existing_type}"
                    ),
                });
            }

            // 3. Allocate next monotonic `enqueued_seq` for this session.
            let next_seq: i64 = tx.query_row(
                "SELECT COALESCE(MAX(enqueued_seq), 0) + 1 FROM session_inbox WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )?;

            tx.execute(
                "INSERT INTO session_inbox (id, session_id, type, payload, delivery, enqueued_seq, time_created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    item_id,
                    session_id,
                    item_type,
                    payload_json,
                    delivery.as_str(),
                    next_seq,
                    now,
                ],
            )?;

            tx.commit()?;

            Ok(EnqueueInboxOutcome::Enqueued(
                pigu_schema::session::SessionInboxItem {
                    id: item_id,
                    session_id: session_id.to_owned(),
                    item_type: item_type.to_owned(),
                    payload: payload.clone(),
                    delivery,
                    time: CreatedTime { created: now },
                },
            ))
        })
    }

    /// Lists all unconsumed inbox items for a session ordered by `enqueued_seq ASC`.
    pub fn list_inbox(
        &self,
        session_id: &str,
    ) -> DbResult<Vec<pigu_schema::session::SessionInboxItem>> {
        self.with_conn(|conn| {
            if get_session_inner(conn, session_id)?.is_none() {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            let mut stmt = conn.prepare(
                "SELECT id, session_id, type, payload, delivery, time_created
                 FROM session_inbox
                 WHERE session_id = ?1
                 ORDER BY enqueued_seq ASC",
            )?;
            let rows = stmt.query_map(params![session_id], |row| {
                let raw_payload: String = row.get(3)?;
                let raw_delivery: String = row.get(4)?;
                Ok(pigu_schema::session::SessionInboxItem {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    item_type: row.get(2)?,
                    payload: serde_json::from_str(&raw_payload).unwrap_or(Value::Null),
                    delivery: InboxDelivery::from_db(&raw_delivery).unwrap_or(InboxDelivery::Steer),
                    time: CreatedTime {
                        created: row.get(5)?,
                    },
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Cancels (deletes) one pending inbox item before delivery. Returns `true` if removed.
    pub fn cancel_inbox_item(&self, session_id: &str, inbox_id: &str) -> DbResult<bool> {
        self.with_conn(|conn| {
            if get_session_inner(conn, session_id)?.is_none() {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            let affected = conn.execute(
                "DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                params![inbox_id, session_id],
            )?;
            Ok(affected > 0)
        })
    }

    /// Changes delivery mode (`steer` <-> `queue`) of a pending inbox item before delivery.
    pub fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> DbResult<()> {
        self.with_conn(|conn| {
            if get_session_inner(conn, session_id)?.is_none() {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            let affected = conn.execute(
                "UPDATE session_inbox
                 SET delivery = ?1
                 WHERE id = ?2 AND session_id = ?3",
                params![delivery.as_str(), inbox_id, session_id],
            )?;
            if affected == 0 {
                return Err(DbError::InboxConflict {
                    id: inbox_id.to_owned(),
                    reason: "pending inbox item not found or already delivered".to_owned(),
                });
            }
            Ok(())
        })
    }

    /// Atomically consumes one pending `session_inbox` row AND inserts `visible_message` (when `Some`)
    /// into `session_message` in the exact same SQLite transaction.
    ///
    /// Returns `Ok(true)` if the inbox item was present and delivered, `Ok(false)` if already consumed/cancelled.
    pub fn deliver_inbox_item(
        &self,
        session_id: &str,
        inbox_id: &str,
        visible_message: Option<&SessionMessage>,
    ) -> DbResult<bool> {
        let now = now_millis();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let deleted = tx.execute(
                "DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                params![inbox_id, session_id],
            )?;
            if deleted == 0 {
                tx.commit()?;
                return Ok(false);
            }
            if let Some(msg) = visible_message {
                insert_message_in_tx(&tx, session_id, msg, now)?;
            }
            tx.execute(
                "UPDATE session_v2 SET time_updated = ?1 WHERE id = ?2",
                params![now, session_id],
            )?;
            tx.commit()?;
            Ok(true)
        })
    }

    /// Appends a new durable [`SessionMessage`] (plus any `session_part` rows for assistant messages).
    pub fn append_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()> {
        let now = now_millis();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            if get_session_inner(&tx, session_id)?.is_none() {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            insert_message_in_tx(&tx, session_id, message, now)?;
            tx.execute(
                "UPDATE session_v2 SET time_updated = ?1 WHERE id = ?2",
                params![now, session_id],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Updates an existing [`SessionMessage`] (e.g. flushing streamed assistant text/tool blocks and completion metadata).
    pub fn update_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()> {
        let now = now_millis();
        let data_json = serde_json::to_string(message)?;
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let affected = tx.execute(
                "UPDATE session_message
                 SET data = ?1, time_updated = ?2
                 WHERE id = ?3 AND session_id = ?4",
                params![data_json, now, message.id(), session_id],
            )?;
            if affected == 0 {
                return Err(DbError::MessageNotFound(message.id().to_owned()));
            }
            if let SessionMessage::Assistant { content, .. } = message {
                replace_assistant_parts_in_tx(&tx, session_id, message.id(), content, now)?;
            }
            tx.execute(
                "UPDATE session_v2 SET time_updated = ?1 WHERE id = ?2",
                params![now, session_id],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Fetches a single [`SessionMessage`] by ID.
    pub fn get_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> DbResult<Option<SessionMessage>> {
        self.with_conn(|conn| {
            let row: Option<String> = conn
                .query_row(
                    "SELECT data FROM session_message WHERE id = ?1 AND session_id = ?2",
                    params![message_id, session_id],
                    |r| r.get(0),
                )
                .optional()?;
            match row {
                Some(raw) => Ok(decode_stored_message(conn, session_id, message_id, &raw)?),
                None => Ok(None),
            }
        })
    }

    /// Lists messages for a session ordered by `seq ASC` (or `DESC` when `descending = true`).
    pub fn list_messages(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
    ) -> DbResult<(Vec<SessionMessage>, bool)> {
        self.list_messages_with_cursor(session_id, limit, offset, descending, None, None)
    }

    /// Lists messages for a session using either keyset cursor pagination (`anchor_message_id` +
    /// `direction`: `"next"` | `"previous"`, matching `@opencode/server`) or numeric offset.
    ///
    /// Returns `(messages, has_more_in_direction)`.
    pub fn list_messages_with_cursor(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
        anchor_message_id: Option<&str>,
        direction: Option<&str>,
    ) -> DbResult<(Vec<SessionMessage>, bool)> {
        let clamped_limit = limit.clamp(1, 500);
        let fetch_limit = i64::try_from(clamped_limit.saturating_add(1)).unwrap_or(51);
        let offset_i64 = i64::try_from(offset).unwrap_or(0);

        self.with_conn(|conn| {
            if get_session_inner(conn, session_id)?.is_none() {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }

            let raw_rows: Vec<(String, String)> = if let Some(anchor_id) = anchor_message_id {
                let anchor_seq: Option<i64> = conn
                    .query_row(
                        "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                        params![session_id, anchor_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(seq) = anchor_seq else {
                    return Ok((Vec::new(), false));
                };
                let is_previous = direction.is_some_and(|d| d.eq_ignore_ascii_case("previous"));
                // Match TS `Session.messages`:
                // - order=desc, next     -> older rows: seq < anchor ORDER BY seq DESC
                // - order=desc, previous -> newer rows: seq > anchor ORDER BY seq ASC (then reversed)
                // - order=asc,  next     -> newer rows: seq > anchor ORDER BY seq ASC
                // - order=asc,  previous -> older rows: seq < anchor ORDER BY seq DESC (then reversed)
                let (cmp, sql_order, reverse_after) = match (descending, is_previous) {
                    (true, false) => ("<", "DESC", false),
                    (true, true) => (">", "ASC", true),
                    (false, false) => (">", "ASC", false),
                    (false, true) => ("<", "DESC", true),
                };
                let sql = format!(
                    "SELECT id, data
                     FROM session_message
                     WHERE session_id = ?1 AND seq {cmp} ?2
                     ORDER BY seq {sql_order}
                     LIMIT ?3"
                );
                let mut stmt = conn.prepare(&sql)?;
                let mut rows: Vec<(String, String)> = stmt
                    .query_map(params![session_id, seq, fetch_limit], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let has_more = rows.len() > clamped_limit;
                if has_more {
                    rows.truncate(clamped_limit);
                }
                if reverse_after {
                    rows.reverse();
                }
                let mut messages = Vec::with_capacity(rows.len());
                for (msg_id, raw_json) in rows {
                    if let Some(msg) = decode_stored_message(conn, session_id, &msg_id, &raw_json)?
                    {
                        messages.push(msg);
                    }
                }
                return Ok((messages, has_more));
            } else {
                let order = if descending { "DESC" } else { "ASC" };
                let sql = format!(
                    "SELECT id, data
                     FROM session_message
                     WHERE session_id = ?1
                     ORDER BY seq {order}
                     LIMIT ?2 OFFSET ?3"
                );
                let mut stmt = conn.prepare(&sql)?;
                stmt.query_map(params![session_id, fetch_limit, offset_i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };

            let has_more = raw_rows.len() > clamped_limit;
            let trimmed_rows = if has_more {
                &raw_rows[..clamped_limit]
            } else {
                &raw_rows[..]
            };
            let mut messages = Vec::with_capacity(trimmed_rows.len());
            for (msg_id, raw_json) in trimmed_rows {
                if let Some(msg) = decode_stored_message(conn, session_id, msg_id, raw_json)? {
                    messages.push(msg);
                }
            }
            Ok((messages, has_more))
        })
    }

    /// Loads the active LLM context window for a session (starting from the latest completed
    /// `compaction` message if one exists, otherwise from the beginning of the session).
    pub fn load_session_context(&self, session_id: &str) -> DbResult<Vec<SessionMessage>> {
        self.with_conn(|conn| {
            let Some(session_info) = get_session_inner(conn, session_id)? else {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            };

            let max_seq: Option<i64> = if let Some(ref revert) = session_info.revert {
                conn.query_row(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                    params![session_id, revert.message_id],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };

            // Find the sequence number of the latest completed compaction message before any
            // staged revert boundary.
            let mut compaction_stmt = conn.prepare(
                "SELECT seq, data
                 FROM session_message
                 WHERE session_id = ?1 AND type = 'compaction'
                 ORDER BY seq DESC",
            )?;
            let mut min_seq: i64 = 0;
            let compactions: Vec<(i64, String)> = compaction_stmt
                .query_map(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (seq, raw) in compactions {
                if max_seq.is_some_and(|bound| seq >= bound) {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(&raw)
                    && val.get("status").and_then(Value::as_str) == Some("completed")
                {
                    min_seq = seq;
                    break;
                }
            }

            let raw_rows: Vec<(String, String)> = if let Some(bound) = max_seq {
                let mut stmt = conn.prepare(
                    "SELECT id, data
                     FROM session_message
                     WHERE session_id = ?1 AND seq >= ?2 AND seq < ?3
                     ORDER BY seq ASC",
                )?;
                stmt.query_map(params![session_id, min_seq, bound], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, data
                     FROM session_message
                     WHERE session_id = ?1 AND seq >= ?2
                     ORDER BY seq ASC",
                )?;
                stmt.query_map(params![session_id, min_seq], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut messages = Vec::with_capacity(raw_rows.len());
            for (msg_id, raw_json) in raw_rows {
                if let Some(msg) = decode_stored_message(conn, session_id, &msg_id, &raw_json)? {
                    messages.push(msg);
                }
            }
            Ok(messages)
        })
    }

    /// Lists saved project permissions (`permission` table).
    pub fn list_saved_permissions(&self, project_id: &str) -> DbResult<Vec<PermissionSaved>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, project_id, action, resource, time_created, time_updated
                 FROM permission
                 WHERE project_id = ?1
                 ORDER BY time_created DESC, id ASC",
            )?;
            let rows = stmt.query_map(params![project_id], map_saved_permission_row)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Inserts or updates a saved project permission (`(project_id, action, resource)` unique).
    pub fn upsert_saved_permission(
        &self,
        project_id: &str,
        action: &str,
        resource: &str,
    ) -> DbResult<PermissionSaved> {
        let now = now_millis();
        let new_id = format!("perm_saved_{}", Uuid::new_v4().simple());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO permission (id, project_id, action, resource, time_created, time_updated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                 ON CONFLICT(project_id, action, resource) DO UPDATE SET
                   time_updated = excluded.time_updated",
                params![new_id, project_id, action, resource, now],
            )?;
            conn.query_row(
                "SELECT id, project_id, action, resource, time_created, time_updated
                 FROM permission
                 WHERE project_id = ?1 AND action = ?2 AND resource = ?3",
                params![project_id, action, resource],
                map_saved_permission_row,
            )
            .map_err(DbError::from)
        })
    }

    /// Updates an existing saved permission rule by ID (preserving omitted fields).
    pub fn update_saved_permission(
        &self,
        id: &str,
        action: Option<&str>,
        resource: Option<&str>,
    ) -> DbResult<PermissionSaved> {
        let now = now_millis();
        self.with_conn(|conn| {
            let existing: Option<PermissionSaved> = conn
                .query_row(
                    "SELECT id, project_id, action, resource, time_created, time_updated
                     FROM permission
                     WHERE id = ?1",
                    params![id],
                    map_saved_permission_row,
                )
                .optional()?;
            let Some(prev) = existing else {
                return Err(DbError::PermissionNotFound(id.to_owned()));
            };
            let next_action = action
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&prev.action);
            let next_resource = resource
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&prev.resource);

            let dup: Option<String> = conn
                .query_row(
                    "SELECT id FROM permission
                     WHERE project_id = ?1 AND action = ?2 AND resource = ?3 AND id != ?4",
                    params![prev.project_id, next_action, next_resource, id],
                    |r| r.get(0),
                )
                .optional()?;
            if dup.is_some() {
                return Err(DbError::PermissionConflict {
                    action: next_action.to_owned(),
                    resource: next_resource.to_owned(),
                });
            }

            conn.execute(
                "UPDATE permission SET action = ?1, resource = ?2, time_updated = ?3 WHERE id = ?4",
                params![next_action, next_resource, now, id],
            )?;

            conn.query_row(
                "SELECT id, project_id, action, resource, time_created, time_updated
                 FROM permission
                 WHERE id = ?1",
                params![id],
                map_saved_permission_row,
            )
            .map_err(DbError::from)
        })
    }

    /// Removes one saved permission row by ID.
    pub fn remove_saved_permission(&self, id: &str) -> DbResult<bool> {
        self.with_conn(|conn| {
            let affected = conn.execute("DELETE FROM permission WHERE id = ?1", params![id])?;
            Ok(affected > 0)
        })
    }

    /// Stores (or ignores if already present) a content-addressed binary media blob in `blob`.
    pub fn put_blob(
        &self,
        hash: &str,
        mime: &str,
        data: &[u8],
        width: Option<u32>,
        height: Option<u32>,
    ) -> DbResult<()> {
        let now = now_millis();
        let byte_len = i64::try_from(data.len()).unwrap_or(i64::MAX);
        let w = width.map(i64::from);
        let h = height.map(i64::from);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO blob (hash, mime, bytes, width, height, data, time_created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![hash, mime, byte_len, w, h, data, now],
            )?;
            Ok(())
        })
    }

    /// Reads one content-addressed media blob `(mime, bytes)` by SHA-256 hash from `blob`.
    pub fn get_blob(&self, hash: &str) -> DbResult<Option<(String, Vec<u8>)>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT mime, data FROM blob WHERE hash = ?1",
                params![hash],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()
            .map_err(DbError::from)
        })
    }

    /// Upserts one credential in the `credential` table.
    pub fn set_credential(
        &self,
        id: &str,
        label: &str,
        value: &str,
        integration_id: Option<&str>,
    ) -> DbResult<()> {
        let now = now_millis();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO credential (id, integration_id, label, value, active, time_created, time_updated)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                   integration_id = COALESCE(excluded.integration_id, credential.integration_id),
                   label = excluded.label,
                   value = excluded.value,
                   active = 1,
                   time_updated = excluded.time_updated",
                params![id, integration_id, label, value, now],
            )?;
            Ok(())
        })
    }

    /// Reads one stored credential by ID.
    pub fn get_credential(&self, id: &str) -> DbResult<Option<StoredCredential>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, label, value, integration_id, time_created, time_updated
                 FROM credential
                 WHERE id = ?1",
                params![id],
                |row| {
                    Ok(StoredCredential {
                        id: row.get(0)?,
                        label: row.get(1)?,
                        value: row.get(2)?,
                        integration_id: row.get(3)?,
                        time_created: row.get(4)?,
                        time_updated: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(DbError::from)
        })
    }

    /// Lists all stored credentials ordered by creation time.
    pub fn list_credentials(&self) -> DbResult<Vec<(StoredCredential, bool)>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, label, value, integration_id, active, time_created, time_updated
                 FROM credential
                 ORDER BY time_created ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                let active_int: i64 = row.get(4)?;
                Ok((
                    StoredCredential {
                        id: row.get(0)?,
                        label: row.get(1)?,
                        value: row.get(2)?,
                        integration_id: row.get(3)?,
                        time_created: row.get(5)?,
                        time_updated: row.get(6)?,
                    },
                    active_int != 0,
                ))
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    /// Updates the display label of a stored credential.
    pub fn update_credential_label(&self, id: &str, label: &str) -> DbResult<()> {
        let now = now_millis();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE credential SET label = ?2, time_updated = ?3 WHERE id = ?1",
                params![id, label, now],
            )?;
            Ok(())
        })
    }

    /// Marks one stored credential as active (and deactivates siblings sharing its `integration_id`).
    pub fn activate_credential(&self, id: &str) -> DbResult<()> {
        let now = now_millis();
        self.with_conn(|conn| {
            let integration_id: Option<String> = conn
                .query_row(
                    "SELECT integration_id FROM credential WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(int_id) = integration_id {
                conn.execute(
                    "UPDATE credential SET active = 0, time_updated = ?2 WHERE integration_id = ?1",
                    params![int_id, now],
                )?;
            }
            conn.execute(
                "UPDATE credential SET active = 1, time_updated = ?2 WHERE id = ?1",
                params![id, now],
            )?;
            Ok(())
        })
    }

    /// Removes one stored credential by ID.
    pub fn delete_credential(&self, id: &str) -> DbResult<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM credential WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    /// Moves a session to a new directory (and updates its owning project record).
    /// Moves a session to another project directory and updates its owning `project_id`.
    pub fn move_session_directory(
        &self,
        session_id: &str,
        directory: &str,
    ) -> DbResult<SessionInfo> {
        let now = now_millis();
        self.with_conn(|conn| {
            let project_id = ensure_project_for_directory(conn, directory)?;
            let changed = conn.execute(
                "UPDATE session_v2 SET directory = ?2, project_id = ?3, time_updated = ?4 WHERE id = ?1",
                params![session_id, directory, project_id, now],
            )?;
            if changed == 0 {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            get_session_inner(conn, session_id)?
                .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))
        })
    }

    /// Computes the map of `project_relative_path -> earliest pre-step snapshot tree ID`
    /// across all assistant steps strictly after `boundary_message_id`.
    pub fn plan_revert_files(
        &self,
        session_id: &str,
        boundary_message_id: &str,
    ) -> DbResult<BTreeMap<String, String>> {
        self.with_conn(|conn| {
            if get_session_inner(conn, session_id)?.is_none() {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            let boundary_seq: i64 = conn
                .query_row(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                    params![session_id, boundary_message_id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| DbError::MessageNotFound(boundary_message_id.to_owned()))?;

            let mut stmt = conn.prepare(
                "SELECT data
                 FROM session_message
                 WHERE session_id = ?1 AND type = 'assistant' AND seq > ?2
                 ORDER BY seq ASC",
            )?;
            let raw_rows: Vec<String> = stmt
                .query_map(params![session_id, boundary_seq], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut files: BTreeMap<String, String> = BTreeMap::new();
            for raw in raw_rows {
                let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let Some(snap_val) = val.get("snapshot") else {
                    continue;
                };
                let Ok(snap) = serde_json::from_value::<StepSnapshot>(snap_val.clone()) else {
                    continue;
                };
                let Some(start) = snap.start.filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                for file in snap.files.unwrap_or_default() {
                    if !file.trim().is_empty() {
                        files.entry(file).or_insert_with(|| start.clone());
                    }
                }
            }
            Ok(files)
        })
    }

    /// Resolves the shadow-Git snapshot range (`start_tree`, `end_tree`, touched `files`) for the
    /// turn containing `from` (or the newest user turn when `from` is `None`), optionally extended
    /// through `to`'s turn.
    pub fn resolve_turn_snapshot_range(
        &self,
        session_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> DbResult<Option<TurnSnapshotRange>> {
        self.with_conn(|conn| {
            let Some(session) = get_session_inner(conn, session_id)? else {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            };

            let mut stmt = conn.prepare(
                "SELECT id, type, data
                 FROM session_message
                 WHERE session_id = ?1
                 ORDER BY seq ASC",
            )?;
            let mut rows: Vec<(String, String, String)> = stmt
                .query_map(params![session_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            // Hide messages at or after a staged revert boundary.
            if let Some(ref revert) = session.revert
                && let Some(pos) = rows.iter().position(|(id, _, _)| id == &revert.message_id)
            {
                rows.truncate(pos);
            }

            let from_idx = if let Some(from_id) = from {
                rows.iter()
                    .position(|(id, _, _)| id == from_id)
                    .ok_or_else(|| DbError::MessageNotFound(from_id.to_owned()))?
            } else {
                let Some(idx) = rows.iter().rposition(|(_, ty, _)| ty == "user") else {
                    return Ok(None);
                };
                idx
            };

            let to_idx = if let Some(to_id) = to {
                let idx = rows
                    .iter()
                    .position(|(id, _, _)| id == to_id)
                    .ok_or_else(|| DbError::MessageNotFound(to_id.to_owned()))?;
                if idx < from_idx { from_idx } else { idx }
            } else {
                from_idx
            };

            let has_idle = rows.iter().any(|(_, ty, _)| ty == "idle");
            let range_start = if has_idle {
                rows[..from_idx]
                    .iter()
                    .rposition(|(_, ty, _)| ty == "idle")
                    .map_or(0, |idle_idx| idle_idx + 1)
            } else {
                from_idx
            };
            let range_end = if has_idle {
                rows[(to_idx + 1)..]
                    .iter()
                    .position(|(_, ty, _)| ty == "idle")
                    .map_or(rows.len(), |offset| to_idx + 1 + offset)
            } else {
                rows[(to_idx + 1)..]
                    .iter()
                    .position(|(_, ty, _)| ty == "user")
                    .map_or(rows.len(), |offset| to_idx + 1 + offset)
            };

            let mut start_tree: Option<String> = None;
            let mut end_tree: Option<String> = None;
            let mut files: Vec<String> = Vec::new();
            let mut seen = std::collections::HashSet::new();

            for (_, ty, raw) in &rows[range_start..range_end] {
                if ty != "assistant" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(raw) else {
                    continue;
                };
                let Some(snap_val) = val.get("snapshot") else {
                    continue;
                };
                let Ok(snap) = serde_json::from_value::<StepSnapshot>(snap_val.clone()) else {
                    continue;
                };
                if start_tree.is_none() {
                    start_tree = snap.start.filter(|s| !s.trim().is_empty());
                }
                end_tree = snap.end.filter(|s| !s.trim().is_empty());
                for file in snap.files.unwrap_or_default() {
                    if !file.trim().is_empty() && seen.insert(file.clone()) {
                        files.push(file);
                    }
                }
            }

            Ok(start_tree.map(|start| TurnSnapshotRange {
                start_tree: start,
                end_tree,
                files,
            }))
        })
    }

    /// Persists or clears the staged `revert` column on `session_v2`.
    pub fn set_session_revert(
        &self,
        session_id: &str,
        revert: Option<&SessionRevert>,
    ) -> DbResult<SessionInfo> {
        let now = now_millis();
        let revert_json = revert.map(serde_json::to_string).transpose()?;
        self.with_conn(|conn| {
            let changed = conn.execute(
                "UPDATE session_v2 SET revert = ?2, time_updated = ?3 WHERE id = ?1",
                params![session_id, revert_json, now],
            )?;
            if changed == 0 {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            }
            get_session_inner(conn, session_id)?
                .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))
        })
    }

    /// Atomically commits a staged session revert:
    /// - deletes all `session_message` / `session_part` rows at or after the staged boundary;
    /// - drops pending `session_inbox` items hidden by the revert;
    /// - detaches `metadata.nativeSessionID` and marks `metadata.nativeSessionDetached = true`
    ///   so any subsequent native CLI turn spawns a fresh upstream thread from the surviving history;
    /// - clears `session_v2.revert`.
    pub fn commit_session_revert(&self, session_id: &str) -> DbResult<Option<CommitRevertResult>> {
        let now = now_millis();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let Some(session) = get_session_inner(&tx, session_id)? else {
                return Err(DbError::SessionNotFound(session_id.to_owned()));
            };
            let Some(revert) = session.revert else {
                return Ok(None);
            };

            let boundary_seq: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                    params![session_id, revert.message_id],
                    |r| r.get(0),
                )
                .optional()?;

            let deleted_messages = if let Some(seq) = boundary_seq {
                tx.execute(
                    "DELETE FROM session_part
                     WHERE session_id = ?1
                       AND message_id IN (
                           SELECT id FROM session_message WHERE session_id = ?1 AND seq >= ?2
                       )",
                    params![session_id, seq],
                )?;
                tx.execute(
                    "DELETE FROM session_message WHERE session_id = ?1 AND seq >= ?2",
                    params![session_id, seq],
                )?
            } else {
                0
            };

            tx.execute(
                "DELETE FROM session_inbox WHERE session_id = ?1",
                params![session_id],
            )?;

            // Detach upstream native CLI session ID so Codex/Claude/Agy/DSH/Cursor/OpenCode
            // never resume a stale un-reverted upstream thread on the next turn, while retaining
            // ownership in `ownedNativeSessions` so external sync does not resurface it as a
            // duplicate `ses_ext_*` session.
            let mut meta = session.metadata.unwrap_or_else(|| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                let prev_source = obj
                    .remove("nativeSessionSource")
                    .and_then(|v| v.as_str().and_then(ExternalSourceApp::from_slug));
                if let Some(prev_nsid) = obj
                    .remove("nativeSessionID")
                    .and_then(|v| v.as_str().map(str::to_owned))
                {
                    record_owned_native_session(obj, prev_source, &prev_nsid);
                }
                obj.insert("nativeSessionDetached".to_owned(), Value::Bool(true));
            }
            let meta_json = serde_json::to_string(&meta)?;

            tx.execute(
                "UPDATE session_v2
                 SET revert = NULL, metadata = ?2, time_updated = ?3
                 WHERE id = ?1",
                params![session_id, meta_json, now],
            )?;
            tx.commit()?;

            Ok(Some(CommitRevertResult {
                boundary_message_id: revert.message_id,
                deleted_messages,
                metadata: Some(meta),
            }))
        })
    }

    /// Forks a session by copying projected history before `before_message_id` (or full active
    /// history when `before_message_id` is `None`) into a new independent session.
    ///
    /// Strips `nativeSessionID` and sets `nativeSessionDetached = true` on the fork so continuing
    /// the forked session starts a fresh upstream native CLI thread instead of mutating the parent's.
    pub fn fork_session(
        &self,
        source_session_id: &str,
        before_message_id: Option<&str>,
    ) -> DbResult<SessionInfo> {
        let now = now_millis();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let source = get_session_inner(&tx, source_session_id)?
                .ok_or_else(|| DbError::SessionNotFound(source_session_id.to_owned()))?;

            let (cutoff_seq, explicit_before): (Option<i64>, Option<String>) =
                if let Some(before_id) = before_message_id {
                    let seq: i64 = tx
                        .query_row(
                            "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                            params![source_session_id, before_id],
                            |r| r.get(0),
                        )
                        .optional()?
                        .ok_or_else(|| DbError::MessageNotFound(before_id.to_owned()))?;
                    (Some(seq), Some(before_id.to_owned()))
                } else if let Some(ref revert) = source.revert {
                    let seq: Option<i64> = tx
                        .query_row(
                            "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                            params![source_session_id, revert.message_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    (seq, seq.map(|_| revert.message_id.clone()))
                } else {
                    (None, None)
                };

            let rows: Vec<(String, String)> = if let Some(bound) = cutoff_seq {
                let mut stmt = tx.prepare(
                    "SELECT id, data
                     FROM session_message
                     WHERE session_id = ?1 AND seq < ?2
                     ORDER BY seq ASC",
                )?;
                stmt.query_map(params![source_session_id, bound], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                let mut stmt = tx.prepare(
                    "SELECT id, data
                     FROM session_message
                     WHERE session_id = ?1
                     ORDER BY seq ASC",
                )?;
                stmt.query_map(params![source_session_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut decoded_messages = Vec::with_capacity(rows.len());
            let mut last_source_id: Option<String> = None;
            for (msg_id, raw_json) in rows {
                if let Some(msg) = decode_stored_message(&tx, source_session_id, &msg_id, &raw_json)?
                {
                    last_source_id = Some(msg_id);
                    decoded_messages.push(msg);
                }
            }

            let fork_boundary = if let Some(bid) = explicit_before {
                Some(SessionForkBoundary::Before { message_id: bid })
            } else {
                last_source_id.map(|lid| SessionForkBoundary::Through { message_id: lid })
            };

            let new_id = format!("ses_{}", Uuid::new_v4().simple());
            let slug = format!("s-{}", &new_id[..new_id.len().min(12)]);
            let fork_title = source.title.as_deref().map(|t| {
                let trimmed = t.trim();
                if trimmed.is_empty() {
                    "Forked session".to_owned()
                } else if trimmed.ends_with(" (fork)") {
                    trimmed.to_owned()
                } else {
                    format!("{trimmed} (fork)")
                }
            });

            let mut meta = source.metadata.unwrap_or_else(|| json!({}));
            if let Some(obj) = meta.as_object_mut() {
                obj.remove("nativeSessionID");
                obj.remove("nativeSessionSource");
                obj.remove("ownedNativeSessions");
                obj.remove("externalID");
                obj.remove("filePath");
                obj.remove("syncedFileSize");
                obj.remove("syncedMtimeMs");
                obj.insert("nativeSessionDetached".to_owned(), Value::Bool(true));
            }
            let meta_json = serde_json::to_string(&meta)?;
            let model_json = source
                .model
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let permission_json = source
                .permissions
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let boundary_json = fork_boundary
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;

            tx.execute(
                "INSERT INTO session_v2 (
                    id, project_id, workspace_id, parent_id, fork_session_id, fork_boundary,
                    slug, directory, path, title, version, metadata, permission, agent, model,
                    time_created, time_updated, time_idle, idle_outcome, namespace
                ) VALUES (?1, ?2, NULL, NULL, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?14, 'succeeded', ?15)",
                params![
                    new_id,
                    source.project_id,
                    source_session_id,
                    boundary_json,
                    slug,
                    source.location.directory,
                    source.subpath,
                    fork_title,
                    env!("CARGO_PKG_VERSION"),
                    meta_json,
                    permission_json,
                    source.agent,
                    model_json,
                    now,
                    source.namespace,
                ],
            )?;

            for msg in decoded_messages {
                let mut val = serde_json::to_value(&msg)?;
                let new_msg_id = generate_ascending_message_id();
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("id".to_owned(), Value::String(new_msg_id));
                    obj.insert("sessionID".to_owned(), Value::String(new_id.clone()));
                }
                if let Ok(rewritten) = serde_json::from_value::<SessionMessage>(val) {
                    insert_message_in_tx(&tx, &new_id, &rewritten, now)?;
                }
            }

            let created = get_session_inner(&tx, &new_id)?
                .ok_or_else(|| DbError::SessionNotFound(new_id.clone()))?;
            tx.commit()?;
            Ok(created)
        })
    }
}

const SESSION_COLUMNS: &str = "
    id, project_id, workspace_id, parent_id, slug, directory, path, title,
    metadata, cost, tokens_input, tokens_output, tokens_reasoning,
    tokens_cache_read, tokens_cache_write, permission, agent, model,
    time_created, time_updated, time_busy, time_idle, time_viewed,
    idle_outcome, time_archived, revert, fork_session_id, fork_boundary,
    namespace
";

fn get_session_inner(conn: &Connection, session_id: &str) -> DbResult<Option<SessionInfo>> {
    let sql = format!("SELECT {SESSION_COLUMNS} FROM session_v2 WHERE id = ?1");
    conn.query_row(&sql, params![session_id], map_session_info_row)
        .optional()
        .map_err(DbError::from)
}

fn map_session_info_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionInfo> {
    let directory: String = row.get(5)?;
    let metadata_raw: Option<String> = row.get(8)?;
    let permission_raw: Option<String> = row.get(15)?;
    let model_raw: Option<String> = row.get(17)?;
    let outcome_raw: Option<String> = row.get(23)?;
    let revert_raw: Option<String> = row.get(25)?;
    let fork_session_id: Option<String> = row.get(26)?;
    let fork_boundary_raw: Option<String> = row.get(27)?;
    let namespace: Option<String> = row.get(28)?;

    let metadata: Option<Value> = metadata_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    let permissions: Option<Vec<PermissionRule>> = permission_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    let model: Option<ModelRef> = model_raw.as_deref().and_then(|raw| {
        serde_json::from_str::<ModelRef>(raw).ok().or_else(|| {
            // Backward compatibility with simple string model IDs stored by external sync.
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(ModelRef {
                    id: trimmed.to_owned(),
                    provider_id: "default".to_owned(),
                    variant: None,
                })
            }
        })
    });
    let revert: Option<SessionRevert> = revert_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok());
    let fork: Option<SessionForkRef> = fork_session_id.and_then(|sid| {
        let boundary = fork_boundary_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<SessionForkBoundary>(raw).ok())?;
        Some(SessionForkRef {
            session_id: sid,
            boundary,
        })
    });

    Ok(SessionInfo {
        id: row.get(0)?,
        project_id: row.get(1)?,
        namespace,
        parent_id: row.get(3)?,
        fork,
        slug: row.get(4)?,
        agent: row.get(16)?,
        model,
        cost: row.get(9)?,
        tokens: TokenUsage {
            input: u64::try_from(row.get::<_, i64>(10)?.max(0)).unwrap_or(0),
            output: u64::try_from(row.get::<_, i64>(11)?.max(0)).unwrap_or(0),
            reasoning: u64::try_from(row.get::<_, i64>(12)?.max(0)).unwrap_or(0),
            cache: TokenCacheUsage {
                read: u64::try_from(row.get::<_, i64>(13)?.max(0)).unwrap_or(0),
                write: u64::try_from(row.get::<_, i64>(14)?.max(0)).unwrap_or(0),
            },
        },
        outcome: outcome_raw.as_deref().and_then(SessionOutcome::from_db),
        time: SessionTime {
            created: row.get(18)?,
            updated: row.get(19)?,
            busy: row.get(20)?,
            idle: row.get(21)?,
            viewed: row.get(22)?,
            archived: row.get(24)?,
        },
        title: row.get(7)?,
        location: LocationRef { directory },
        subpath: row.get(6)?,
        metadata,
        permissions,
        revert,
    })
}

fn map_saved_permission_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PermissionSaved> {
    Ok(PermissionSaved {
        id: row.get(0)?,
        project_id: row.get(1)?,
        action: row.get(2)?,
        resource: row.get(3)?,
        time_created: row.get(4)?,
        time_updated: row.get(5)?,
    })
}

fn insert_message_in_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
    message: &SessionMessage,
    now: i64,
) -> DbResult<()> {
    let next_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM session_message WHERE session_id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    let data_json = serde_json::to_string(message)?;
    tx.execute(
        "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            message.id(),
            session_id,
            message.message_type(),
            next_seq,
            message.created_at(),
            now,
            data_json,
        ],
    )?;
    if let SessionMessage::Assistant { content, .. } = message {
        replace_assistant_parts_in_tx(tx, session_id, message.id(), content, now)?;
    }
    Ok(())
}

fn replace_assistant_parts_in_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
    message_id: &str,
    content: &[AssistantContent],
    now: i64,
) -> DbResult<()> {
    tx.execute(
        "DELETE FROM session_part WHERE message_id = ?1 AND session_id = ?2",
        params![message_id, session_id],
    )?;
    for (idx, part) in content.iter().enumerate() {
        let ordinal = i64::try_from(idx).unwrap_or(i64::MAX);
        let (part_type, call_id) = match part {
            AssistantContent::Text { .. } => ("text", None),
            AssistantContent::Reasoning { .. } => ("reasoning", None),
            AssistantContent::Tool { id, .. } => ("tool", Some(id.as_str())),
        };
        let part_json = serde_json::to_string(part)?;
        tx.execute(
            "INSERT INTO session_part (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
            params![message_id, session_id, ordinal, part_type, call_id, now, part_json],
        )?;
    }
    Ok(())
}

fn normalize_decoded_message(
    conn: &Connection,
    session_id: &str,
    message_id: &str,
    parsed: &mut SessionMessage,
) -> DbResult<()> {
    if let SessionMessage::Assistant {
        session_id: sid,
        content,
        time,
        ..
    } = parsed
    {
        if sid.is_empty() {
            session_id.clone_into(sid);
        }
        if content.is_empty() {
            *content = load_parts_for_message(conn, session_id, message_id)?;
        }
        // Ensure every tool block carries wire-required `time` (hydrating from legacy Rust
        // `state.started`/`state.completed` or the parent message timestamp when absent).
        for part in content.iter_mut() {
            if let AssistantContent::Tool {
                state,
                time: tool_time,
                ..
            } = part
                && tool_time.is_none()
            {
                let (ran, completed) = match state {
                    ToolCallState::Running { started, .. } => (*started, None),
                    ToolCallState::Completed {
                        started, completed, ..
                    }
                    | ToolCallState::Error {
                        started, completed, ..
                    } => (*started, *completed),
                    ToolCallState::Streaming { .. } => (None, None),
                };
                *tool_time = Some(ToolTime {
                    created: ran.unwrap_or(time.created),
                    ran,
                    completed,
                });
            }
        }
    }
    Ok(())
}

fn decode_stored_message(
    conn: &Connection,
    session_id: &str,
    message_id: &str,
    raw_json: &str,
) -> DbResult<Option<SessionMessage>> {
    if let Ok(mut parsed) = serde_json::from_str::<SessionMessage>(raw_json) {
        normalize_decoded_message(conn, session_id, message_id, &mut parsed)?;
        return Ok(Some(parsed));
    }

    // Legacy row compatibility: older TS `session_message.data` rows omitted `id`, `type`, and `sessionID`.
    let Ok(mut val) = serde_json::from_str::<Value>(raw_json) else {
        tracing::warn!(
            session_id,
            message_id,
            "skipping session_message row with invalid JSON"
        );
        return Ok(None);
    };
    let Some(obj) = val.as_object_mut() else {
        return Ok(None);
    };

    let row_meta: Option<(String, i64)> = conn
        .query_row(
            "SELECT type, time_created FROM session_message WHERE id = ?1",
            params![message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((msg_type, created)) = row_meta else {
        return Ok(None);
    };

    obj.entry("id".to_owned())
        .or_insert_with(|| Value::String(message_id.to_owned()));
    obj.entry("type".to_owned())
        .or_insert_with(|| Value::String(msg_type.clone()));
    obj.entry("sessionID".to_owned())
        .or_insert_with(|| Value::String(session_id.to_owned()));
    obj.entry("time".to_owned())
        .or_insert_with(|| serde_json::json!({ "created": created }));

    if msg_type == "assistant" && !obj.contains_key("content") {
        let parts = load_parts_for_message(conn, session_id, message_id)?;
        obj.insert(
            "content".to_owned(),
            serde_json::to_value(parts).unwrap_or_else(|_| Value::Array(Vec::new())),
        );
    }

    match serde_json::from_value::<SessionMessage>(val) {
        Ok(mut parsed) => {
            normalize_decoded_message(conn, session_id, message_id, &mut parsed)?;
            Ok(Some(parsed))
        }
        Err(err) => {
            tracing::warn!(
                session_id,
                message_id,
                msg_type = %msg_type,
                error = %err,
                "failed to decode stored session_message row"
            );
            Ok(None)
        }
    }
}

fn load_parts_for_message(
    conn: &Connection,
    session_id: &str,
    message_id: &str,
) -> DbResult<Vec<AssistantContent>> {
    let mut stmt = conn.prepare(
        "SELECT data
         FROM session_part
         WHERE session_id = ?1 AND message_id = ?2
         ORDER BY ordinal ASC",
    )?;
    let rows: Vec<String> = stmt
        .query_map(params![session_id, message_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut parts = Vec::with_capacity(rows.len());
    for raw in rows {
        if let Ok(part) = serde_json::from_str::<AssistantContent>(&raw) {
            parts.push(part);
        }
    }
    Ok(parts)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use pigu_schema::session::{CreatedTime, SessionMessage};
    use tempfile::TempDir;

    use super::*;
    use crate::OpenOptions;

    #[test]
    fn session_adopt_idempotent_inbox_and_atomic_delivery() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        // 1. Create session & verify reuse adopts existing session.
        let s1 = db
            .create_session(
                &SessionCreateInput {
                    id: Some("ses_fixed".into()),
                    title: Some("Original".into()),
                    ..SessionCreateInput::default()
                },
                "/tmp/work",
            )
            .unwrap();
        let s2 = db
            .create_session(
                &SessionCreateInput {
                    id: Some("ses_fixed".into()),
                    title: Some("Ignored Retry".into()),
                    ..SessionCreateInput::default()
                },
                "/tmp/other",
            )
            .unwrap();
        assert_eq!(s1.id, s2.id);
        assert_eq!(s2.title.as_deref(), Some("Original"));

        // 2. Enqueue user prompt with explicit ID, then retry -> idempotent (first wins).
        let first = db
            .enqueue_inbox(
                "ses_fixed",
                Some("msg_u1".into()),
                "user",
                &serde_json::json!({ "text": "hello" }),
                InboxDelivery::Steer,
            )
            .unwrap();
        assert!(matches!(first, EnqueueInboxOutcome::Enqueued(_)));

        let retry = db
            .enqueue_inbox(
                "ses_fixed",
                Some("msg_u1".into()),
                "user",
                &serde_json::json!({ "text": "different retry" }),
                InboxDelivery::Queue,
            )
            .unwrap();
        match retry {
            EnqueueInboxOutcome::AlreadyPending(item) => {
                assert_eq!(item.payload["text"], "hello");
                assert_eq!(item.delivery, InboxDelivery::Steer);
            }
            other => panic!("expected AlreadyPending, got {other:?}"),
        }

        // Cross-type reuse must conflict.
        assert!(matches!(
            db.enqueue_inbox(
                "ses_fixed",
                Some("msg_u1".into()),
                "synthetic",
                &serde_json::json!({ "text": "x" }),
                InboxDelivery::Steer,
            ),
            Err(DbError::InboxConflict { .. })
        ));

        // 3. Switch delivery mode before delivery.
        db.update_inbox_delivery("ses_fixed", "msg_u1", InboxDelivery::Queue)
            .unwrap();
        let pending = db.list_inbox("ses_fixed").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].delivery, InboxDelivery::Queue);

        // 4. Atomic delivery deletes inbox row AND inserts visible message in same tx.
        let user_msg = SessionMessage::User {
            id: "msg_u1".into(),
            session_id: "ses_fixed".into(),
            text: "hello".into(),
            files: Vec::new(),
            agents: None,
            skills: None,
            metadata: None,
            time: CreatedTime { created: 1000 },
        };
        assert!(
            db.deliver_inbox_item("ses_fixed", "msg_u1", Some(&user_msg))
                .unwrap()
        );
        assert_eq!(db.list_inbox("ses_fixed").unwrap().len(), 0);

        // Retrying same user ID after delivery reconciles idempotently without re-enqueuing.
        let post_delivery_retry = db
            .enqueue_inbox(
                "ses_fixed",
                Some("msg_u1".into()),
                "user",
                &serde_json::json!({ "text": "retried after delivery" }),
                InboxDelivery::Steer,
            )
            .unwrap();
        assert!(matches!(
            post_delivery_retry,
            EnqueueInboxOutcome::AlreadyDelivered { .. }
        ));
        assert_eq!(db.list_inbox("ses_fixed").unwrap().len(), 0);
    }

    #[test]
    fn context_window_starts_at_latest_completed_compaction_and_claims_recover() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let session = db
            .create_session(&SessionCreateInput::default(), "/tmp/repo")
            .unwrap();

        db.append_message(
            &session.id,
            &SessionMessage::User {
                id: "m1".into(),
                session_id: session.id.clone(),
                text: "old message".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: 1 },
            },
        )
        .unwrap();
        db.append_message(
            &session.id,
            &SessionMessage::Compaction {
                id: "m2".into(),
                session_id: session.id.clone(),
                status: "completed".into(),
                reason: "manual".into(),
                summary: "Compacted summary".into(),
                model: None,
                native: None,
                error: None,
                cost: None,
                tokens: None,
                metadata: None,
                time: CreatedTime { created: 2 },
            },
        )
        .unwrap();
        db.append_message(
            &session.id,
            &SessionMessage::User {
                id: "m3".into(),
                session_id: session.id.clone(),
                text: "new message".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: 3 },
            },
        )
        .unwrap();

        let ctx = db.load_session_context(&session.id).unwrap();
        assert_eq!(ctx.len(), 2);
        assert_eq!(ctx[0].id(), "m2");
        assert_eq!(ctx[1].id(), "m3");

        // Execution claim recovery
        assert_eq!(db.claim_session_execution(&session.id).unwrap(), 1);
        let claimed = db.list_claimed_top_level_sessions(3).unwrap();
        assert_eq!(claimed, vec![session.id.clone()]);

        db.release_session_execution(&session.id, SessionOutcome::Succeeded)
            .unwrap();
        assert_eq!(db.list_claimed_top_level_sessions(3).unwrap().len(), 0);

        // Saved permission CRUD
        let saved = db
            .upsert_saved_permission(&session.project_id, "shell", "cargo test*")
            .unwrap();
        assert_eq!(
            db.list_saved_permissions(&session.project_id)
                .unwrap()
                .len(),
            1
        );
        let updated = db
            .update_saved_permission(&saved.id, Some("shell"), Some("cargo *"))
            .unwrap();
        assert_eq!(updated.resource, "cargo *");
        assert!(db.remove_saved_permission(&saved.id).unwrap());
    }

    #[test]
    fn revert_commit_truncates_messages_detaches_native_session_and_fork_copies_prefix() {
        let dir = TempDir::new().unwrap();
        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();

        let id1 = generate_ascending_message_id();
        let id2 = generate_ascending_message_id();
        let id3 = generate_ascending_message_id();
        assert!(
            id1 < id2 && id2 < id3,
            "ascending IDs must sort monotonically"
        );

        let session = db
            .create_session(
                &SessionCreateInput {
                    title: Some("Revert Demo".into()),
                    metadata: Some(json!({
                        "source": "codex",
                        "externalID": "thread-ext-1",
                        "nativeSessionID": "thread-live-1",
                    })),
                    ..SessionCreateInput::default()
                },
                "/tmp/proj",
            )
            .unwrap();

        db.append_message(
            &session.id,
            &SessionMessage::User {
                id: id1.clone(),
                session_id: session.id.clone(),
                text: "turn 1".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: 10 },
            },
        )
        .unwrap();
        db.append_message(
            &session.id,
            &SessionMessage::User {
                id: id2.clone(),
                session_id: session.id.clone(),
                text: "turn 2".into(),
                files: Vec::new(),
                agents: None,
                skills: None,
                metadata: None,
                time: CreatedTime { created: 20 },
            },
        )
        .unwrap();
        db.append_message(
            &session.id,
            &SessionMessage::Assistant {
                id: id3.clone(),
                session_id: session.id.clone(),
                agent: "build".into(),
                model: ModelRef {
                    provider_id: "local".into(),
                    id: "codex/gpt-6.2-sol".into(),
                    variant: None,
                },
                content: vec![AssistantContent::Text {
                    text: "edited foo.rs".into(),
                    native: None,
                    created: Some(21),
                    completed: Some(22),
                }],
                snapshot: Some(json!({
                    "start": "1111111111111111111111111111111111111111",
                    "end": "2222222222222222222222222222222222222222",
                    "files": ["src/foo.rs"]
                })),
                finish: Some("stop".into()),
                raw_finish: None,
                native: None,
                error: None,
                retry: None,
                metadata: None,
                cost: 0.0,
                tokens: TokenUsage::default(),
                time: pigu_schema::session::AssistantTime {
                    created: 21,
                    streamed: Some(22),
                    completed: Some(22),
                },
            },
        )
        .unwrap();

        // Fork before turn 2 copies only turn 1 and detaches native session ID.
        let forked = db.fork_session(&session.id, Some(&id2)).unwrap();
        assert_eq!(forked.title.as_deref(), Some("Revert Demo (fork)"));
        assert_eq!(
            forked.fork.as_ref().map(|f| f.session_id.as_str()),
            Some(session.id.as_str())
        );
        let fork_meta = forked.metadata.unwrap();
        assert!(fork_meta.get("nativeSessionID").is_none());
        assert!(fork_meta.get("nativeSessionSource").is_none());
        assert!(fork_meta.get("ownedNativeSessions").is_none());
        assert_eq!(fork_meta["nativeSessionDetached"], json!(true));
        let (fork_msgs, _) = db.list_messages(&forked.id, 10, 0, false).unwrap();
        assert_eq!(fork_msgs.len(), 1);

        // Plan revert files at turn 2 boundary.
        let planned = db.plan_revert_files(&session.id, &id2).unwrap();
        assert_eq!(
            planned.get("src/foo.rs").map(String::as_str),
            Some("1111111111111111111111111111111111111111")
        );

        // Stage revert and verify context hides boundary and later messages.
        let staged_revert = SessionRevert {
            message_id: id2.clone(),
            part_id: None,
            snapshot: Some("3333333333333333333333333333333333333333".into()),
            files: Some(Vec::new()),
        };
        let staged = db
            .set_session_revert(&session.id, Some(&staged_revert))
            .unwrap();
        assert_eq!(
            staged.revert.as_ref().map(|r| r.message_id.as_str()),
            Some(id2.as_str())
        );
        let ctx_staged = db.load_session_context(&session.id).unwrap();
        assert_eq!(ctx_staged.len(), 1);
        assert_eq!(ctx_staged[0].id(), id1);

        // Commit revert truncates turn 2 + assistant, detaches nativeSessionID,
        // and retains ownership in ownedNativeSessions so external sync won't resurrect it.
        let committed = db.commit_session_revert(&session.id).unwrap().unwrap();
        assert_eq!(committed.boundary_message_id, id2);
        assert_eq!(committed.deleted_messages, 2);
        let after = db.get_session(&session.id).unwrap().unwrap();
        assert!(after.revert.is_none());
        let after_meta = after.metadata.unwrap();
        assert!(after_meta.get("nativeSessionID").is_none());
        assert_eq!(after_meta["nativeSessionDetached"], json!(true));
        let owned_list = after_meta["ownedNativeSessions"].as_array().unwrap();
        assert!(
            owned_list
                .iter()
                .any(|item| item["sessionId"] == json!("thread-live-1")),
            "detached nativeSessionID must stay recorded in ownedNativeSessions"
        );
        let (owned_ids, _) = db.list_owned_external_child_refs().unwrap();
        assert!(
            !owned_ids.is_empty(),
            "reverted upstream thread must stay owned so external sync skips it"
        );
        let (remaining, _) = db.list_messages(&session.id, 10, 0, false).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id(), id1);
    }
}
