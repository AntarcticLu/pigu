//! Asynchronous persistence abstraction ([`SessionStore`]) for [`crate::SessionEngine`] and the
//! default SQLite adapter ([`SqliteSessionStore`]) backed by [`PiguDb`].

use std::collections::{BTreeMap, HashSet};

use async_trait::async_trait;
use pigu_db::{
    CommitRevertResult, DbError, DbResult, EnqueueInboxOutcome, ExternalSessionUpsert, PiguDb,
    SessionListFilter, TurnSnapshotRange,
};
use pigu_schema::permission::PermissionSaved;
use pigu_schema::provider::ModelRef;
use pigu_schema::session::{
    InboxDelivery, SessionCreateInput, SessionInboxItem, SessionInfo, SessionMessage,
    SessionOutcome, SessionRevert, SessionUpdateInput, TokenUsage,
};
use serde_json::Value;

/// Asynchronous persistence contract for [`crate::SessionEngine`].
///
/// Embedded server hosts (e.g. `GaussDB`, `PostgreSQL`, or in-memory test stores) implement the
/// 18 core session/message/inbox/claim methods; desktop-only and optional capabilities (external
/// CLI synchronization, shadow-Git revert planning, media blobs, saved permissions, forks) provide
/// default no-op / unsupported implementations and may be overridden as needed.
#[async_trait]
pub trait SessionStore: Send + Sync {
    // ── Core required session lifecycle ───────────────────────────────────────────────────────

    /// Creates a new session (or adopts an existing session if `input.id` already exists).
    async fn create_session(
        &self,
        input: &SessionCreateInput,
        fallback_directory: &str,
    ) -> DbResult<SessionInfo>;

    /// Fetches one session by ID, returning `Ok(None)` when absent.
    async fn get_session(&self, session_id: &str) -> DbResult<Option<SessionInfo>>;

    /// Lists sessions matching `filter`, returning `(items, has_more)`.
    async fn list_sessions_full(
        &self,
        filter: &SessionListFilter,
    ) -> DbResult<(Vec<SessionInfo>, bool)>;

    /// Applies a partial metadata/title/archive/pin update to `session_id`.
    async fn update_session(
        &self,
        session_id: &str,
        patch: &SessionUpdateInput,
    ) -> DbResult<SessionInfo>;

    /// Deletes the listed session IDs and returns the number of deleted sessions.
    async fn remove_sessions(&self, session_ids: &[String]) -> DbResult<usize>;

    /// Atomically adds `cost_delta` and `usage` to `session_id`, returning updated cumulative totals.
    async fn record_session_usage(
        &self,
        session_id: &str,
        cost_delta: f64,
        usage: TokenUsage,
    ) -> DbResult<(f64, TokenUsage)>;

    // ── Core required messages & context ──────────────────────────────────────────────────────

    /// Appends a new projected [`SessionMessage`] to `session_id`.
    async fn append_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()>;

    /// Updates an existing projected [`SessionMessage`] in place.
    async fn update_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()>;

    /// Fetches one message by ID within `session_id`.
    async fn get_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> DbResult<Option<SessionMessage>>;

    /// Lists messages for `session_id` with offset pagination, returning `(items, has_more)`.
    async fn list_messages(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
    ) -> DbResult<(Vec<SessionMessage>, bool)>;

    /// Loads the active context window (after the latest completed compaction boundary) in order.
    async fn load_session_context(&self, session_id: &str) -> DbResult<Vec<SessionMessage>>;

    // ── Core required durable inbox ───────────────────────────────────────────────────────────

    /// Idempotently admits an inbox item (`user`, `synthetic`, `compaction`, `move`).
    async fn enqueue_inbox(
        &self,
        session_id: &str,
        id: Option<String>,
        item_type: &str,
        payload: &Value,
        delivery: InboxDelivery,
    ) -> DbResult<EnqueueInboxOutcome>;

    /// Lists all unconsumed inbox items for `session_id` in enqueue order.
    async fn list_inbox(&self, session_id: &str) -> DbResult<Vec<SessionInboxItem>>;

    /// Consumes `inbox_id` and optionally inserts its projected visible message atomically.
    async fn deliver_inbox_item(
        &self,
        session_id: &str,
        inbox_id: &str,
        visible_message: Option<&SessionMessage>,
    ) -> DbResult<bool>;

    /// Removes an unconsumed inbox item before delivery, returning `true` when deleted.
    async fn cancel_inbox_item(&self, session_id: &str, inbox_id: &str) -> DbResult<bool>;

