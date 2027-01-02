//! Pure Pigu SQLite DDL schema (column-compatible with migrated legacy databases).

use rusqlite::Connection;

use crate::error::DbResult;

const SCHEMA_SQL: &str = r"
CREATE TABLE IF NOT EXISTS pigu_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS project (
    id TEXT PRIMARY KEY,
    worktree TEXT NOT NULL,
    vcs TEXT,
    name TEXT,
    icon_url TEXT,
    icon_url_override TEXT,
    icon_color TEXT,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    time_initialized INTEGER,
    time_active INTEGER DEFAULT 0 NOT NULL,
    time_archived INTEGER,
    sandboxes TEXT NOT NULL,
    commands TEXT
);

CREATE TABLE IF NOT EXISTS worktree (
    project_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    strategy TEXT,
    time_created INTEGER NOT NULL,
    CONSTRAINT worktree_pk PRIMARY KEY (project_id, directory),
    CONSTRAINT fk_worktree_project_id FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS kv (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS permission (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    action TEXT NOT NULL,
    resource TEXT NOT NULL,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    CONSTRAINT fk_permission_project_id FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS permission_project_action_resource_idx
    ON permission (project_id, action, resource);

CREATE TABLE IF NOT EXISTS credential (
    id TEXT PRIMARY KEY,
    integration_id TEXT,
    label TEXT NOT NULL,
    value TEXT NOT NULL,
    connector_id TEXT,
    method_id TEXT,
    active INTEGER,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS workspace (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    binding TEXT,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS session_v2 (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    workspace_id TEXT,
    parent_id TEXT,
    fork_session_id TEXT,
    fork_boundary TEXT,
    slug TEXT NOT NULL,
    directory TEXT NOT NULL,
    path TEXT,
    title TEXT,
    version TEXT NOT NULL,
    share_url TEXT,
    summary_additions INTEGER,
    summary_deletions INTEGER,
    summary_files INTEGER,
    summary_diffs TEXT,
    metadata TEXT,
    cost REAL DEFAULT 0 NOT NULL,
    tokens_input INTEGER DEFAULT 0 NOT NULL,
    tokens_output INTEGER DEFAULT 0 NOT NULL,
    tokens_reasoning INTEGER DEFAULT 0 NOT NULL,
    tokens_cache_read INTEGER DEFAULT 0 NOT NULL,
    tokens_cache_write INTEGER DEFAULT 0 NOT NULL,
    revert TEXT,
    permission TEXT,
    agent TEXT,
    model TEXT,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    time_idle INTEGER,
    time_viewed INTEGER,
    idle_outcome TEXT,
    time_compacting INTEGER,
    time_archived INTEGER,
    time_suspended INTEGER,
    resume_attempts INTEGER DEFAULT 0 NOT NULL,
    time_busy INTEGER,
    namespace TEXT,
    CONSTRAINT fk_session_v2_project_id FOREIGN KEY (project_id) REFERENCES project(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS session_v2_project_idx ON session_v2 (project_id);
CREATE INDEX IF NOT EXISTS session_v2_workspace_idx ON session_v2 (workspace_id);
CREATE INDEX IF NOT EXISTS session_v2_parent_idx ON session_v2 (parent_id);

CREATE TABLE IF NOT EXISTS session_inbox (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    type TEXT NOT NULL,
    payload TEXT NOT NULL,
    delivery TEXT NOT NULL,
    enqueued_seq INTEGER NOT NULL,
    time_created INTEGER NOT NULL,
    CONSTRAINT fk_session_inbox_session_id FOREIGN KEY (session_id) REFERENCES session_v2(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS session_inbox_session_delivery_seq_idx
    ON session_inbox (session_id, delivery, enqueued_seq);
CREATE UNIQUE INDEX IF NOT EXISTS session_inbox_session_enqueued_seq_idx
    ON session_inbox (session_id, enqueued_seq);

CREATE TABLE IF NOT EXISTS session_message (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    type TEXT NOT NULL,
    seq INTEGER NOT NULL,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    data TEXT NOT NULL,
    CONSTRAINT fk_session_message_session_id FOREIGN KEY (session_id) REFERENCES session_v2(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS session_message_session_seq_idx ON session_message (session_id, seq);
CREATE INDEX IF NOT EXISTS session_message_session_type_seq_idx ON session_message (session_id, type, seq);
CREATE INDEX IF NOT EXISTS session_message_session_time_created_id_idx
    ON session_message (session_id, time_created, id);
CREATE INDEX IF NOT EXISTS session_message_time_created_idx ON session_message (time_created);

CREATE TABLE IF NOT EXISTS session_part (
    message_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    type TEXT NOT NULL,
    call_id TEXT,
    time_created INTEGER NOT NULL,
    time_updated INTEGER NOT NULL,
    data TEXT NOT NULL,
    CONSTRAINT session_part_pk PRIMARY KEY (message_id, ordinal),
    CONSTRAINT fk_session_part_message_id FOREIGN KEY (message_id) REFERENCES session_message(id) ON DELETE CASCADE,
    CONSTRAINT fk_session_part_session_id FOREIGN KEY (session_id) REFERENCES session_v2(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS session_part_session_message_idx
    ON session_part (session_id, message_id, ordinal);

CREATE TABLE IF NOT EXISTS blob (
    hash TEXT PRIMARY KEY,
    mime TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    width INTEGER,
    height INTEGER,
    data BLOB NOT NULL,
    time_created INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS blob_ref (
    session_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    hash TEXT NOT NULL,
    seq INTEGER NOT NULL,
    CONSTRAINT blob_ref_pk PRIMARY KEY (session_id, message_id, hash),
    CONSTRAINT fk_blob_ref_session_id FOREIGN KEY (session_id) REFERENCES session_v2(id) ON DELETE CASCADE,
    CONSTRAINT fk_blob_ref_hash FOREIGN KEY (hash) REFERENCES blob(hash) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS blob_ref_hash_idx ON blob_ref (hash);
CREATE INDEX IF NOT EXISTS blob_ref_session_seq_idx ON blob_ref (session_id, seq);

CREATE TABLE IF NOT EXISTS event_sequence (
    aggregate_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    owner_id TEXT
);

CREATE TABLE IF NOT EXISTS event (
    id TEXT PRIMARY KEY,
    aggregate_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    created INTEGER DEFAULT 0 NOT NULL,
    type TEXT NOT NULL,
    data TEXT NOT NULL,
    CONSTRAINT fk_event_aggregate_id FOREIGN KEY (aggregate_id) REFERENCES event_sequence(aggregate_id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS event_aggregate_seq_idx ON event (aggregate_id, seq);
CREATE INDEX IF NOT EXISTS event_aggregate_type_seq_idx ON event (aggregate_id, type, seq);
";

/// Applies connection pragmas and ensures all Pigu tables and indexes exist.
pub fn init_schema(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(SCHEMA_SQL)?;
    ensure_session_v2_namespace_column(conn)?;
    Ok(())
}

/// Idempotently adds `session_v2.namespace` and its index to existing databases created prior to v1.3.
fn ensure_session_v2_namespace_column(conn: &Connection) -> DbResult<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(session_v2)")?;
    let mut has_namespace = false;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for col in rows {
        if col?.eq_ignore_ascii_case("namespace") {
            has_namespace = true;
            break;
        }
    }
    if !has_namespace {
        conn.execute("ALTER TABLE session_v2 ADD COLUMN namespace TEXT", [])?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS session_v2_namespace_idx ON session_v2 (namespace)",
        [],
    )?;
    Ok(())
}
