//! Interactive session form / clarifying question broker.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use pigu_db::PiguDb;
use pigu_schema::event::event_types;
use pigu_schema::form::{FormCreateInput, FormField, FormInfo, FormStatus};
use pigu_tools::{FormPrompter, ToolError, ToolResult};
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};

struct ManagedForm {
    info: FormInfo,
    directory: Option<String>,
    responder: Option<oneshot::Sender<Option<Value>>>,
}

/// Interactive form broker implementing [`FormPrompter`] for the built-in `question` tool
/// and REST form endpoints.
#[derive(Clone)]
pub struct FormBroker {
    db: PiguDb,
    bus: EventBus,
    forms: Arc<Mutex<BTreeMap<String, ManagedForm>>>,
}

impl FormBroker {
    /// Creates a new form broker backed by `db` and `bus`.
    #[must_use]
    pub fn new(db: PiguDb, bus: EventBus) -> Self {
        Self {
            db,
            bus,
            forms: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Lists all pending forms across all sessions.
    pub async fn list_pending(&self) -> Vec<FormInfo> {
        let guard = self.forms.lock().await;
        guard
            .values()
            .filter(|f| f.info.status == FormStatus::Pending)
            .map(|f| f.info.clone())
            .collect()
    }

    /// Lists all forms (pending and settled) for `session_id`.
    pub async fn list_for_session(&self, session_id: &str) -> Vec<FormInfo> {
        let guard = self.forms.lock().await;
        guard
            .values()
            .filter(|f| f.info.session_id == session_id)
            .map(|f| f.info.clone())
            .collect()
    }

    /// Fetches one form by ID, ensuring it belongs to `session_id`.
    pub async fn get(&self, session_id: &str, form_id: &str) -> CoreResult<FormInfo> {
        let guard = self.forms.lock().await;
        guard
            .get(form_id)
            .filter(|f| f.info.session_id == session_id)
            .map(|f| f.info.clone())
            .ok_or_else(|| CoreError::FormNotFound(form_id.to_owned()))
    }

    /// Creates a new pending form (`POST /api/session/{id}/form`).
    pub async fn create(&self, session_id: &str, input: FormCreateInput) -> CoreResult<FormInfo> {
        let session = self
            .db
            .get_session(session_id)?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.to_owned()))?;
        let id = format!("form_{}", Uuid::new_v4().simple());
        let info = FormInfo {
            id: id.clone(),
            session_id: session_id.to_owned(),
            title: input.title,
            description: input.description,
            status: FormStatus::Pending,
            fields: input.fields,
            answers: None,
            source: input.source,
            created: now_millis(),
            settled: None,
        };
        {
            let mut guard = self.forms.lock().await;
            guard.insert(
                id,
                ManagedForm {
                    info: info.clone(),
                    directory: Some(session.location.directory.clone()),
                    responder: None,
                },
            );
        }
        self.bus.publish(
            event_types::FORM_CREATED,
            Some(&session.location.directory),
            serde_json::to_value(&info).unwrap_or(Value::Null),
        );
        Ok(info)
    }

    /// Submits user answers for a pending form (`POST /api/session/{id}/form/{formID}/reply`).
    pub async fn reply(
        &self,
        session_id: &str,
        form_id: &str,
        answers: Value,
    ) -> CoreResult<FormInfo> {
        let (updated, directory, responder) = {
            let mut guard = self.forms.lock().await;
            let entry = guard
                .get_mut(form_id)
                .filter(|f| f.info.session_id == session_id)
                .ok_or_else(|| CoreError::FormNotFound(form_id.to_owned()))?;
            if entry.info.status != FormStatus::Pending {
                return Err(CoreError::Conflict {
                    resource: form_id.to_owned(),
                    message: format!("form {form_id} is already settled"),
                });
            }
            entry.info.status = FormStatus::Replied;
            entry.info.answers = Some(answers.clone());
            entry.info.settled = Some(now_millis());
            (
                entry.info.clone(),
                entry.directory.clone(),
                entry.responder.take(),
            )
        };

        self.bus.publish(
            event_types::FORM_REPLIED,
            directory.as_deref(),
            json!({
                "sessionID": session_id,
                "formID": form_id,
                "answers": answers,
            }),
        );
        if let Some(tx) = responder {
            let _ = tx.send(Some(answers));
        }
        Ok(updated)
    }

    /// Cancels a pending form (`POST /api/session/{id}/form/{formID}/cancel`).
    pub async fn cancel(&self, session_id: &str, form_id: &str) -> CoreResult<FormInfo> {
        let (updated, directory, responder) = {
            let mut guard = self.forms.lock().await;
            let entry = guard
                .get_mut(form_id)
                .filter(|f| f.info.session_id == session_id)
                .ok_or_else(|| CoreError::FormNotFound(form_id.to_owned()))?;
            if entry.info.status != FormStatus::Pending {
                return Err(CoreError::Conflict {
                    resource: form_id.to_owned(),
                    message: format!("form {form_id} is already settled"),
                });
            }
            entry.info.status = FormStatus::Cancelled;
            entry.info.settled = Some(now_millis());
            (
                entry.info.clone(),
                entry.directory.clone(),
                entry.responder.take(),
            )
        };

        self.bus.publish(
            event_types::FORM_CANCELLED,
            directory.as_deref(),
            json!({ "sessionID": session_id, "formID": form_id }),
        );
        if let Some(tx) = responder {
            let _ = tx.send(None);
        }
        Ok(updated)
    }
}

#[async_trait]
impl FormPrompter for FormBroker {
    async fn prompt(
        &self,
        session_id: &str,
        title: Option<String>,
        description: Option<String>,
        fields: Vec<FormField>,
        cancel: CancellationToken,
    ) -> ToolResult<Value> {
        let directory = self
            .db
            .get_session(session_id)
            .ok()
            .flatten()
            .map(|s| s.location.directory);

        let id = format!("form_{}", Uuid::new_v4().simple());
        let info = FormInfo {
            id: id.clone(),
            session_id: session_id.to_owned(),
            title,
            description,
            status: FormStatus::Pending,
            fields,
            answers: None,
            source: None,
            created: now_millis(),
            settled: None,
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.forms.lock().await;
            guard.insert(
                id.clone(),
                ManagedForm {
                    info: info.clone(),
                    directory: directory.clone(),
                    responder: Some(tx),
                },
            );
        }

        self.bus.publish(
            event_types::FORM_CREATED,
            directory.as_deref(),
            serde_json::to_value(&info).unwrap_or(Value::Null),
        );

        let response = tokio::select! {
            () = cancel.cancelled() => {
                let mut guard = self.forms.lock().await;
                if let Some(entry) = guard.get_mut(&id) {
                    entry.info.status = FormStatus::Cancelled;
                    entry.info.settled = Some(now_millis());
                    entry.responder = None;
                }
                return Err(ToolError::Cancelled);
            }
            res = rx => res.map_err(|_| ToolError::Execution("form response channel closed".to_owned()))?,
        };

        response.ok_or_else(|| ToolError::Execution("form cancelled by user".to_owned()))
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
