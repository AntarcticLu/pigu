//! Permission policy evaluation, live interactive approval queue, and `pigu.db` saved rules.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use globset::Glob;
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
use crate::store::SessionStore;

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
    store: Arc<dyn SessionStore>,
    bus: EventBus,
    agents: AgentRegistry,
    auto_approve: bool,
    pending: Arc<Mutex<BTreeMap<String, PendingApproval>>>,
}

impl PermissionBroker {
    /// Creates a new permission broker backed by `store` and `bus`.
    #[must_use]
    pub fn new(
        store: Arc<dyn SessionStore>,
        bus: EventBus,
        agents: AgentRegistry,
        auto_approve: bool,
    ) -> Self {
        Self {
            store,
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
            .store
            .get_session(session_id)
            .await?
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
                let _ = self
                    .store
                    .upsert_saved_permission(&entry.project_id, &entry.request.action, pattern)
                    .await;
            }
        }

        self.bus.publish(
            event_types::PERMISSION_REPLIED,
            entry.directory.as_deref(),
            json!({
                "sessionID": session_id,
                "requestID": request_id,
                "reply": decision,
                "decision": decision,
                "message": message,
            }),
        );

        if let Some(tx) = entry.responder {
            let _ = tx.send((decision, message.clone()));
        }

        // Auto-resolve newly permitted sibling asks after `"always"`, or cancel sibling asks on bare `"reject"`.
        if decision == PermissionReplyDecision::Always {
            let candidates: Vec<(String, PermissionCheckRequest)> = {
                let guard = self.pending.lock().await;
                guard
                    .iter()
                    .filter(|(_, p)| p.request.session_id == session_id)
                    .map(|(id, p)| {
                        (
                            id.clone(),
                            PermissionCheckRequest {
                                session_id: p.request.session_id.clone(),
                                project_id: p.project_id.clone(),
                                action: p.request.action.clone(),
                                resources: p.request.resources.clone(),
                                save_patterns: p.request.save.clone(),
                                metadata: p.request.metadata.clone(),
                            },
                        )
                    })
                    .collect()
            };
            let mut matching_ids = Vec::new();
            for (id, check_req) in candidates {
                if self.evaluate_policy(&check_req).await == PermissionDecision::Allow {
                    matching_ids.push(id);
                }
            }
            let auto_approved = {
                let mut guard = self.pending.lock().await;
                matching_ids
                    .into_iter()
                    .filter_map(|id| guard.remove(&id))
                    .collect::<Vec<_>>()
            };
            for sibling in auto_approved {
                self.bus.publish(
                    event_types::PERMISSION_REPLIED,
                    sibling.directory.as_deref(),
                    json!({
                        "sessionID": session_id,
                        "requestID": sibling.request.id,
                        "reply": PermissionReplyDecision::Always,
                        "decision": PermissionReplyDecision::Always,
                        "message": null,
                    }),
                );
                if let Some(tx) = sibling.responder {
                    let _ = tx.send((PermissionReplyDecision::Always, None));
                }
            }
        } else if decision == PermissionReplyDecision::Reject
            && message.as_deref().is_none_or(|m| m.trim().is_empty())
        {
            let cancelled_siblings = {
                let mut guard = self.pending.lock().await;
                let sibling_ids: Vec<String> = guard
                    .iter()
                    .filter(|(_, p)| p.request.session_id == session_id)
                    .map(|(id, _)| id.clone())
                    .collect();
                sibling_ids
                    .into_iter()
                    .filter_map(|id| guard.remove(&id))
                    .collect::<Vec<_>>()
            };
            for sibling in cancelled_siblings {
                self.bus.publish(
                    event_types::PERMISSION_REPLIED,
                    sibling.directory.as_deref(),
                    json!({
                        "sessionID": session_id,
                        "requestID": sibling.request.id,
                        "reply": PermissionReplyDecision::Reject,
                        "decision": PermissionReplyDecision::Reject,
                        "message": null,
                    }),
                );
                if let Some(tx) = sibling.responder {
                    let _ = tx.send((PermissionReplyDecision::Reject, None));
                }
            }
        }

