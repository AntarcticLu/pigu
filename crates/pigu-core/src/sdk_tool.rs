//! Cross-language SDK callback tool broker: registers external tools in [`ToolRegistry`],
//! dispatches `sdk.tool.requested` events when the model invokes them, and awaits replies via
//! HTTP (`POST /api/sdk/tool/call/{callID}/reply`) or stdio RPC (`tool.reply`).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use pigu_schema::event::event_types;
use pigu_schema::sdk::{SdkToolCallReply, SdkToolCallRequest, SdkToolSpec};
use pigu_tools::{Tool, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolResult};
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};
use uuid::Uuid;

use crate::bus::EventBus;
use crate::error::{CoreError, CoreResult};

const DEFAULT_SDK_TOOL_TIMEOUT_MS: u64 = 120_000;
const MIN_SDK_TOOL_TIMEOUT_MS: u64 = 1_000;
const MAX_SDK_TOOL_TIMEOUT_MS: u64 = 600_000;

struct PendingSdkToolCall {
    request: SdkToolCallRequest,
    directory: Option<String>,
    responder: oneshot::Sender<SdkToolCallReply>,
}

/// Manages dynamically registered cross-language SDK callback tools and in-flight invocations.
#[derive(Clone)]
pub struct SdkToolBroker {
    tools: ToolRegistry,
    bus: EventBus,
    specs: Arc<RwLock<BTreeMap<String, SdkToolSpec>>>,
    pending: Arc<Mutex<BTreeMap<String, PendingSdkToolCall>>>,
}