    /// Changes delivery mode (`steer` <-> `queue`) of a pending inbox item.
    async fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> DbResult<()>;

    // ── Core required execution claim markers ─────────────────────────────────────────────────

    /// Marks `session_id` as actively executing and returns the incremented recovery attempt count.
    async fn claim_session_execution(&self, session_id: &str) -> DbResult<u32>;

    /// Releases the execution marker and records the terminal [`SessionOutcome`].
    async fn release_session_execution(
        &self,
        session_id: &str,
        outcome: SessionOutcome,
    ) -> DbResult<()>;

    // ── Optional capabilities (with safe defaults for lightweight server stores) ──────────────

    /// Lists messages with optional keyset cursor pagination; defaults to [`Self::list_messages`].
    async fn list_messages_with_cursor(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
        _anchor_message_id: Option<&str>,
        _direction: Option<&str>,
    ) -> DbResult<(Vec<SessionMessage>, bool)> {
        self.list_messages(session_id, limit, offset, descending)
            .await
    }

    /// Returns `(session_id, directory)` pairs for `session_id` and its descendants.
    async fn list_session_tree_ids(&self, session_id: &str) -> DbResult<Vec<(String, String)>> {
        match self.get_session(session_id).await? {
            Some(session) => Ok(vec![(session.id, session.location.directory)]),
            None => Ok(Vec::new()),
        }
    }

    /// Switches the active agent on `session_id`, returning the previous agent ID if any.
    async fn set_session_agent(&self, _session_id: &str, _agent: &str) -> DbResult<Option<String>> {
        Err(DbError::Unsupported("set_session_agent"))
    }

    /// Switches the active model on `session_id`, returning the previous model if any.
    async fn set_session_model(
        &self,
        _session_id: &str,
        _model: &ModelRef,
    ) -> DbResult<Option<ModelRef>> {
        Err(DbError::Unsupported("set_session_model"))
    }

    /// Records the last viewed idle watermark on `session_id`.
    async fn mark_session_viewed(&self, _session_id: &str, _idle_watermark: i64) -> DbResult<()> {
        Ok(())
    }

    /// Moves `session_id` to a new workspace directory.
    async fn move_session_directory(
        &self,
        _session_id: &str,
        _directory: &str,
    ) -> DbResult<SessionInfo> {
        Err(DbError::Unsupported("move_session_directory"))
    }

    /// Forks `source_session_id` up to `before_message_id` into a new session.
    async fn fork_session(
        &self,
        _source_session_id: &str,
        _before_message_id: Option<&str>,
    ) -> DbResult<SessionInfo> {
        Err(DbError::Unsupported("fork_session"))
    }

    /// Sets or clears a staged rollback marker on `session_id`.
    async fn set_session_revert(
        &self,
        _session_id: &str,
        _revert: Option<&SessionRevert>,
    ) -> DbResult<SessionInfo> {
        Err(DbError::Unsupported("set_session_revert"))
    }

    /// Permanently commits a staged revert, truncating messages at/after the boundary.
    async fn commit_session_revert(
        &self,
        _session_id: &str,
    ) -> DbResult<Option<CommitRevertResult>> {
        Ok(None)
    }

    /// Lists claimed top-level sessions eligible for startup crash recovery.
    async fn list_claimed_top_level_sessions(&self, _max_attempts: u32) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// Lists claimed top-level sessions that exceeded `max_attempts`.
    async fn list_exhausted_claimed_top_level_sessions(
        &self,
        _max_attempts: u32,
    ) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// Lists claimed child sessions needing interrupted settlement after crash.
    async fn list_claimed_child_sessions(&self) -> DbResult<Vec<String>> {
        Ok(Vec::new())
    }

    /// Lists persisted "always allow" permission rules for `project_id`.
    async fn list_saved_permissions(&self, _project_id: &str) -> DbResult<Vec<PermissionSaved>> {
        Ok(Vec::new())
    }

    /// Inserts or updates a persisted "always allow" permission rule.
    async fn upsert_saved_permission(
        &self,
        _project_id: &str,
        _action: &str,
        _resource: &str,
    ) -> DbResult<PermissionSaved> {
        Err(DbError::Unsupported("upsert_saved_permission"))
    }

    /// Returns `true` when [`Self::put_blob`] / [`Self::get_blob`] persist content-addressed
    /// binary media blobs. Stores using the default no-op implementation return `false` so
    /// inline `data:` attachments are preserved verbatim instead of rewritten to `media:<hash>`.
    fn supports_blobs(&self) -> bool {
        false
    }

