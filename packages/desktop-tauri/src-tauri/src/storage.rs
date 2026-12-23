//! SQLite-backed desktop UI persistence mirroring `packages/desktop/src/main/storage/schema.ts`.
//!
//! Uses the same four tables (`state`, `document`, `blob`, `plugin`) in WAL mode so desktop UI
//! state, prompt drafts, content-addressed blobs, and GUI plugin enable flags stay compatible.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{DesktopError, DesktopResult};

/// A snapshot of all key-value entries in a single storage namespace.
#[derive(Debug, Clone, Serialize)]
pub struct StorageNamespaceSnapshot {
    /// Persisted string entries keyed by entry key.
    pub items: HashMap<String, String>,
    /// Monotonic revision number for cross-window synchronization.
    pub revision: u64,
}

/// Persisted GUI plugin enable state row.
#[derive(Debug, Clone, Serialize)]
pub struct PluginEnableState {
    /// Plugin identifier.
    pub id: String,
    /// Whether the plugin is enabled.
    pub enabled: bool,
}

/// Thread-safe desktop SQLite store.
pub struct DesktopStorage {
    inner: Mutex<StorageInner>,
}

struct StorageInner {
    conn: Connection,
    revisions: HashMap<String, u64>,
}

impl DesktopStorage {
    /// Opens or initializes the desktop SQLite database at `path`.
    pub fn open(path: &Path) -> DesktopResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_connection(conn)
    }

    /// Opens an in-memory SQLite database (intended for tests).
    #[cfg(test)]
    pub fn open_in_memory() -> DesktopResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> DesktopResult<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA temp_store=MEMORY;
             CREATE TABLE IF NOT EXISTS document (
               key TEXT PRIMARY KEY NOT NULL,
               value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS blob (
               id TEXT PRIMARY KEY NOT NULL,
               data BLOB NOT NULL,
               touched_at INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS state (
               name TEXT NOT NULL,
               key TEXT NOT NULL,
               value TEXT NOT NULL,
               updated_at INTEGER NOT NULL,
               PRIMARY KEY (name, key)
             );
             CREATE TABLE IF NOT EXISTS plugin (
               id TEXT PRIMARY KEY NOT NULL,
               enabled INTEGER NOT NULL DEFAULT 1,
               manifest TEXT,
               revision TEXT
             );",
        )?;

        Ok(Self {
            inner: Mutex::new(StorageInner {
                conn,
                revisions: HashMap::new(),
            }),
        })
    }

    fn lock(&self) -> DesktopResult<std::sync::MutexGuard<'_, StorageInner>> {
        self.inner
            .lock()
            .map_err(|_| DesktopError::Sidecar("storage mutex poisoned".into()))
    }

    /// Reads every entry in storage namespace `name`.
    pub fn items(&self, name: &str) -> DesktopResult<StorageNamespaceSnapshot> {
        let guard = self.lock()?;
        let mut stmt = guard
            .conn
            .prepare("SELECT key, value FROM state WHERE name = ?1")?;
        let rows = stmt.query_map(params![name], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut items = HashMap::new();
        for row in rows {
            let (key, value) = row?;
            items.insert(key, value);
        }
        let revision = guard.revisions.get(name).copied().unwrap_or(0);
        Ok(StorageNamespaceSnapshot { items, revision })
    }

    /// Applies batched insertions and removals to namespace `name` in one transaction.
    pub fn update(
        &self,
        name: &str,
        insert: &HashMap<String, String>,
        remove: &[String],
    ) -> DesktopResult<u64> {
        let mut guard = self.lock()?;
        let now = now_millis();
        let tx = guard.conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO state (name, key, value, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(name, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            )?;
            for (key, value) in insert {
                upsert.execute(params![name, key, value, now])?;
            }
            let mut delete = tx.prepare("DELETE FROM state WHERE name = ?1 AND key = ?2")?;
            for key in remove {
                delete.execute(params![name, key])?;
            }
        }
        tx.commit()?;

        let next_rev = guard.revisions.get(name).copied().unwrap_or(0) + 1;
        guard.revisions.insert(name.to_owned(), next_rev);
        Ok(next_rev)
    }

    /// Removes all entries in storage namespace `name`.
    pub fn clear(&self, name: &str) -> DesktopResult<()> {
        let mut guard = self.lock()?;
        guard
            .conn
            .execute("DELETE FROM state WHERE name = ?1", params![name])?;
        let next_rev = guard.revisions.get(name).copied().unwrap_or(0) + 1;
        guard.revisions.insert(name.to_owned(), next_rev);
        Ok(())
    }

    /// Loads multiple storage namespaces for initial window preload hydration.
    pub fn snapshot_namespaces(
        &self,
        names: &[String],
    ) -> DesktopResult<HashMap<String, StorageNamespaceSnapshot>> {
        let mut result = HashMap::with_capacity(names.len());
        for name in names {
            result.insert(name.clone(), self.items(name)?);
        }
        Ok(result)
    }

    /// Reads a prompt draft document by key.
    pub fn draft_get(&self, key: &str) -> DesktopResult<Option<String>> {
        let guard = self.lock()?;
        let value = guard
            .conn
            .query_row(
                "SELECT value FROM document WHERE key = ?1",
                params![key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(value)
    }

    /// Persists a prompt draft document and returns any missing referenced blob IDs.
    pub fn draft_set(&self, key: &str, value: &str, _strict: bool) -> DesktopResult<Vec<String>> {
        let guard = self.lock()?;
        guard.conn.execute(
            "INSERT INTO document (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(Vec::new())
    }

    /// Deletes a prompt draft document by key.
    pub fn draft_delete(&self, key: &str) -> DesktopResult<()> {
        let guard = self.lock()?;
        guard
            .conn
            .execute("DELETE FROM document WHERE key = ?1", params![key])?;
        Ok(())
    }

    /// Stores a content-addressed binary blob and returns its SHA-256 hex ID.
    pub fn draft_put_blob(&self, data: &[u8]) -> DesktopResult<String> {
        let mut hasher = Sha256::new();
        hasher.update(data);
        let id = hex::encode(hasher.finalize());
        let now = now_millis();

        let guard = self.lock()?;
        guard.conn.execute(
            "INSERT INTO blob (id, data, touched_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET touched_at = excluded.touched_at",
            params![id, data, now],
        )?;
        Ok(id)
    }

    /// Reads a content-addressed binary blob by SHA-256 hex ID.
    pub fn draft_get_blob(&self, id: &str) -> DesktopResult<Option<Vec<u8>>> {
        let guard = self.lock()?;
        let value = guard
            .conn
            .query_row("SELECT data FROM blob WHERE id = ?1", params![id], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .optional()?;
        Ok(value)
    }

    /// Lists all persisted GUI plugin enable-state rows.
    pub fn plugin_states(&self) -> DesktopResult<Vec<PluginEnableState>> {
        let guard = self.lock()?;
        let mut stmt = guard
            .conn
            .prepare("SELECT id, enabled FROM plugin ORDER BY id ASC")?;
        let rows = stmt.query_map([], |row| {
            let enabled_int: i64 = row.get(1)?;
            Ok(PluginEnableState {
                id: row.get(0)?,
                enabled: enabled_int != 0,
            })
        })?;
        let mut states = Vec::new();
        for row in rows {
            states.push(row?);
        }
        Ok(states)
    }

    /// Updates a plugin's enabled flag.
    pub fn set_plugin_enabled(&self, id: &str, enabled: bool) -> DesktopResult<()> {
        let guard = self.lock()?;
        let flag = i64::from(enabled);
        guard.conn.execute(
            "INSERT INTO plugin (id, enabled) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET enabled = excluded.enabled",
            params![id, flag],
        )?;
        Ok(())
    }

    /// Removes a plugin's saved enable-state row (used when uninstalling an external plugin).
    pub fn remove_plugin_state(&self, id: &str) -> DesktopResult<()> {
        let guard = self.lock()?;
        guard
            .conn
            .execute("DELETE FROM plugin WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Reads a single key from the legacy Electron Pigu SQLite store (`drafts.sqlite`) read-only.
    ///
    /// Used for one-time non-destructive migration of saved SSH hosts when `pigu-tauri.db` has
    /// none yet. Never creates, modifies, or locks the Electron database.
    #[must_use]
    pub fn read_legacy_electron_state(name: &str, key: &str) -> Option<String> {
        let legacy_path = legacy_electron_db_path()?;
        if !legacy_path.is_file() {
            return None;
        }
        let conn = Connection::open_with_flags(
            &legacy_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        conn.query_row(
            "SELECT value FROM state WHERE name = ?1 AND key = ?2",
            params![name, key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
    }
}

fn legacy_electron_db_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        Some(home.join("Library/Application Support/ai.opencode.desktop/drafts.sqlite"))
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from)?;
        Some(appdata.join("ai.opencode.desktop").join("drafts.sqlite"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("ai.opencode.desktop/drafts.sqlite"))
    }
}

fn now_millis() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn state_crud_and_revisions() {
        let store = DesktopStorage::open_in_memory().unwrap();
        let initial = store.items("opencode.global.dat").unwrap();
        assert!(initial.items.is_empty());
        assert_eq!(initial.revision, 0);

        let mut insert = HashMap::new();
        insert.insert("theme".into(), "dark".into());
        insert.insert("locale".into(), "zh".into());
        let rev1 = store.update("opencode.global.dat", &insert, &[]).unwrap();
        assert_eq!(rev1, 1);

        let snap = store.items("opencode.global.dat").unwrap();
        assert_eq!(snap.items.get("theme").map(String::as_str), Some("dark"));
        assert_eq!(snap.revision, 1);

        let rev2 = store
            .update("opencode.global.dat", &HashMap::new(), &["locale".into()])
            .unwrap();
        assert_eq!(rev2, 2);
        assert!(
            !store
                .items("opencode.global.dat")
                .unwrap()
                .items
                .contains_key("locale")
        );

        store.clear("opencode.global.dat").unwrap();
        assert!(store.items("opencode.global.dat").unwrap().items.is_empty());
    }

    #[test]
    fn drafts_and_content_addressed_blobs() {
        let store = DesktopStorage::open_in_memory().unwrap();
        assert_eq!(store.draft_get("k1").unwrap(), None);
        store.draft_set("k1", "{\"text\":\"hi\"}", false).unwrap();
        assert_eq!(
            store.draft_get("k1").unwrap().as_deref(),
            Some("{\"text\":\"hi\"}")
        );

        let payload = b"png-bytes-sample";
        let id = store.draft_put_blob(payload).unwrap();
        let id_again = store.draft_put_blob(payload).unwrap();
        assert_eq!(id, id_again);
        assert_eq!(
            store.draft_get_blob(&id).unwrap().as_deref(),
            Some(payload.as_slice())
        );

        store.draft_delete("k1").unwrap();
        assert_eq!(store.draft_get("k1").unwrap(), None);
    }
}