impl SdkToolBroker {
    /// Creates a new SDK callback tool broker bound to `tools` and `bus`.
    #[must_use]
    pub fn new(tools: ToolRegistry, bus: EventBus) -> Self {
        Self {
            tools,
            bus,
            specs: Arc::new(RwLock::new(BTreeMap::new())),
            pending: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Lists all currently registered SDK callback tools.
    #[must_use]
    pub fn list(&self) -> Vec<SdkToolSpec> {
        self.specs
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Registers or replaces an externally driven callback tool.
    ///
    /// Rejects invalid tool names and prevents shadowing built-in Pigu tools.
    pub fn register(&self, mut spec: SdkToolSpec) -> CoreResult<SdkToolSpec> {
        spec.name = spec.name.trim().to_owned();
        validate_tool_name(&spec.name)?;
        spec.description = spec.description.trim().to_owned();
        if spec.description.is_empty() {
            return Err(CoreError::InvalidRequest(
                "SDK tool `description` must not be empty".to_owned(),
            ));
        }
        if self.tools.has_builtin(&spec.name) {
            return Err(CoreError::Conflict {
                resource: spec.name.clone(),
                message: format!(
                    "SDK tool `{}` collides with a built-in Pigu tool",
                    spec.name
                ),
            });
        }
        spec.parameters = normalize_tool_schema(spec.parameters);
        spec.timeout_ms = Some(
            spec.timeout_ms
                .unwrap_or(DEFAULT_SDK_TOOL_TIMEOUT_MS)
                .clamp(MIN_SDK_TOOL_TIMEOUT_MS, MAX_SDK_TOOL_TIMEOUT_MS),
        );

        let callback_tool = Arc::new(CallbackTool {
            spec: spec.clone(),
            bus: self.bus.clone(),
            pending: Arc::clone(&self.pending),
        });
        self.tools.register_sdk_tool(
            callback_tool,
            spec.session_id.clone(),
            spec.owner_id.clone(),
        );
        if let Ok(mut guard) = self.specs.write() {
            guard.insert(spec.name.clone(), spec.clone());
        }

        self.bus.publish(
            event_types::SDK_TOOL_UPDATED,
            None,
            json!({ "action": "registered", "tool": spec }),
        );
        Ok(spec)
    }

    /// Unregisters one SDK callback tool by name and cancels any in-flight calls targeting it.
    pub async fn unregister(&self, name: &str) -> CoreResult<()> {
        let removed_registry = self.tools.unregister_sdk_tool(name);
        let removed_spec = self
            .specs
            .write()
            .ok()
            .and_then(|mut guard| guard.remove(name));
        if !removed_registry && removed_spec.is_none() {
            return Err(CoreError::SdkToolNotFound(name.to_owned()));
        }

        self.cancel_pending_matching(|req| req.name == name, "SDK tool was unregistered")
            .await;

        self.bus.publish(
            event_types::SDK_TOOL_UPDATED,
            None,
            json!({ "action": "unregistered", "name": name }),
        );
        Ok(())
    }

    /// Unregisters all SDK callback tools owned by `owner_id`, returning the removed names.
    pub async fn unregister_owner(&self, owner_id: &str) -> Vec<String> {
        let removed_names = self.tools.unregister_sdk_tools_by_owner(owner_id);
        if let Ok(mut guard) = self.specs.write() {
            for name in &removed_names {
                guard.remove(name);
            }
        }
        self.cancel_pending_matching(
            |req| req.owner_id.as_deref() == Some(owner_id),
            "SDK client disconnected",
        )
        .await;
        if !removed_names.is_empty() {
            self.bus.publish(
                event_types::SDK_TOOL_UPDATED,
                None,
                json!({
                    "action": "owner_cleared",
                    "ownerID": owner_id,
                    "names": removed_names,
                }),
            );
        }
        removed_names
    }

    /// Lists currently pending SDK callback tool invocations awaiting a reply.
    pub async fn list_pending_calls(
        &self,
        owner_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Vec<SdkToolCallRequest> {
        let guard = self.pending.lock().await;
        guard
            .values()
            .filter(|entry| {
                owner_id.is_none_or(|o| entry.request.owner_id.as_deref() == Some(o))
                    && session_id.is_none_or(|s| entry.request.session_id == s)
            })
            .map(|entry| entry.request.clone())
            .collect()
    }

    /// Delivers the result (or error) of a pending callback tool invocation.
    pub async fn reply(&self, call_id: &str, reply: SdkToolCallReply) -> CoreResult<()> {
        let removed = {
            let mut guard = self.pending.lock().await;
            guard.remove(call_id)
        };
        let Some(entry) = removed else {
            return Err(CoreError::SdkToolCallNotFound(call_id.to_owned()));
        };

        let is_error = reply
            .error
            .as_deref()
            .is_some_and(|msg| !msg.trim().is_empty());
        let dir = entry.directory.as_deref();
        let event_payload = json!({
            "callID": entry.request.call_id,
            "sessionID": entry.request.session_id,
            "name": entry.request.name,
            "isError": is_error,
        });
        let _ = entry.responder.send(reply);
        self.bus
            .publish(event_types::SDK_TOOL_REPLIED, dir, event_payload);
        Ok(())
    }

    /// Fails all pending calls cleanly during server/engine shutdown.
    pub async fn shutdown(&self) {
        self.cancel_pending_matching(|_| true, "Pigu engine is shutting down")
            .await;
    }

    async fn cancel_pending_matching(
        &self,
        predicate: impl Fn(&SdkToolCallRequest) -> bool,
        reason: &str,
    ) {
        let to_cancel: Vec<PendingSdkToolCall> = {
            let mut guard = self.pending.lock().await;
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, entry)| predicate(&entry.request))
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter().filter_map(|k| guard.remove(&k)).collect()
        };
        for entry in to_cancel {
            let _ = entry.responder.send(SdkToolCallReply {
                error: Some(reason.to_owned()),
                ..SdkToolCallReply::default()
            });
        }
    }
}

struct CallbackTool {
    spec: SdkToolSpec,
    bus: EventBus,
    pending: Arc<Mutex<BTreeMap<String, PendingSdkToolCall>>>,
}

#[async_trait]
impl Tool for CallbackTool {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn description(&self) -> &str {
        &self.spec.description
    }

    fn parameters_schema(&self) -> Value {
        self.spec.parameters.clone()
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let call_id = format!("sdkcall_{}", Uuid::new_v4().simple());
        let request = SdkToolCallRequest {
            call_id: call_id.clone(),
            session_id: ctx.session_id.clone(),
            name: self.spec.name.clone(),
            input,
            owner_id: self.spec.owner_id.clone(),
            created: now_millis(),
        };
        let (tx, rx) = oneshot::channel::<SdkToolCallReply>();
        let directory = ctx.cwd.display().to_string();

        {
            let mut guard = self.pending.lock().await;
            guard.insert(
                call_id.clone(),
                PendingSdkToolCall {
                    request: request.clone(),
                    directory: Some(directory.clone()),
                    responder: tx,
                },
            );
        }

        self.bus.publish(
            event_types::SDK_TOOL_REQUESTED,
            Some(&directory),
            serde_json::to_value(&request).unwrap_or(Value::Null),
        );

        let timeout_ms = self
            .spec
            .timeout_ms
            .unwrap_or(DEFAULT_SDK_TOOL_TIMEOUT_MS)
            .clamp(MIN_SDK_TOOL_TIMEOUT_MS, MAX_SDK_TOOL_TIMEOUT_MS);

        let reply = tokio::select! {
            res = rx => {
                match res {
                    Ok(reply) => reply,
                    Err(_) => {
                        return Err(ToolError::Execution(format!(
                            "SDK tool `{}` call channel closed before reply",
                            self.spec.name
                        )));
                    }
                }
            }
            () = ctx.cancel.cancelled() => {
                let mut guard = self.pending.lock().await;
                guard.remove(&call_id);
                return Err(ToolError::Cancelled);
            }
            () = tokio::time::sleep(Duration::from_millis(timeout_ms)) => {
                let mut guard = self.pending.lock().await;
                guard.remove(&call_id);
                return Err(ToolError::Execution(format!(
                    "SDK tool `{}` timed out after {timeout_ms} ms waiting for external reply",
                    self.spec.name
                )));
            }
        };

        if let Some(err_msg) = reply.error.filter(|s| !s.trim().is_empty()) {
            return Err(ToolError::Execution(err_msg));
        }

        if let Some(content) = reply.content
            && !content.is_empty()
        {
            return Ok(ToolOutput {
                content,
                metadata: reply.metadata,
                suspend_turn: false,
            });
        }

        let text = match reply.output {
            Some(Value::String(s)) => s,
            Some(Value::Null) | None => "OK".to_owned(),
            Some(other) => other.to_string(),
        };
        Ok(match reply.metadata {
            Some(meta) => ToolOutput::text_with_meta(text, meta),
            None => ToolOutput::text(text),
        })
    }
}

fn validate_tool_name(name: &str) -> CoreResult<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(CoreError::InvalidRequest(
            "SDK tool `name` must be 1..=64 characters".to_owned(),
        ));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphabetic()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(CoreError::InvalidRequest(format!(
            "invalid SDK tool name `{name}`: must match ^[a-zA-Z][a-zA-Z0-9_-]{{0,63}}$"
        )));
    }
    Ok(())
}

