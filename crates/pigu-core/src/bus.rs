//! Bounded real-time SSE event broadcast bus with per-session isolated subscriptions.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use pigu_schema::api::LocationRef;
use pigu_schema::event::ServerEvent;
use serde_json::Value;
use tokio::sync::broadcast;
use uuid::Uuid;

const DEFAULT_BUS_CAPACITY: usize = 4_096;
const DEFAULT_SESSION_CHANNEL_CAPACITY: usize = 512;

/// Process-local event bus distributing [`ServerEvent`] frames both to global `/api/event`
/// subscribers and to isolated per-`session_id` channels (eliminating cross-session contention
/// and `RecvError::Lagged` drops under high server concurrency).
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<ServerEvent>,
    sessions: Arc<RwLock<HashMap<String, broadcast::Sender<ServerEvent>>>>,
    session_capacity: usize,
    seq: Arc<AtomicU64>,
}

/// RAII subscription handle for events belonging to a single `session_id`.
///
/// May be created **before** `run_turn` starts so the very first frame (`session.inbox.enqueued`,
/// `session.execution.started`, first text delta) is never missed. When the last subscriber for a
/// session drops, the backing channel entry is removed automatically with zero memory leak.
pub struct SessionEventSubscription {
    session_id: String,
    rx: Option<broadcast::Receiver<ServerEvent>>,
    sessions: Arc<RwLock<HashMap<String, broadcast::Sender<ServerEvent>>>>,
}

impl SessionEventSubscription {
    /// Returns the `session_id` this subscription is bound to.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Awaits the next [`ServerEvent`] routed to this session.
    pub async fn recv(&mut self) -> Result<ServerEvent, broadcast::error::RecvError> {
        match self.rx.as_mut() {
            Some(rx) => rx.recv().await,
            None => Err(broadcast::error::RecvError::Closed),
        }
    }

    /// Attempts to receive the next buffered [`ServerEvent`] without awaiting.
    pub fn try_recv(&mut self) -> Result<ServerEvent, broadcast::error::TryRecvError> {
        match self.rx.as_mut() {
            Some(rx) => rx.try_recv(),
            None => Err(broadcast::error::TryRecvError::Closed),
        }
    }
}

impl Drop for SessionEventSubscription {
    fn drop(&mut self) {
        // Drop the receiver FIRST so `sender.receiver_count()` reflects our departure before
        // taking the write lock and pruning idle channels.
        drop(self.rx.take());
        if let Ok(mut guard) = self.sessions.write()
            && let Some(sender) = guard.get(&self.session_id)
            && sender.receiver_count() == 0
        {
            guard.remove(&self.session_id);
        }
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(DEFAULT_BUS_CAPACITY)
    }
}

