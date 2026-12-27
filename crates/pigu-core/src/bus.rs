//! Bounded real-time SSE event broadcast bus.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use pigu_schema::api::LocationRef;
use pigu_schema::event::ServerEvent;
use serde_json::Value;
use tokio::sync::broadcast;
use uuid::Uuid;

const DEFAULT_BUS_CAPACITY: usize = 2_048;

/// Process-local broadcast bus distributing [`ServerEvent`] frames to all `/api/event` SSE subscribers.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<ServerEvent>,
    seq: Arc<AtomicU64>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(DEFAULT_BUS_CAPACITY)
    }
}

impl EventBus {
    /// Creates a bounded broadcast event bus with `capacity` buffered frames.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(64));
        Self {
            tx,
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

    /// Publishes one [`ServerEvent`] to all live subscribers (no-op if none connected).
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
        let _ = self.tx.send(event.clone());
        event
    }

    /// Subscribes a new receiver to future published events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.tx.subscribe()
    }
}
