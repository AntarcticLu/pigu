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

    /// Lists only pending forms for `session_id` (matching Protocol `session.form.list`).
    pub async fn list_pending_for_session(&self, session_id: &str) -> Vec<FormInfo> {
        let guard = self.forms.lock().await;
        guard
            .values()
            .filter(|f| f.info.session_id == session_id && f.info.status == FormStatus::Pending)
            .map(|f| f.info.clone())
            .collect()
    }

    /// Cancels all pending forms across all sessions (used during `POST /api/location/reload`).
    pub async fn cancel_all_pending(&self) {
        let cancelled = {
            let mut guard = self.forms.lock().await;
            let now = now_millis();
            let mut out = Vec::new();
            for (fid, entry) in guard.iter_mut() {
                if entry.info.status == FormStatus::Pending {
                    entry.info.status = FormStatus::Cancelled;
                    entry.info.settled = Some(now);
                    out.push((
                        entry.info.session_id.clone(),
                        fid.clone(),
                        entry.directory.clone(),
                        entry.responder.take(),
                    ));
                }
            }
            out
        };
        for (sid, fid, dir, tx) in cancelled {
            self.bus.publish(
                event_types::FORM_CANCELLED,
                dir.as_deref(),
                json!({ "id": fid, "formID": fid, "sessionID": sid }),
            );
            if let Some(sender) = tx {
                let _ = sender.send(None);
            }
        }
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
        let id = input
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("frm_{}", Uuid::new_v4().simple()));
        let fields = normalize_form_fields(input.fields);
        let info = FormInfo {
            id: id.clone(),
            session_id: session_id.to_owned(),
            title: Some(
                input
                    .title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Question".to_owned()),
            ),
            description: input.description,
            status: FormStatus::Pending,
            fields,
            answers: None,
            metadata: input.metadata,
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
            json!({ "form": info }),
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
                "id": form_id,
                "formID": form_id,
                "sessionID": session_id,
                "answer": answers,
                "answers": answers,
            }),
        );
        if let Some(tx) = responder {
            let _ = tx.send(Some(answers));
        }
        Ok(updated)
    }

    /// Cancels a pending form (`POST /api/session/{id}/form/{formID}/cancel` or `DELETE`).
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
            json!({
                "id": form_id,
                "formID": form_id,
                "sessionID": session_id,
            }),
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

        let id = format!("frm_{}", Uuid::new_v4().simple());
        let info = FormInfo {
            id: id.clone(),
            session_id: session_id.to_owned(),
            title: Some(
                title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Question".to_owned()),
            ),
            description,
            status: FormStatus::Pending,
            fields: normalize_form_fields(fields),
            answers: None,
            metadata: Some(json!({ "kind": "question" })),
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
            json!({ "form": info }),
        );

        let response = tokio::select! {
            () = cancel.cancelled() => {
                let mut guard = self.forms.lock().await;
                if let Some(entry) = guard.get_mut(&id) {
                    entry.info.status = FormStatus::Cancelled;
                    entry.info.settled = Some(now_millis());
                    entry.responder = None;
                }
                self.bus.publish(
                    event_types::FORM_CANCELLED,
                    directory.as_deref(),
                    json!({ "id": id, "formID": id, "sessionID": session_id }),
                );
                return Err(ToolError::Cancelled);
            }
            res = rx => res.map_err(|_| ToolError::Cancelled)?,
        };

        response.ok_or(ToolError::Cancelled)
    }
}

fn normalize_form_fields(fields: Vec<FormField>) -> Vec<FormField> {
    fields
        .into_iter()
        .map(|mut f| {
            f.field_type = match f.field_type.trim().to_ascii_lowercase().as_str() {
                "multiselect" => "multiselect".to_owned(),
                "boolean" | "confirm" | "bool" => "boolean".to_owned(),
                "number" => "number".to_owned(),
                "integer" | "int" => "integer".to_owned(),
                "external" => "external".to_owned(),
                _ => "string".to_owned(),
            };
            f
        })
        .collect()
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