impl EventBus {
    /// Creates a bounded broadcast event bus with `capacity` buffered global frames.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self::with_capacities(capacity, DEFAULT_SESSION_CHANNEL_CAPACITY)
    }

    /// Creates an event bus with explicit global and per-session channel capacities.
    #[must_use]
    pub fn with_capacities(global_capacity: usize, session_capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(global_capacity.max(64));
        Self {
            tx,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            session_capacity: session_capacity.max(64),
            seq: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Generates a fresh unique event ID (`evt_<seq>_<short>`).
    #[must_use]
    pub fn next_event_id(&self) -> String {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        format!("evt_{seq:012}_{suffix}")
    }

    /// Publishes one [`ServerEvent`] to live global subscribers and any matching per-session
    /// subscribers (no-op if none connected).
    pub fn publish(
        &self,
        event_type: impl Into<String>,
        directory: Option<&str>,
        data: Value,
    ) -> ServerEvent {
        self.publish_with_id(self.next_event_id(), event_type, directory, data)
    }

    /// Publishes one [`ServerEvent`] with an explicit event ID (e.g. matching `msg_` -> `evt_`).
    pub fn publish_with_id(
        &self,
        id: impl Into<String>,
        event_type: impl Into<String>,
        directory: Option<&str>,
        data: Value,
    ) -> ServerEvent {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok());

        let event = ServerEvent {
            id: id.into(),
            event_type: event_type.into(),
            created: now_ms,
            location: directory.map(|dir| LocationRef {
                directory: dir.to_owned(),
            }),
            metadata: None,
            data,
        };
        if self.tx.receiver_count() > 0 {
            let _ = self.tx.send(event.clone());
        }
        if let Some(session_id) = extract_event_session_id(&event.event_type, &event.data) {
            let session_tx = self
                .sessions
                .read()
                .ok()
                .and_then(|guard| guard.get(session_id).cloned());
            if let Some(tx) = session_tx {
                let _ = tx.send(event.clone());
            }
        }
        event
    }

    /// Subscribes a new global receiver to all future published events (desktop/CLI SSE stream).
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.tx.subscribe()
    }

    /// Subscribes an isolated receiver strictly for events belonging to `session_id`.
    ///
    /// Safe to invoke before the session starts executing so no initial events are lost.
    #[must_use]
    pub fn subscribe_session(&self, session_id: impl Into<String>) -> SessionEventSubscription {
        let session_id = session_id.into();
        let rx = if let Ok(mut guard) = self.sessions.write() {
            let sender = guard
                .entry(session_id.clone())
                .or_insert_with(|| broadcast::channel(self.session_capacity).0);
            sender.subscribe()
        } else {
            let (_tx, rx) = broadcast::channel(self.session_capacity);
            rx
        };
        SessionEventSubscription {
            session_id,
            rx: Some(rx),
            sessions: Arc::clone(&self.sessions),
        }
    }

    /// Returns the number of currently active per-session channels (for diagnostics and tests).
    #[must_use]
    pub fn active_session_channel_count(&self) -> usize {
        self.sessions.read().map_or(0, |guard| guard.len())
    }
}

fn extract_event_session_id<'a>(event_type: &str, data: &'a Value) -> Option<&'a str> {
    if let Some(sid) = data
        .get("sessionID")
        .or_else(|| data.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(sid);
    }
    if let Some(sid) = data
        .get("form")
        .and_then(|f| f.get("sessionID"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(sid);
    }
    if let Some(sid) = data
        .get("session")
        .or_else(|| data.get("info"))
        .and_then(|obj| obj.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(sid);
    }
    if event_type.starts_with("session.")
        && let Some(sid) = data
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return Some(sid);
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn session_subscriptions_isolate_events_and_cleanup_on_drop() {
        let bus = EventBus::default();
        assert_eq!(bus.active_session_channel_count(), 0);

        let mut sub_a = bus.subscribe_session("ses_a");
        let mut sub_b = bus.subscribe_session("ses_b");
        assert_eq!(bus.active_session_channel_count(), 2);

        bus.publish(
            "session.delta",
            None,
            json!({ "sessionID": "ses_a", "v": 1 }),
        );
        bus.publish(
            "session.delta",
            None,
            json!({ "sessionID": "ses_b", "v": 2 }),
        );
        bus.publish("session.created", None, json!({ "id": "ses_a" }));
        bus.publish(
            "form.created",
            None,
            json!({ "form": { "sessionID": "ses_b" } }),
        );
        bus.publish("agent.updated", None, json!({ "action": "registered" }));

        let a1 = sub_a.try_recv().unwrap();
        assert_eq!(a1.data["v"], 1);
        let a2 = sub_a.try_recv().unwrap();
        assert_eq!(a2.event_type, "session.created");
        assert!(sub_a.try_recv().is_err());

        let b1 = sub_b.try_recv().unwrap();
        assert_eq!(b1.data["v"], 2);
        let b2 = sub_b.try_recv().unwrap();
        assert_eq!(b2.event_type, "form.created");
        assert!(sub_b.try_recv().is_err());

        drop(sub_a);
        assert_eq!(bus.active_session_channel_count(), 1);
        drop(sub_b);
        assert_eq!(bus.active_session_channel_count(), 0);
    }
}
