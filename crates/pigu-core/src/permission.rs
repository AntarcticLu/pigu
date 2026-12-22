//! Permission policy evaluation, live interactive approval queue, and `pigu.db` saved rules.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use globset::Glob;
use pigu_db::PiguDb;
use pigu_schema::event::event_types;
use pigu_schema::permission::{
    PermissionCreateInput, PermissionDecision, PermissionReplyDecision, PermissionRequest,
    PermissionRule,
};
use pigu_tools::{PermissionCheckRequest, PermissionChecker, ToolError, ToolResult};
use serde_json::json;
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent::AgentRegistry;
use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};

struct PendingApproval {
    request: PermissionRequest,
    project_id: String,
    directory: Option<String>,
    responder: Option<oneshot::Sender<(PermissionReplyDecision, Option<String>)>>,
}

/// Interactive permission broker implementing [`PermissionChecker`] for tool invocations and
/// exposing REST inspection/reply methods for `pigu-server`.
#[derive(Clone)]
pub struct PermissionBroker {
    db: PiguDb,
    bus: EventBus,
    agents: AgentRegistry,
    auto_approve: bool,
    pending: Arc<Mutex<BTreeMap<String, PendingApproval>>>,
}

impl PermissionBroker {
    /// Creates a new permission broker backed by `db` and `bus`.
    #[must_use]
    pub fn new(db: PiguDb, bus: EventBus, agents: AgentRegistry, auto_approve: bool) -> Self {
        Self {
            db,
            bus,
            agents,
            auto_approve,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Lists all currently pending permission requests across sessions.
    pub async fn list_all(&self) -> Vec<PermissionRequest> {
        let guard = self.pending.lock().await;
        guard.values().map(|p| p.request.clone()).collect()
    }

    /// Lists pending permission requests owned by `session_id`.
    pub async fn list_for_session(&self, session_id: &str) -> Vec<PermissionRequest> {
        let guard = self.pending.lock().await;
        guard
            .values()
            .filter(|p| p.request.session_id == session_id)
            .map(|p| p.request.clone())
            .collect()
    }

    /// Fetches one pending permission request by ID.
    pub async fn get(&self, request_id: &str) -> Option<PermissionRequest> {
        let guard = self.pending.lock().await;
        guard.get(request_id).map(|p| p.request.clone())
    }

    /// Creates an external/manual pending permission request (`POST /api/session/{id}/permission`).
    pub async fn create_request(
        &self,
        session_id: &str,
        input: PermissionCreateInput,
    ) -> CoreResult<PermissionRequest> {
        let session = self
            .db
            .get_session(session_id)?
            .ok_or_else(|| CoreError::SessionNotFound(session_id.to_owned()))?;
        let id = input
            .id
            .unwrap_or_else(|| format!("perm_{}", Uuid::new_v4().simple()));
        let req = PermissionRequest {
            id: id.clone(),
            session_id: session_id.to_owned(),
            action: input.action,
            resources: input.resources,
            save: input.save,
            metadata: input.metadata,
            source: input.source,
            agent: input.agent,
            created: Some(now_millis()),
        };

        let mut guard = self.pending.lock().await;
        guard.insert(
            id,
            PendingApproval {
                request: req.clone(),
                project_id: session.project_id,
                directory: Some(session.location.directory.clone()),
                responder: None,
            },
        );
        drop(guard);

        self.bus.publish(
            event_types::PERMISSION_ASKED,
            Some(&session.location.directory),
            serde_json::to_value(&req).unwrap_or(serde_json::Value::Null),
        );
        Ok(req)
    }

    /// Resolves a pending permission request (`once`, `always`, or `reject`).
    pub async fn reply(
        &self,
        session_id: &str,
        request_id: &str,
        decision: PermissionReplyDecision,
        message: Option<String>,
    ) -> CoreResult<()> {
        let removed = {
            let mut guard = self.pending.lock().await;
            let matches = guard
                .get(request_id)
                .is_some_and(|p| p.request.session_id == session_id);
            if !matches {
                return Err(CoreError::PermissionNotFound(request_id.to_owned()));
            }
            guard.remove(request_id)
        };

        let Some(entry) = removed else {
            return Err(CoreError::PermissionNotFound(request_id.to_owned()));
        };

        if decision == PermissionReplyDecision::Always {
            let patterns = if entry.request.save.is_empty() {
                &entry.request.resources
            } else {
                &entry.request.save
            };
            for pattern in patterns {
                let _ = self.db.upsert_saved_permission(
                    &entry.project_id,
                    &entry.request.action,
                    pattern,
                );
            }
        }

        self.bus.publish(
            event_types::PERMISSION_REPLIED,
            entry.directory.as_deref(),
            json!({
                "sessionID": session_id,
                "requestID": request_id,
                "decision": decision,
                "message": message,
            }),
        );

        if let Some(tx) = entry.responder {
            let _ = tx.send((decision, message));
        }
        Ok(())
    }

    /// Evaluates static & saved rules to determine if `request` is already `Allow`, `Deny`, or needs `Ask`.
    fn evaluate_policy(&self, request: &PermissionCheckRequest) -> PermissionDecision {
        if self.auto_approve {
            return PermissionDecision::Allow;
        }

        // 1. Check saved project permissions in SQLite (`always` rules).
        if let Ok(saved) = self.db.list_saved_permissions(&request.project_id) {
            let all_saved = !request.resources.is_empty()
                && request.resources.iter().all(|res| {
                    saved.iter().any(|rule| {
                        action_matches(&rule.action, &request.action)
                            && pattern_matches(&rule.resource, res)
                    })
                });
            if all_saved {
                return PermissionDecision::Allow;
            }
        }

        // 2. Check session-level overrides, then agent default ruleset.
        let session = self.db.get_session(&request.session_id).ok().flatten();
        if let Some(rules) = session.as_ref().and_then(|s| s.permissions.as_deref())
            && let Some(dec) = match_ruleset(rules, &request.action, &request.resources)
        {
            return dec;
        }

        let agent = session
            .as_ref()
            .and_then(|s| s.agent.as_deref())
            .and_then(|id| self.agents.get(id))
            .unwrap_or_else(|| self.agents.default_agent());
        if let Some(dec) = match_ruleset(&agent.permissions, &request.action, &request.resources) {
            return dec;
        }

        match request.action.as_str() {
            "read" | "webfetch" => PermissionDecision::Allow,
            _ => PermissionDecision::Ask,
        }
    }
}

#[async_trait]
impl PermissionChecker for PermissionBroker {
    async fn authorize(
        &self,
        request: PermissionCheckRequest,
        cancel: CancellationToken,
    ) -> ToolResult<()> {
        match self.evaluate_policy(&request) {
            PermissionDecision::Allow => return Ok(()),
            PermissionDecision::Deny => {
                return Err(ToolError::PermissionDenied(format!(
                    "action `{}` denied by policy",
                    request.action
                )));
            }
            PermissionDecision::Ask => {}
        }

        let req_id = format!("perm_{}", Uuid::new_v4().simple());
        let session = self.db.get_session(&request.session_id).ok().flatten();
        let directory = session.as_ref().map(|s| s.location.directory.clone());
        let agent = session.and_then(|s| s.agent);

        let wire_req = PermissionRequest {
            id: req_id.clone(),
            session_id: request.session_id.clone(),
            action: request.action.clone(),
            resources: request.resources.clone(),
            save: request.save_patterns.clone(),
            metadata: request.metadata,
            source: None,
            agent,
            created: Some(now_millis()),
        };

        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().await;
            guard.insert(
                req_id.clone(),
                PendingApproval {
                    request: wire_req.clone(),
                    project_id: request.project_id,
                    directory: directory.clone(),
                    responder: Some(tx),
                },
            );
        }

        self.bus.publish(
            event_types::PERMISSION_ASKED,
            directory.as_deref(),
            serde_json::to_value(&wire_req).unwrap_or(serde_json::Value::Null),
        );

        let reply = tokio::select! {
            () = cancel.cancelled() => {
                let mut guard = self.pending.lock().await;
                guard.remove(&req_id);
                return Err(ToolError::Cancelled);
            }
            res = rx => res.map_err(|_| ToolError::PermissionDenied("permission channel closed".to_owned()))?,
        };

        match reply.0 {
            PermissionReplyDecision::Once | PermissionReplyDecision::Always => Ok(()),
            PermissionReplyDecision::Reject => {
                let detail = reply
                    .1
                    .unwrap_or_else(|| format!("user rejected `{}`", request.action));
                Err(ToolError::PermissionDenied(detail))
            }
        }
    }
}

fn match_ruleset(
    rules: &[PermissionRule],
    action: &str,
    resources: &[String],
) -> Option<PermissionDecision> {
    let mut matched: Option<PermissionDecision> = None;
    for rule in rules {
        if !action_matches(&rule.action, action) {
            continue;
        }
        let applies = resources.is_empty()
            || resources
                .iter()
                .all(|res| pattern_matches(&rule.pattern, res));
        if applies {
            matched = Some(rule.decision);
        }
    }
    matched
}

fn action_matches(pattern: &str, action: &str) -> bool {
    pattern == "*" || pattern.eq_ignore_ascii_case(action)
}

fn pattern_matches(pattern: &str, value: &str) -> bool {
    if pattern == "*" || pattern == value {
        return true;
    }
    Glob::new(pattern)
        .ok()
        .map(|g| g.compile_matcher())
        .is_some_and(|m| m.is_match(value))
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