    /// Stores a content-addressed binary media blob (`media:<sha256>`).
    async fn put_blob(
        &self,
        _hash: &str,
        _mime: &str,
        _data: &[u8],
        _width: Option<u32>,
        _height: Option<u32>,
    ) -> DbResult<()> {
        Ok(())
    }

    /// Retrieves a content-addressed binary media blob by SHA-256 hash.
    async fn get_blob(&self, _hash: &str) -> DbResult<Option<(String, Vec<u8>)>> {
        Ok(None)
    }

    /// Imports or refreshes an external desktop CLI session snapshot.
    async fn upsert_external_session(&self, _item: &ExternalSessionUpsert) -> DbResult<bool> {
        Ok(false)
    }

    /// Lists external CLI child session references owned by native Pigu sessions.
    async fn list_owned_external_child_refs(&self) -> DbResult<(HashSet<String>, HashSet<String>)> {
        Ok((HashSet::new(), HashSet::new()))
    }

    /// Prunes duplicate external CLI session rows already linked to native Pigu sessions.
    async fn prune_owned_external_duplicate_sessions(
        &self,
        _owned_ids: &HashSet<String>,
        _owned_paths: &HashSet<String>,
    ) -> DbResult<Vec<(String, String)>> {
        Ok(Vec::new())
    }

    /// Resolves shadow-Git snapshot tree range for diff computation.
    async fn resolve_turn_snapshot_range(
        &self,
        _session_id: &str,
        _from: Option<&str>,
        _to: Option<&str>,
    ) -> DbResult<Option<TurnSnapshotRange>> {
        Ok(None)
    }

    /// Computes per-file pre-revert shadow-Git trees for a staged file rollback.
    async fn plan_revert_files(
        &self,
        _session_id: &str,
        _boundary_message_id: &str,
    ) -> DbResult<BTreeMap<String, String>> {
        Ok(BTreeMap::new())
    }
}

/// Default [`SessionStore`] adapter wrapping Pigu's local SQLite [`PiguDb`] via
/// `tokio::task::spawn_blocking` so SQLite locks never stall the Tokio async executor.
#[derive(Clone)]
pub struct SqliteSessionStore {
    db: PiguDb,
}

impl SqliteSessionStore {
    /// Wraps `db` in an async [`SessionStore`] adapter.
    #[must_use]
    pub const fn new(db: PiguDb) -> Self {
        Self { db }
    }

    /// Returns a reference to the underlying [`PiguDb`].
    #[must_use]
    pub const fn db(&self) -> &PiguDb {
        &self.db
    }

    async fn run_blocking<T, F>(&self, op: F) -> DbResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&PiguDb) -> DbResult<T> + Send + 'static,
    {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || op(&db))
            .await
            .map_err(|err| DbError::Backend(format!("sqlite worker task failed: {err}")))?
    }
}

#[async_trait]
impl SessionStore for SqliteSessionStore {
    async fn create_session(
        &self,
        input: &SessionCreateInput,
        fallback_directory: &str,
    ) -> DbResult<SessionInfo> {
        let input = input.clone();
        let fallback = fallback_directory.to_owned();
        self.run_blocking(move |db| db.create_session(&input, &fallback))
            .await
    }