        Ok(())
    }

    /// Rejects and clears all pending permission requests across all sessions (used on location reload).
    pub async fn cancel_all_pending(&self) {
        let pending_all: Vec<PendingApproval> = {
            let mut guard = self.pending.lock().await;
            let keys: Vec<String> = guard.keys().cloned().collect();
            keys.into_iter().filter_map(|k| guard.remove(&k)).collect()
        };
        for item in pending_all {
            self.bus.publish(
                event_types::PERMISSION_REPLIED,
                item.directory.as_deref(),
                json!({
                    "sessionID": item.request.session_id,
                    "requestID": item.request.id,
                    "reply": PermissionReplyDecision::Reject,
                    "decision": PermissionReplyDecision::Reject,
                    "message": "location reloaded",
                }),
            );
            if let Some(tx) = item.responder {
                let _ = tx.send((
                    PermissionReplyDecision::Reject,
                    Some("location reloaded".to_owned()),
                ));
            }
        }
    }

    /// Evaluates static & saved rules to determine if `request` is already `Allow`, `Deny`, or needs `Ask`.
    ///
    /// Explicit `Deny` rules from the active agent (e.g. `plan` / `explore` read-only modes) or
    /// session rules ALWAYS take precedence over saved project `always` rules so saved approvals
    /// can never bypass read-only or restricted modes.
    async fn evaluate_policy(&self, request: &PermissionCheckRequest) -> PermissionDecision {
        if self.auto_approve {
            return PermissionDecision::Allow;
        }

        let session = self
            .store
            .get_session(&request.session_id)
            .await
            .ok()
            .flatten();
        let agent = session
            .as_ref()
            .and_then(|s| s.agent.as_deref())
            .and_then(|id| self.agents.get(id))
            .unwrap_or_else(|| self.agents.default_agent());
        let session_rules = session
            .as_ref()
            .and_then(|s| s.permissions.as_deref())
            .unwrap_or(&[]);
        let saved = self
            .store
            .list_saved_permissions(&request.project_id)
            .await
            .unwrap_or_default();

        let resources: Vec<&str> = if request.resources.is_empty() {
            vec!["*"]
        } else {
            request.resources.iter().map(String::as_str).collect()
        };

        let mut any_ask = false;
        for res in resources {
            // 1. Session-level explicit rules take highest priority when matched.
            let session_dec = match_ruleset_single(session_rules, &request.action, res);
            if session_dec == Some(PermissionDecision::Deny) {
                return PermissionDecision::Deny;
            }
            // 2. Agent-level explicit `Deny` (e.g. `plan` / `explore` mode) ALWAYS wins over saved `always`
            //    unless an explicit session-level `Allow` specifically overrode it.
            let agent_dec = match_ruleset_single(&agent.permissions, &request.action, res);
            if agent_dec == Some(PermissionDecision::Deny)
                && session_dec != Some(PermissionDecision::Allow)
            {
                return PermissionDecision::Deny;
            }
            if session_dec == Some(PermissionDecision::Allow) {
                continue;
            }
            if session_dec == Some(PermissionDecision::Ask) {
                any_ask = true;
                continue;
            }
            // 3. Saved project permissions (`always` rules).
            let is_saved = saved.iter().any(|rule| {
                action_matches(&rule.action, &request.action)
                    && pattern_matches(&rule.resource, res)
            });
            if is_saved {
                continue;
            }
            // 4. Agent rule (`Allow` / `Ask`) or built-in action default.
            let effective =
                agent_dec.unwrap_or_else(|| default_decision_for_action(&request.action, res));
            match effective {
                PermissionDecision::Deny => return PermissionDecision::Deny,
                PermissionDecision::Ask => any_ask = true,
                PermissionDecision::Allow => {}
            }
        }

        if any_ask {
            PermissionDecision::Ask
        } else {
            PermissionDecision::Allow
        }
    }
}

fn default_decision_for_action(action: &str, resource: &str) -> PermissionDecision {
    match action {
        "read" => {
            if is_sensitive_env_path(resource) {
                PermissionDecision::Ask
            } else {
                PermissionDecision::Allow
            }
        }
        "glob" | "grep" | "webfetch" | "skill" | "question" => PermissionDecision::Allow,
        _ => PermissionDecision::Ask,
    }
}

fn is_sensitive_env_path(resource: &str) -> bool {
    let file_name = std::path::Path::new(resource)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    (file_name == ".env" || file_name.starts_with(".env."))
        && !file_name.ends_with(".example")
        && !file_name.ends_with(".sample")
        && !file_name.ends_with(".template")
}

#[async_trait]
impl PermissionChecker for PermissionBroker {
    async fn authorize(
        &self,
        request: PermissionCheckRequest,
        cancel: CancellationToken,
    ) -> ToolResult<()> {
        match self.evaluate_policy(&request).await {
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
        let session = self
            .store
            .get_session(&request.session_id)
            .await
            .ok()
            .flatten();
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
                {
                    let mut guard = self.pending.lock().await;
                    guard.remove(&req_id);
                }
                self.bus.publish(
                    event_types::PERMISSION_REPLIED,
                    directory.as_deref(),
                    json!({
                        "id": req_id,
                        "requestID": req_id,
                        "sessionID": request.session_id,
                        "reply": "reject",
                        "decision": "reject",
                        "message": "cancelled",
                    }),
                );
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

fn match_ruleset_single(
    rules: &[PermissionRule],
    action: &str,
    resource: &str,
) -> Option<PermissionDecision> {
    let mut matched: Option<PermissionDecision> = None;
    for rule in rules {
        if !action_matches(&rule.action, action) {
            continue;
        }
        if pattern_matches(&rule.pattern, resource) {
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
    // Mirror TS wildcard semantics: `"git status *"` matches `"git status"` as well as `"git status -s"`.
    if let Some(prefix) = pattern.strip_suffix(" *")
        && (value == prefix || value.starts_with(&format!("{prefix} ")))
    {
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