fn normalize_tool_schema(schema: Value) -> Value {
    match schema {
        Value::Object(mut map) => {
            map.entry("type".to_owned())
                .or_insert_with(|| Value::String("object".to_owned()));
            map.entry("properties".to_owned())
                .or_insert_with(|| json!({}));
            Value::Object(map)
        }
        _ => json!({ "type": "object", "properties": {} }),
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pigu_pty::memory::{MemoryStore, MemoryStoreConfig};
    use pigu_pty::skill::SkillDiscoveryConfig;
    use pigu_tools::{McpManager, TodoStore};
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::*;

    fn test_ctx(dir: &TempDir, session_id: &str) -> ToolContext {
        ToolContext {
            session_id: session_id.to_owned(),
            project_id: "proj_sdk".into(),
            cwd: dir.path().to_path_buf(),
            is_top_level_session: true,
            home_dir: dir.path().join("home"),
            memory: MemoryStore::new(MemoryStoreConfig {
                data_dir: dir.path().join("data"),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
            }),
            skill_config: SkillDiscoveryConfig {
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
            },
            todos: TodoStore::new(),
            http_client: pigu_providers::ProviderRegistry::empty()
                .http_client()
                .clone(),
            permission_checker: None,
            form_prompter: None,
            session_metadata: None,
            turn_metadata: None,
            extensions: Arc::new(pigu_tools::ToolExtensions::new()),
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn callback_tool_roundtrip_scoping_and_owner_cleanup() {
        let dir = TempDir::new().unwrap();
        let tools = ToolRegistry::with_defaults(McpManager::new());
        let bus = EventBus::default();
        let broker = SdkToolBroker::new(tools.clone(), bus.clone());

        // Built-in collision is rejected.
        let collide = broker.register(SdkToolSpec {
            name: "read".into(),
            description: "Attempt to shadow read".into(),
            parameters: json!({}),
            session_id: None,
            owner_id: None,
            timeout_ms: None,
        });
        assert!(matches!(collide, Err(CoreError::Conflict { .. })));

        // Register a session-scoped callback tool.
        broker
            .register(SdkToolSpec {
                name: "query_metrics".into(),
                description: "Query live service QPS".into(),
                parameters: json!({
                    "type": "object",
                    "properties": { "service": { "type": "string" } },
                    "required": ["service"]
                }),
                session_id: Some("ses_a".into()),
                owner_id: Some("sdk_client_1".into()),
                timeout_ms: Some(5_000),
            })
            .unwrap();

        let ctx_a = test_ctx(&dir, "ses_a");
        let ctx_b = test_ctx(&dir, "ses_b");
        assert!(
            tools
                .definitions_for(&ctx_a)
                .await
                .iter()
                .any(|d| d.name == "query_metrics")
        );
        assert!(
            !tools
                .definitions_for(&ctx_b)
                .await
                .iter()
                .any(|d| d.name == "query_metrics")
        );

        let mut rx = bus.subscribe();
        let broker_for_reply = broker.clone();
        let responder = tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if ev.event_type == event_types::SDK_TOOL_REQUESTED {
                    let call_id = ev.data["callID"].as_str().unwrap().to_owned();
                    let svc = ev.data["input"]["service"].as_str().unwrap().to_owned();
                    broker_for_reply
                        .reply(
                            &call_id,
                            SdkToolCallReply {
                                output: Some(json!({ "service": svc, "qps": 9001 })),
                                ..SdkToolCallReply::default()
                            },
                        )
                        .await
                        .unwrap();
                    break;
                }
            }
        });

        let out = tools
            .execute("query_metrics", json!({ "service": "payments" }), &ctx_a)
            .await
            .unwrap();
        responder.await.unwrap();
        assert!(out.as_combined_text().contains("9001"));
        assert!(out.as_combined_text().contains("payments"));

        // Owner cleanup removes all tools belonging to sdk_client_1.
        let removed = broker.unregister_owner("sdk_client_1").await;
        assert_eq!(removed, vec!["query_metrics".to_owned()]);
        assert_eq!(broker.list(), []);
        assert!(!tools.is_sdk_tool("query_metrics"));
    }
}