    async fn get_session(&self, session_id: &str) -> DbResult<Option<SessionInfo>> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.get_session(&sid)).await
    }

    async fn list_sessions_full(
        &self,
        filter: &SessionListFilter,
    ) -> DbResult<(Vec<SessionInfo>, bool)> {
        let filter = filter.clone();
        self.run_blocking(move |db| db.list_sessions_full(&filter))
            .await
    }

    async fn update_session(
        &self,
        session_id: &str,
        patch: &SessionUpdateInput,
    ) -> DbResult<SessionInfo> {
        let sid = session_id.to_owned();
        let patch = patch.clone();
        self.run_blocking(move |db| db.update_session(&sid, &patch))
            .await
    }

    async fn remove_sessions(&self, session_ids: &[String]) -> DbResult<usize> {
        let ids = session_ids.to_vec();
        self.run_blocking(move |db| db.remove_sessions(&ids)).await
    }

    async fn record_session_usage(
        &self,
        session_id: &str,
        cost_delta: f64,
        usage: TokenUsage,
    ) -> DbResult<(f64, TokenUsage)> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.record_session_usage(&sid, cost_delta, usage))
            .await
    }

    async fn append_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()> {
        let sid = session_id.to_owned();
        let message = message.clone();
        self.run_blocking(move |db| db.append_message(&sid, &message))
            .await
    }

    async fn update_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()> {
        let sid = session_id.to_owned();
        let message = message.clone();
        self.run_blocking(move |db| db.update_message(&sid, &message))
            .await
    }

    async fn get_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> DbResult<Option<SessionMessage>> {
        let sid = session_id.to_owned();
        let mid = message_id.to_owned();
        self.run_blocking(move |db| db.get_message(&sid, &mid))
            .await
    }

    async fn list_messages(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
    ) -> DbResult<(Vec<SessionMessage>, bool)> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.list_messages(&sid, limit, offset, descending))
            .await
    }

    async fn load_session_context(&self, session_id: &str) -> DbResult<Vec<SessionMessage>> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.load_session_context(&sid))
            .await
    }

    async fn enqueue_inbox(
        &self,
        session_id: &str,
        id: Option<String>,
        item_type: &str,
        payload: &Value,
        delivery: InboxDelivery,
    ) -> DbResult<EnqueueInboxOutcome> {
        let sid = session_id.to_owned();
        let kind = item_type.to_owned();
        let payload = payload.clone();
        self.run_blocking(move |db| db.enqueue_inbox(&sid, id, &kind, &payload, delivery))
            .await
    }

    async fn list_inbox(&self, session_id: &str) -> DbResult<Vec<SessionInboxItem>> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.list_inbox(&sid)).await
    }

    async fn deliver_inbox_item(
        &self,
        session_id: &str,
        inbox_id: &str,
        visible_message: Option<&SessionMessage>,
    ) -> DbResult<bool> {
        let sid = session_id.to_owned();
        let iid = inbox_id.to_owned();
        let visible = visible_message.cloned();
        self.run_blocking(move |db| db.deliver_inbox_item(&sid, &iid, visible.as_ref()))
            .await
    }

    async fn cancel_inbox_item(&self, session_id: &str, inbox_id: &str) -> DbResult<bool> {
        let sid = session_id.to_owned();
        let iid = inbox_id.to_owned();
        self.run_blocking(move |db| db.cancel_inbox_item(&sid, &iid))
            .await
    }

    async fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> DbResult<()> {
        let sid = session_id.to_owned();
        let iid = inbox_id.to_owned();
        self.run_blocking(move |db| db.update_inbox_delivery(&sid, &iid, delivery))
            .await
    }

    async fn claim_session_execution(&self, session_id: &str) -> DbResult<u32> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.claim_session_execution(&sid))
            .await
    }

    async fn release_session_execution(
        &self,
        session_id: &str,
        outcome: SessionOutcome,
    ) -> DbResult<()> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.release_session_execution(&sid, outcome))
            .await
    }

    async fn list_messages_with_cursor(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
        anchor_message_id: Option<&str>,
        direction: Option<&str>,
    ) -> DbResult<(Vec<SessionMessage>, bool)> {
        let sid = session_id.to_owned();
        let anchor = anchor_message_id.map(ToOwned::to_owned);
        let dir = direction.map(ToOwned::to_owned);
        self.run_blocking(move |db| {
            db.list_messages_with_cursor(
                &sid,
                limit,
                offset,
                descending,
                anchor.as_deref(),
                dir.as_deref(),
            )
        })
        .await
    }

    async fn list_session_tree_ids(&self, session_id: &str) -> DbResult<Vec<(String, String)>> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.list_session_tree_ids(&sid))
            .await
    }

    async fn set_session_agent(&self, session_id: &str, agent: &str) -> DbResult<Option<String>> {
        let sid = session_id.to_owned();
        let agent = agent.to_owned();
        self.run_blocking(move |db| db.set_session_agent(&sid, &agent))
            .await
    }

    async fn set_session_model(
        &self,
        session_id: &str,
        model: &ModelRef,
    ) -> DbResult<Option<ModelRef>> {
        let sid = session_id.to_owned();
        let model = model.clone();
        self.run_blocking(move |db| db.set_session_model(&sid, &model))
            .await
    }

    async fn mark_session_viewed(&self, session_id: &str, idle_watermark: i64) -> DbResult<()> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.mark_session_viewed(&sid, idle_watermark))
            .await
    }

    async fn move_session_directory(
        &self,
        session_id: &str,
        directory: &str,
    ) -> DbResult<SessionInfo> {
        let sid = session_id.to_owned();
        let dir = directory.to_owned();
        self.run_blocking(move |db| db.move_session_directory(&sid, &dir))
            .await
    }

    async fn fork_session(
        &self,
        source_session_id: &str,
        before_message_id: Option<&str>,
    ) -> DbResult<SessionInfo> {
        let sid = source_session_id.to_owned();
        let before = before_message_id.map(ToOwned::to_owned);
        self.run_blocking(move |db| db.fork_session(&sid, before.as_deref()))
            .await
    }

    async fn set_session_revert(
        &self,
        session_id: &str,
        revert: Option<&SessionRevert>,
    ) -> DbResult<SessionInfo> {
        let sid = session_id.to_owned();
        let revert = revert.cloned();
        self.run_blocking(move |db| db.set_session_revert(&sid, revert.as_ref()))
            .await
    }

    async fn commit_session_revert(
        &self,
        session_id: &str,
    ) -> DbResult<Option<CommitRevertResult>> {
        let sid = session_id.to_owned();
        self.run_blocking(move |db| db.commit_session_revert(&sid))
            .await
    }

    async fn list_claimed_top_level_sessions(&self, max_attempts: u32) -> DbResult<Vec<String>> {
        self.run_blocking(move |db| db.list_claimed_top_level_sessions(max_attempts))
            .await
    }

    async fn list_exhausted_claimed_top_level_sessions(
        &self,
        max_attempts: u32,
    ) -> DbResult<Vec<String>> {
        self.run_blocking(move |db| db.list_exhausted_claimed_top_level_sessions(max_attempts))
            .await
    }

    async fn list_claimed_child_sessions(&self) -> DbResult<Vec<String>> {
        self.run_blocking(PiguDb::list_claimed_child_sessions).await
    }

    async fn list_saved_permissions(&self, project_id: &str) -> DbResult<Vec<PermissionSaved>> {
        let pid = project_id.to_owned();
        self.run_blocking(move |db| db.list_saved_permissions(&pid))
            .await
    }

    async fn upsert_saved_permission(
        &self,
        project_id: &str,
        action: &str,
        resource: &str,
    ) -> DbResult<PermissionSaved> {
        let pid = project_id.to_owned();
        let action = action.to_owned();
        let resource = resource.to_owned();
        self.run_blocking(move |db| db.upsert_saved_permission(&pid, &action, &resource))
            .await
    }

    fn supports_blobs(&self) -> bool {
        true
    }

    async fn put_blob(
        &self,
        hash: &str,
        mime: &str,
        data: &[u8],
        width: Option<u32>,
        height: Option<u32>,
    ) -> DbResult<()> {
        let hash = hash.to_owned();
        let mime = mime.to_owned();
        let data = data.to_vec();
        self.run_blocking(move |db| db.put_blob(&hash, &mime, &data, width, height))
            .await
    }

    async fn get_blob(&self, hash: &str) -> DbResult<Option<(String, Vec<u8>)>> {
        let hash = hash.to_owned();
        self.run_blocking(move |db| db.get_blob(&hash)).await
    }

    async fn upsert_external_session(&self, item: &ExternalSessionUpsert) -> DbResult<bool> {
        let item = item.clone();
        self.run_blocking(move |db| db.upsert_external_session(&item))
            .await
    }

    async fn list_owned_external_child_refs(&self) -> DbResult<(HashSet<String>, HashSet<String>)> {
        self.run_blocking(PiguDb::list_owned_external_child_refs)
            .await
    }

    async fn prune_owned_external_duplicate_sessions(
        &self,
        owned_ids: &HashSet<String>,
        owned_paths: &HashSet<String>,
    ) -> DbResult<Vec<(String, String)>> {
        let owned_ids = owned_ids.clone();
        let owned_paths = owned_paths.clone();
        self.run_blocking(move |db| {
            db.prune_owned_external_duplicate_sessions(&owned_ids, &owned_paths)
        })
        .await
    }

    async fn resolve_turn_snapshot_range(
        &self,
        session_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> DbResult<Option<TurnSnapshotRange>> {
        let sid = session_id.to_owned();
        let from = from.map(ToOwned::to_owned);
        let to = to.map(ToOwned::to_owned);
        self.run_blocking(move |db| {
            db.resolve_turn_snapshot_range(&sid, from.as_deref(), to.as_deref())
        })
        .await
    }

    async fn plan_revert_files(
        &self,
        session_id: &str,
        boundary_message_id: &str,
    ) -> DbResult<BTreeMap<String, String>> {
        let sid = session_id.to_owned();
        let boundary = boundary_message_id.to_owned();
        self.run_blocking(move |db| db.plan_revert_files(&sid, &boundary))
            .await
    }
}
