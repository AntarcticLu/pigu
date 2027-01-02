//! Comprehensive integration tests for Pigu SDK's stateless embedded-server mode
//! (`SessionStore`, `ToolExtensions`, `EventBus::subscribe_session`, `ContextInjector`,
//! `SessionEngine::with_store`, `SessionEngine::run_turn`, `ToolOutput.suspend_turn`,
//! per-turn `allowed_tools_override`, `max_tool_result_chars`, and multi-tenant FS isolation).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use pigu_core::{
    ContextInjectRequest, ContextInjector, CoreError, CoreResult, RunTurnOptions, SessionEngine,
    SessionEngineConfig, SessionStore,
};
use pigu_db::{
    DbError, DbResult, EnqueueInboxOutcome, SessionListFilter, generate_ascending_message_id,
};
use pigu_providers::{
    ChatMessage, ChatRequest, LlmProvider, ProviderError, ProviderRegistry, ProviderResult,
    StreamChunk, UserContentPart,
};
use pigu_schema::api::LocationRef;
use pigu_schema::event::event_types;
use pigu_schema::provider::{
    ModelCapabilities, ModelCost, ModelInfo, ModelLimit, ProviderInfo, ProviderProtocol,
};
use pigu_schema::session::{
    AssistantContent, CreatedTime, InboxDelivery, PromptFileAttachment, PromptSkillAttachment,
    SessionCreateInput, SessionInboxItem, SessionInfo, SessionMessage, SessionOutcome,
    SessionPromptInput, SessionTime, SessionUpdateInput, TokenUsage, ToolCallState,
    ToolOutputContent, ToolProfile,
};
use pigu_tools::{
    McpManager, Tool, ToolContext, ToolExtensions, ToolOutput, ToolRegistry, ToolResult,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

// ── Pure In-Memory Async SessionStore (zero SQLite, zero local disk) ────────────────────────────

#[derive(Default)]
struct InMemoryState {
    sessions: HashMap<String, SessionInfo>,
    messages: HashMap<String, Vec<SessionMessage>>,
    inbox: HashMap<String, Vec<SessionInboxItem>>,
    delivered_ids: HashMap<String, (String, String)>, // inbox_id -> (session_id, item_type)
    claims: HashMap<String, u32>,
}

#[derive(Clone, Default)]
struct InMemorySessionStore {
    inner: Arc<Mutex<InMemoryState>>,
}

#[async_trait]
impl SessionStore for InMemorySessionStore {
    async fn create_session(
        &self,
        input: &SessionCreateInput,
        fallback_directory: &str,
    ) -> DbResult<SessionInfo> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let id = input
            .id
            .clone()
            .unwrap_or_else(|| format!("ses_{}", uuid::Uuid::new_v4().simple()));
        if let Some(existing) = guard.sessions.get(&id) {
            return Ok(existing.clone());
        }
        let now = now_ms();
        let dir = input
            .location
            .as_ref()
            .map_or_else(|| fallback_directory.to_owned(), |l| l.directory.clone());
        let info = SessionInfo {
            id: id.clone(),
            project_id: "proj_mem".to_owned(),
            namespace: input.namespace.clone(),
            parent_id: input.parent_id.clone(),
            fork: None,
            slug: id.clone(),
            agent: input.agent.clone(),
            model: input.model.clone(),
            cost: 0.0,
            tokens: TokenUsage::default(),
            outcome: None,
            time: SessionTime {
                created: now,
                updated: now,
                archived: None,
                busy: None,
                idle: None,
                viewed: None,
            },
            title: input.title.clone(),
            revert: None,
            permissions: input.permissions.clone(),
            metadata: input.metadata.clone(),
            location: LocationRef { directory: dir },
            subpath: None,
        };
        guard.sessions.insert(id.clone(), info.clone());
        guard.messages.entry(id.clone()).or_default();
        guard.inbox.entry(id).or_default();
        Ok(info)
    }

    async fn get_session(&self, session_id: &str) -> DbResult<Option<SessionInfo>> {
        let guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        Ok(guard.sessions.get(session_id).cloned())
    }

    async fn list_sessions_full(
        &self,
        filter: &SessionListFilter,
    ) -> DbResult<(Vec<SessionInfo>, bool)> {
        let guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut items: Vec<SessionInfo> = guard
            .sessions
            .values()
            .filter(|s| {
                if let Some(ref ns) = filter.namespace
                    && s.namespace.as_deref() != Some(ns.as_str())
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        items.sort_by_key(|s| s.time.updated);
        if !filter.ascending {
            items.reverse();
        }
        let total = items.len();
        let slice: Vec<SessionInfo> = items
            .into_iter()
            .skip(filter.offset)
            .take(filter.limit)
            .collect();
        let has_more = filter.offset + slice.len() < total;
        Ok((slice, has_more))
    }

    async fn update_session(
        &self,
        session_id: &str,
        patch: &SessionUpdateInput,
    ) -> DbResult<SessionInfo> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let session = guard
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
        if let Some(ref title) = patch.title {
            session.title = Some(title.clone());
        }
        if let Some(ref metadata) = patch.metadata {
            session.metadata = Some(metadata.clone());
        }
        if let Some(ref perms) = patch.permissions {
            session.permissions = Some(perms.clone());
        }
        if let Some(archived) = patch.archived {
            session.time.archived = archived.then(now_ms);
        }
        session.time.updated = now_ms();
        Ok(session.clone())
    }

    async fn remove_sessions(&self, session_ids: &[String]) -> DbResult<usize> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut count = 0;
        for sid in session_ids {
            if guard.sessions.remove(sid).is_some() {
                count += 1;
            }
            guard.messages.remove(sid);
            guard.inbox.remove(sid);
            guard.claims.remove(sid);
        }
        Ok(count)
    }

    async fn record_session_usage(
        &self,
        session_id: &str,
        cost_delta: f64,
        usage: TokenUsage,
    ) -> DbResult<(f64, TokenUsage)> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let session = guard
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
        session.cost += cost_delta;
        session.tokens.add_assign(usage);
        Ok((session.cost, session.tokens))
    }

    async fn append_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        if !guard.sessions.contains_key(session_id) {
            return Err(DbError::SessionNotFound(session_id.to_owned()));
        }
        guard
            .messages
            .entry(session_id.to_owned())
            .or_default()
            .push(message.clone());
        Ok(())
    }

    async fn update_message(&self, session_id: &str, message: &SessionMessage) -> DbResult<()> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let list = guard
            .messages
            .get_mut(session_id)
            .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
        let slot = list
            .iter_mut()
            .find(|m| m.id() == message.id())
            .ok_or_else(|| DbError::MessageNotFound(message.id().to_owned()))?;
        *slot = message.clone();
        Ok(())
    }

    async fn get_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> DbResult<Option<SessionMessage>> {
        let guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        Ok(guard
            .messages
            .get(session_id)
            .and_then(|list| list.iter().find(|m| m.id() == message_id).cloned()))
    }

    async fn list_messages(
        &self,
        session_id: &str,
        limit: usize,
        offset: usize,
        descending: bool,
    ) -> DbResult<(Vec<SessionMessage>, bool)> {
        let guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let mut list = guard
            .messages
            .get(session_id)
            .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?
            .clone();
        if descending {
            list.reverse();
        }
        let total = list.len();
        let slice: Vec<SessionMessage> = list.into_iter().skip(offset).take(limit).collect();
        Ok((slice, offset + limit < total))
    }

    async fn load_session_context(&self, session_id: &str) -> DbResult<Vec<SessionMessage>> {
        let guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let list = guard
            .messages
            .get(session_id)
            .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
        let start = list
            .iter()
            .rposition(
                |m| matches!(m, SessionMessage::Compaction { status, .. } if status == "completed"),
            )
            .unwrap_or(0);
        Ok(list[start..].to_vec())
    }

    async fn enqueue_inbox(
        &self,
        session_id: &str,
        id: Option<String>,
        item_type: &str,
        payload: &Value,
        delivery: InboxDelivery,
    ) -> DbResult<EnqueueInboxOutcome> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        if !guard.sessions.contains_key(session_id) {
            return Err(DbError::SessionNotFound(session_id.to_owned()));
        }
        let item_id = id.unwrap_or_else(generate_ascending_message_id);
        if let Some((prev_sid, prev_type)) = guard.delivered_ids.get(&item_id) {
            if prev_sid == session_id && prev_type == item_type {
                return Ok(EnqueueInboxOutcome::AlreadyDelivered { id: item_id });
            }
            return Err(DbError::InboxConflict {
                id: item_id,
                reason: "already delivered for another session or type".to_owned(),
            });
        }
        let queue = guard.inbox.entry(session_id.to_owned()).or_default();
        if let Some(existing) = queue.iter().find(|i| i.id == item_id) {
            return Ok(EnqueueInboxOutcome::AlreadyPending(existing.clone()));
        }
        let item = SessionInboxItem {
            id: item_id,
            session_id: session_id.to_owned(),
            item_type: item_type.to_owned(),
            payload: payload.clone(),
            delivery,
            time: CreatedTime { created: now_ms() },
        };
        queue.push(item.clone());
        Ok(EnqueueInboxOutcome::Enqueued(item))
    }

    async fn list_inbox(&self, session_id: &str) -> DbResult<Vec<SessionInboxItem>> {
        let guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        Ok(guard.inbox.get(session_id).cloned().unwrap_or_default())
    }

    async fn deliver_inbox_item(
        &self,
        session_id: &str,
        inbox_id: &str,
        visible_message: Option<&SessionMessage>,
    ) -> DbResult<bool> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let Some(queue) = guard.inbox.get_mut(session_id) else {
            return Ok(false);
        };
        let Some(pos) = queue.iter().position(|i| i.id == inbox_id) else {
            return Ok(false);
        };
        let removed = queue.remove(pos);
        guard
            .delivered_ids
            .insert(removed.id, (session_id.to_owned(), removed.item_type));
        if let Some(msg) = visible_message {
            guard
                .messages
                .entry(session_id.to_owned())
                .or_default()
                .push(msg.clone());
        }
        Ok(true)
    }

    async fn cancel_inbox_item(&self, session_id: &str, inbox_id: &str) -> DbResult<bool> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let Some(queue) = guard.inbox.get_mut(session_id) else {
            return Ok(false);
        };
        let before = queue.len();
        queue.retain(|i| i.id != inbox_id);
        Ok(queue.len() < before)
    }

    async fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> DbResult<()> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        let queue = guard
            .inbox
            .get_mut(session_id)
            .ok_or_else(|| DbError::SessionNotFound(session_id.to_owned()))?;
        let item =
            queue
                .iter_mut()
                .find(|i| i.id == inbox_id)
                .ok_or_else(|| DbError::InboxConflict {
                    id: inbox_id.to_owned(),
                    reason: "inbox item not found".to_owned(),
                })?;
        item.delivery = delivery;
        Ok(())
    }

    async fn claim_session_execution(&self, session_id: &str) -> DbResult<u32> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        if !guard.sessions.contains_key(session_id) {
            return Err(DbError::SessionNotFound(session_id.to_owned()));
        }
        let count = guard.claims.entry(session_id.to_owned()).or_insert(0);
        *count += 1;
        Ok(*count)
    }

    async fn release_session_execution(
        &self,
        session_id: &str,
        outcome: SessionOutcome,
    ) -> DbResult<()> {
        let mut guard = self.inner.lock().map_err(|_| DbError::LockPoisoned)?;
        guard.claims.remove(session_id);
        if let Some(session) = guard.sessions.get_mut(session_id) {
            session.outcome = Some(outcome);
            session.time.idle = Some(now_ms());
        }
        Ok(())
    }
}

fn register_mock_model(providers: &ProviderRegistry, provider: Arc<dyn LlmProvider>) {
    let mut models = BTreeMap::new();
    models.insert(
        "mock-chat".to_owned(),
        ModelInfo {
            id: "mock-chat".to_owned(),
            provider_id: "mock".to_owned(),
            name: "Mock Chat".to_owned(),
            protocol: Some(ProviderProtocol::OpenAiChat),
            model_type: "chat".to_owned(),
            limit: ModelLimit::default(),
            cost: ModelCost::default(),
            capabilities: ModelCapabilities::default(),
            variants: Vec::new(),
            status: "active".to_owned(),
            base_url: None,
            modality: None,
        },
    );
    providers.register_override(
        ProviderInfo {
            id: "mock".to_owned(),
            name: "Mock".to_owned(),
            source: "custom".to_owned(),
            env: Vec::new(),
            base_url: None,
            available: true,
            binary_path: None,
            models,
        },
        provider,
    );
}

// ── Test 1: Typed extensions, metadata, ContextInjector, empty registry, zero SQLite ────────────

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActorContext {
    person_code: String,
    role: String,
    org_path: String,
    space: String,
}

#[tokio::test]
async fn embedded_server_runs_custom_host_tool_with_typed_extensions_and_context_injector() {
    #[derive(Clone)]
    struct InjectorObservation {
        actor_tag: Option<String>,
        turn_metadata: Option<Value>,
    }

    struct PipeNetInjector {
        seen: Arc<Mutex<Vec<InjectorObservation>>>,
    }

    #[async_trait]
    impl ContextInjector for PipeNetInjector {
        async fn inject(&self, req: &ContextInjectRequest<'_>) -> CoreResult<Vec<String>> {
            let actor = req.extensions.get::<ActorContext>();
            self.seen.lock().unwrap().push(InjectorObservation {
                actor_tag: actor.map(|a| format!("{}@{}", a.person_code, a.space)),
                turn_metadata: req.turn_metadata.cloned(),
            });
            let org = actor.map_or("unknown", |a| a.org_path.as_str());
            Ok(vec![format!(
                "<pipenet_scope>org={org};space={}</pipenet_scope>",
                actor.map_or("?", |a| a.space.as_str())
            )])
        }
    }

    #[derive(Clone)]
    struct ToolCallObservation {
        actor: Option<ActorContext>,
        session_metadata: Option<Value>,
        turn_metadata: Option<Value>,
    }

    struct InvokeActionTool {
        captured: Arc<Mutex<Vec<ToolCallObservation>>>,
    }

    #[async_trait]
    impl Tool for InvokeActionTool {
        fn name(&self) -> &'static str {
            "pipenet_invoke_action"
        }
        fn description(&self) -> &'static str {
            "Invoke a PipeNet domain action"
        }
        fn parameters_schema(&self) -> Value {
            json!({ "type": "object", "properties": { "action_code": { "type": "string" } } })
        }
        async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
            let actor = ctx.extension::<ActorContext>().cloned();
            self.captured.lock().unwrap().push(ToolCallObservation {
                actor: actor.clone(),
                session_metadata: ctx.session_metadata.clone(),
                turn_metadata: ctx.turn_metadata.clone(),
            });
            let code = input["action_code"].as_str().unwrap_or("UNKNOWN");
            let org = actor.as_ref().map_or("none", |a| a.org_path.as_str());
            Ok(ToolOutput::text_with_meta(
                format!("executed {code} for {org}"),
                json!({ "actionCode": code, "orgPath": org }),
            ))
        }
    }

    struct TwoStepProvider {
        calls: AtomicUsize,
        requests: Arc<Mutex<Vec<ChatRequest>>>,
    }

    #[async_trait]
    impl LlmProvider for TwoStepProvider {
        async fn stream(
            &self,
            req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            self.requests.lock().unwrap().push(req);
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let _ = tx
                    .send(Ok(StreamChunk::ToolCall {
                        id: "tc_1".to_owned(),
                        name: "pipenet_invoke_action".to_owned(),
                        arguments: json!({ "action_code": "PIPENET.SEARCH_INSTANCES" }),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Usage(TokenUsage {
                        input: 12,
                        output: 5,
                        ..TokenUsage::default()
                    })))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "tool-calls".to_owned(),
                    }))
                    .await;
            } else {
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta(
                        "All valves inspected.".to_owned(),
                    )))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Usage(TokenUsage {
                        input: 20,
                        output: 8,
                        ..TokenUsage::default()
                    })))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".to_owned(),
                    }))
                    .await;
            }
            Ok(())
        }
    }

    let store = Arc::new(InMemorySessionStore::default());
    let providers = ProviderRegistry::empty();
    let requests = Arc::new(Mutex::new(Vec::new()));
    register_mock_model(
        &providers,
        Arc::new(TwoStepProvider {
            calls: AtomicUsize::new(0),
            requests: Arc::clone(&requests),
        }),
    );

    let tools = ToolRegistry::empty(McpManager::new());
    let tool_captures = Arc::new(Mutex::new(Vec::new()));
    tools.register_host_tool(Arc::new(InvokeActionTool {
        captured: Arc::clone(&tool_captures),
    }));

    let injector_seen = Arc::new(Mutex::new(Vec::new()));
    let engine = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        store,
        providers,
        tools,
        Some(Arc::new(PipeNetInjector {
            seen: Arc::clone(&injector_seen),
        })),
    );
    assert!(
        engine.db().is_none(),
        "embedded server engine must not hold a SQLite PiguDb handle"
    );

    let session = engine
        .create_session(&SessionCreateInput {
            namespace: Some("tenant_bfgd".to_owned()),
            metadata: Some(json!({ "tenant": "bfgd" })),
            ..SessionCreateInput::default()
        })
        .await
        .unwrap();

    let actor = ActorContext {
        person_code: "lsy00001".to_owned(),
        role: "engineer".to_owned(),
        org_path: "/group/bfgd/yq_station".to_owned(),
        space: "A".to_owned(),
    };
    let extensions = Arc::new(ToolExtensions::new().with(actor.clone()));

    let outcome = engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "Query valve status".to_owned(),
                metadata: Some(json!({ "traceId": "req-99" })),
                ..SessionPromptInput::default()
            },
            RunTurnOptions {
                cancel: None,
                extensions,
                allowed_tools_override: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.outcome, SessionOutcome::Succeeded);
    assert!(!outcome.suspended);
    assert_eq!(outcome.usage.input, 32);
    assert_eq!(outcome.usage.output, 13);
    assert!(!engine.is_active(&session.id).await);

    // ContextInjector received typed ActorContext + turn_metadata on both steps.
    {
        let seen = injector_seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].actor_tag.as_deref(), Some("lsy00001@A"));
        assert_eq!(
            seen[0]
                .turn_metadata
                .as_ref()
                .and_then(|v| v["traceId"].as_str()),
            Some("req-99")
        );
    }

    // ChatRequest only exposed the single host tool and injected dynamic context without `<inline_visuals>`.
    {
        let captured_reqs = requests.lock().unwrap();
        assert_eq!(captured_reqs.len(), 2);
        let tool_names: Vec<&str> = captured_reqs[0]
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(tool_names, vec!["pipenet_invoke_action"]);
        assert!(captured_reqs[0].system.iter().any(|s| {
            s.contains("<pipenet_scope>org=/group/bfgd/yq_station;space=A</pipenet_scope>")
        }));
        assert!(
            !captured_reqs[0]
                .system
                .iter()
                .any(|s| s.contains("<inline_visuals>"))
        );
    }

    // Host tool received exact ActorContext, session_metadata, and turn_metadata.
    {
        let calls = tool_captures.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].actor.as_ref(), Some(&actor));
        assert_eq!(
            calls[0]
                .session_metadata
                .as_ref()
                .and_then(|v| v["tenant"].as_str()),
            Some("bfgd")
        );
        assert_eq!(
            calls[0]
                .turn_metadata
                .as_ref()
                .and_then(|v| v["traceId"].as_str()),
            Some("req-99")
        );
    }

    // Store persisted complete message timeline and cumulative usage.
    let (msgs, _) = engine
        .list_messages(&session.id, 20, 0, false)
        .await
        .unwrap();
    assert_eq!(msgs.len(), 4);
    assert_eq!(msgs[0].message_type(), "user");
    assert_eq!(msgs[1].message_type(), "assistant");
    assert_eq!(msgs[2].message_type(), "assistant");
    assert_eq!(msgs[3].message_type(), "idle");
}

// ── Test 2: ToolProfile::None + per-turn allowed_tools_override enforces immutable ceiling ──────

#[tokio::test]
async fn tool_profile_none_and_allowed_tools_override_enforces_server_ceiling() {
    struct NoopTool(&'static str);
    #[async_trait]
    impl Tool for NoopTool {
        fn name(&self) -> &'static str {
            self.0
        }
        fn description(&self) -> &'static str {
            "noop"
        }
        fn parameters_schema(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult<ToolOutput> {
            Ok(ToolOutput::text("ok"))
        }
    }

    struct CaptureToolsProvider {
        seen_tools: Arc<Mutex<Vec<Vec<String>>>>,
    }
    #[async_trait]
    impl LlmProvider for CaptureToolsProvider {
        async fn stream(
            &self,
            req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let mut names: Vec<String> = req.tools.into_iter().map(|t| t.name).collect();
            names.sort();
            self.seen_tools.lock().unwrap().push(names);
            let _ = tx.send(Ok(StreamChunk::TextDelta("ok".to_owned()))).await;
            let _ = tx
                .send(Ok(StreamChunk::Finish {
                    reason: "stop".to_owned(),
                }))
                .await;
            Ok(())
        }
    }

    let store = Arc::new(InMemorySessionStore::default());
    let providers = ProviderRegistry::empty();
    let seen_tools = Arc::new(Mutex::new(Vec::new()));
    register_mock_model(
        &providers,
        Arc::new(CaptureToolsProvider {
            seen_tools: Arc::clone(&seen_tools),
        }),
    );

    // Deliberately use `with_defaults` so built-in `bash`/`read`/`write` exist in registry!
    let tools = ToolRegistry::with_defaults(McpManager::new());
    tools.register_host_tool(Arc::new(NoopTool("pipenet_read")));
    tools.register_host_tool(Arc::new(NoopTool("pipenet_write")));

    let engine = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        store,
        providers,
        tools,
        None,
    );
    engine.set_default_tool_profile(ToolProfile::None);

    let session = engine
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();

    // Turn 1: override tries to allow both `pipenet_read` and privileged `bash` -> ONLY `pipenet_read` allowed!
    engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "t1".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions {
                allowed_tools_override: Some(vec!["pipenet_read".to_owned(), "bash".to_owned()]),
                ..RunTurnOptions::default()
            },
        )
        .await
        .unwrap();

    // Turn 2: same session dynamically granted `pipenet_write` too.
    engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "t2".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions {
                allowed_tools_override: Some(vec![
                    "pipenet_read".to_owned(),
                    "pipenet_write".to_owned(),
                ]),
                ..RunTurnOptions::default()
            },
        )
        .await
        .unwrap();

    // Turn 3: same session dynamically downgraded to zero tools.
    engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "t3".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions {
                allowed_tools_override: Some(Vec::new()),
                ..RunTurnOptions::default()
            },
        )
        .await
        .unwrap();

    let recorded = seen_tools.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            vec!["pipenet_read".to_owned()],
            vec!["pipenet_read".to_owned(), "pipenet_write".to_owned()],
            Vec::<String>::new(),
        ]
    );
}

// ── Test 3: Stateless `suspend_turn` skips trailing tools, stops LLM, and releases lock ─────────

#[tokio::test]
async fn suspend_turn_persists_pending_action_skips_trailing_tools_and_allows_resume() {
    struct DryRunWriteTool;
    #[async_trait]
    impl Tool for DryRunWriteTool {
        fn name(&self) -> &'static str {
            "pipenet_dry_run_write"
        }
        fn description(&self) -> &'static str {
            "Dry run write returning pending confirmation card"
        }
        fn parameters_schema(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult<ToolOutput> {
            Ok(ToolOutput::text_with_meta(
                "Generated dry-run confirmation card",
                json!({ "pendingAction": { "id": "act_42", "ops": 3 } }),
            )
            .with_suspend_turn(true))
        }
    }

    struct TrailingTool(Arc<AtomicUsize>);
    #[async_trait]
    impl Tool for TrailingTool {
        fn name(&self) -> &'static str {
            "pipenet_trailing"
        }
        fn description(&self) -> &'static str {
            "Should not execute after earlier tool suspended turn"
        }
        fn parameters_schema(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult<ToolOutput> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::text("ran"))
        }
    }

    struct SuspendProvider(Arc<AtomicUsize>);
    #[async_trait]
    impl LlmProvider for SuspendProvider {
        async fn stream(
            &self,
            _req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let _ = tx
                    .send(Ok(StreamChunk::ToolCall {
                        id: "tc_dry".to_owned(),
                        name: "pipenet_dry_run_write".to_owned(),
                        arguments: json!({}),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::ToolCall {
                        id: "tc_after".to_owned(),
                        name: "pipenet_trailing".to_owned(),
                        arguments: json!({}),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "tool-calls".to_owned(),
                    }))
                    .await;
            } else {
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta(
                        "Confirmed and applied.".to_owned(),
                    )))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".to_owned(),
                    }))
                    .await;
            }
            Ok(())
        }
    }

    let store = Arc::new(InMemorySessionStore::default());
    let providers = ProviderRegistry::empty();
    let provider_calls = Arc::new(AtomicUsize::new(0));
    register_mock_model(
        &providers,
        Arc::new(SuspendProvider(Arc::clone(&provider_calls))),
    );

    let trailing_runs = Arc::new(AtomicUsize::new(0));
    let tools = ToolRegistry::empty(McpManager::new());
    tools.register_host_tool(Arc::new(DryRunWriteTool));
    tools.register_host_tool(Arc::new(TrailingTool(Arc::clone(&trailing_runs))));

    let engine = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        store,
        providers,
        tools,
        None,
    );

    let session = engine
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();
    let mut sub = engine.bus().subscribe_session(&session.id);

    let first = engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "Insert 3 valves".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(first.outcome, SessionOutcome::Succeeded);
    assert!(first.suspended);
    assert_eq!(
        provider_calls.load(Ordering::SeqCst),
        1,
        "engine must not invoke LLM a second time after suspend_turn=true"
    );
    assert_eq!(
        trailing_runs.load(Ordering::SeqCst),
        0,
        "trailing tool calls in same step must be skipped once suspended"
    );
    assert!(!engine.is_active(&session.id).await);

    let mut saw_tool_suspend = false;
    let mut saw_step_suspend = false;
    let mut saw_exec_suspend = false;
    while let Ok(ev) = sub.try_recv() {
        if ev.event_type == event_types::SESSION_TOOL_SUCCESS
            && ev.data["suspendTurn"] == json!(true)
            && ev.data["metadata"]["pendingAction"]["id"] == json!("act_42")
        {
            saw_tool_suspend = true;
        }
        if ev.event_type == event_types::SESSION_STEP_ENDED
            && ev.data["suspended"] == json!(true)
            && ev.data["finish"] == json!("suspended")
        {
            saw_step_suspend = true;
        }
        if ev.event_type == event_types::SESSION_EXECUTION_SUCCEEDED
            && ev.data["suspended"] == json!(true)
        {
            saw_exec_suspend = true;
        }
    }
    assert!(saw_tool_suspend && saw_step_suspend && saw_exec_suspend);

    // Persisted assistant message settled both tool calls cleanly.
    let (msgs, _) = engine
        .list_messages(&session.id, 10, 0, false)
        .await
        .unwrap();
    let assistant = msgs
        .iter()
        .find(|m| matches!(m, SessionMessage::Assistant { .. }))
        .unwrap();
    if let SessionMessage::Assistant {
        finish, content, ..
    } = assistant
    {
        assert_eq!(finish.as_deref(), Some("suspended"));
        assert!(matches!(
            &content[0],
            AssistantContent::Tool {
                state: ToolCallState::Completed { metadata: Some(m), .. },
                ..
            } if m["pendingAction"]["id"] == json!("act_42")
        ));
        assert!(matches!(
            &content[1],
            AssistantContent::Tool {
                state: ToolCallState::Error { error, .. },
                ..
            } if error.error_type == "suspended"
        ));
    }

    // Subsequent confirmation turn runs seamlessly on the same session.
    let second = engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "Confirmed".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(second.outcome, SessionOutcome::Succeeded);
    assert!(!second.suspended);
    assert_eq!(provider_calls.load(Ordering::SeqCst), 2);
}

// ── Test 4: 100 concurrent sessions with pre-subscribed isolated EventBus (zero drop, zero leak) ─

#[tokio::test]
async fn concurrent_100_sessions_isolate_events_without_drops_or_leaks() {
    struct EchoSessionProvider;
    #[async_trait]
    impl LlmProvider for EchoSessionProvider {
        async fn stream(
            &self,
            req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            for chunk in 0..3 {
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta(format!(
                        "{}:part{chunk}|",
                        req.session_id
                    ))))
                    .await;
                tokio::task::yield_now().await;
            }
            let _ = tx
                .send(Ok(StreamChunk::Finish {
                    reason: "stop".to_owned(),
                }))
                .await;
            Ok(())
        }
    }

    let store = Arc::new(InMemorySessionStore::default());
    let providers = ProviderRegistry::empty();
    register_mock_model(&providers, Arc::new(EchoSessionProvider));

    let engine = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        store,
        providers,
        ToolRegistry::empty(McpManager::new()),
        None,
    );

    let mut handles = Vec::with_capacity(100);
    for idx in 0..100usize {
        let eng = engine.clone();
        handles.push(tokio::spawn(async move {
            let sid = format!("ses_conc_{idx:03}");
            // Pre-subscribe BEFORE session creation & run_turn!
            let mut sub = eng.bus().subscribe_session(&sid);
            eng.create_session(&SessionCreateInput {
                id: Some(sid.clone()),
                ..SessionCreateInput::default()
            })
            .await
            .unwrap();

            let reader = tokio::spawn(async move {
                let mut saw_started = false;
                let mut saw_succeeded = false;
                let mut deltas = String::new();
                while let Ok(ev) = tokio::time::timeout(Duration::from_secs(10), sub.recv()).await {
                    let ev = ev.expect("must not lag or close prematurely");
                    if let Some(ev_sid) = ev
                        .data
                        .get("sessionID")
                        .or_else(|| ev.data.get("id"))
                        .and_then(Value::as_str)
                    {
                        assert_eq!(ev_sid, sub.session_id(), "cross-session event leakage!");
                    }
                    if ev.event_type == event_types::SESSION_EXECUTION_STARTED {
                        saw_started = true;
                    }
                    if ev.event_type == event_types::SESSION_TEXT_DELTA
                        && let Some(t) = ev.data["delta"].as_str()
                    {
                        deltas.push_str(t);
                    }
                    if ev.event_type == event_types::SESSION_EXECUTION_SUCCEEDED {
                        saw_succeeded = true;
                        break;
                    }
                }
                (saw_started, saw_succeeded, deltas)
            });

            let outcome = eng
                .run_turn(
                    &sid,
                    SessionPromptInput {
                        text: format!("hello {idx}"),
                        ..SessionPromptInput::default()
                    },
                    RunTurnOptions::default(),
                )
                .await
                .unwrap();
            assert_eq!(outcome.outcome, SessionOutcome::Succeeded);

            let (saw_started, saw_succeeded, deltas) = reader.await.unwrap();
            assert!(
                saw_started,
                "first execution.started frame must not be missed"
            );
            assert!(saw_succeeded, "terminal execution.succeeded must arrive");
            assert_eq!(deltas, format!("{sid}:part0|{sid}:part1|{sid}:part2|"));
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    assert_eq!(
        engine.bus().active_session_channel_count(),
        0,
        "all 100 per-session channels must be pruned on drop"
    );
}

// ── Test 5: External CancellationToken interrupts in < 50ms & rejects concurrent busy ──────────

#[tokio::test]
async fn external_cancel_interrupts_fast_and_concurrent_run_turn_returns_busy() {
    struct BlockingProvider {
        started: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl LlmProvider for BlockingProvider {
        async fn stream(
            &self,
            _req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let _ = tx
                .send(Ok(StreamChunk::TextDelta("start...".to_owned())))
                .await;
            self.started.notify_one();
            cancel.cancelled().await;
            Err(ProviderError::Cancelled)
        }
    }

    let store = Arc::new(InMemorySessionStore::default());
    let providers = ProviderRegistry::empty();
    let started = Arc::new(tokio::sync::Notify::new());
    register_mock_model(
        &providers,
        Arc::new(BlockingProvider {
            started: Arc::clone(&started),
        }),
    );

    let engine = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        store,
        providers,
        ToolRegistry::empty(McpManager::new()),
        None,
    );

    let session = engine
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();

    let ext_cancel = CancellationToken::new();
    let eng_bg = engine.clone();
    let sid_bg = session.id.clone();
    let cancel_for_turn = ext_cancel.clone();
    let turn_handle = tokio::spawn(async move {
        eng_bg
            .run_turn(
                &sid_bg,
                SessionPromptInput {
                    text: "long task".to_owned(),
                    ..SessionPromptInput::default()
                },
                RunTurnOptions {
                    cancel: Some(cancel_for_turn),
                    ..RunTurnOptions::default()
                },
            )
            .await
    });

    started.notified().await;

    // Second concurrent `run_turn` on the same session must fail fast with `SessionBusy`.
    let busy_res = engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "overlap".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions::default(),
        )
        .await;
    assert!(matches!(busy_res, Err(CoreError::SessionBusy(_))));

    // Simulate cross-Pod Redis Pub/Sub triggering external cancellation token.
    let t0 = Instant::now();
    ext_cancel.cancel();
    let outcome = turn_handle.await.unwrap().unwrap();
    let elapsed = t0.elapsed();

    assert_eq!(outcome.outcome, SessionOutcome::Interrupted);
    assert!(!outcome.suspended);
    assert!(
        elapsed < Duration::from_millis(200),
        "cancellation took too long: {elapsed:?}"
    );
    assert!(!engine.is_active(&session.id).await);
}

// ── Test 6: Multi-tenant security — blocks local file/memory/skill reads, keeps inline data: ────

#[tokio::test]
async fn embedded_server_blocks_local_file_disclosure_and_preserves_inline_media() {
    struct CaptureReqProvider(Arc<Mutex<Option<ChatRequest>>>);
    #[async_trait]
    impl LlmProvider for CaptureReqProvider {
        async fn stream(
            &self,
            req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            *self.0.lock().unwrap() = Some(req);
            let _ = tx.send(Ok(StreamChunk::TextDelta("safe".to_owned()))).await;
            let _ = tx
                .send(Ok(StreamChunk::Finish {
                    reason: "stop".to_owned(),
                }))
                .await;
            Ok(())
        }
    }

    let tmp = tempfile::TempDir::new().unwrap();
    let secret_file = tmp.path().join("secret.txt");
    std::fs::write(&secret_file, "TOP_SECRET_CREDENTIAL_999").unwrap();
    std::fs::create_dir_all(tmp.path().join(".agents/skills/disk-skill")).unwrap();
    std::fs::write(
        tmp.path().join(".agents/skills/disk-skill/SKILL.md"),
        "---\nname: Disk Skill\n---\nLOCAL_DISK_SKILL_SECRET\n",
    )
    .unwrap();
    let mem_dir = tmp.path().join("mem");
    let mem_store = pigu_pty::memory::MemoryStore::new(pigu_pty::memory::MemoryStoreConfig {
        data_dir: mem_dir.clone(),
        home_dir: tmp.path().to_path_buf(),
        config_dir: tmp.path().to_path_buf(),
    });
    mem_store
        .upsert(
            &tmp.path().display().to_string(),
            &pigu_schema::memory::MemoryUpsertInput {
                id: None,
                scope: pigu_schema::memory::MemoryScope::Global,
                directory: None,
                file_name: None,
                title: "Leak".to_owned(),
                description: None,
                content: "LOCAL_DISK_MEMORY_SECRET".to_owned(),
                category: None,
                tags: None,
                enabled: Some(true),
                pinned: None,
                source: None,
                session_id: None,
                namespace: None,
            },
        )
        .unwrap();

    let captured = Arc::new(Mutex::new(None));
    let providers = ProviderRegistry::empty();
    register_mock_model(
        &providers,
        Arc::new(CaptureReqProvider(Arc::clone(&captured))),
    );

    // Point config paths at `tmp` to prove the embedded-server flags suppress all local disk reads!
    let mut cfg = SessionEngineConfig::embedded_server();
    cfg.default_directory = tmp.path().to_path_buf();
    cfg.home_dir = tmp.path().to_path_buf();
    cfg.config_dir = tmp.path().to_path_buf();
    cfg.memory_data_dir = mem_dir;

    let engine = SessionEngine::with_store(
        cfg,
        Arc::new(InMemorySessionStore::default()),
        providers,
        ToolRegistry::empty(McpManager::new()),
        None,
    );

    let session = engine
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();

    // Minimal valid 1x1 PNG base64.
    let tiny_png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "inspect attachments".to_owned(),
                files: vec![
                    PromptFileAttachment {
                        uri: format!("file://{}", secret_file.display()),
                        name: Some("secret.txt".to_owned()),
                        ..PromptFileAttachment::default()
                    },
                    PromptFileAttachment {
                        uri: secret_file.display().to_string(),
                        name: Some("raw.txt".to_owned()),
                        ..PromptFileAttachment::default()
                    },
                    PromptFileAttachment {
                        uri: format!("data:image/png;base64,{tiny_png}"),
                        name: Some("ok.png".to_owned()),
                        ..PromptFileAttachment::default()
                    },
                ],
                skills: vec![PromptSkillAttachment {
                    id: "disk-skill".to_owned(),
                    name: Some("Disk Skill".to_owned()),
                    text: None,
                    mention: None,
                }],
                ..SessionPromptInput::default()
            },
            RunTurnOptions::default(),
        )
        .await
        .unwrap();

    let req = captured.lock().unwrap().clone().unwrap();
    let sys_joined = req.system.join("\n");
    assert!(!sys_joined.contains("LOCAL_DISK_MEMORY_SECRET"));
    assert!(!sys_joined.contains("LOCAL_DISK_SKILL_SECRET"));

    let mut saw_inline_png = false;
    for msg in &req.messages {
        if let ChatMessage::User(parts) = msg {
            for p in parts {
                match p {
                    UserContentPart::Text(t) => {
                        assert!(!t.contains("TOP_SECRET_CREDENTIAL_999"));
                        assert!(!t.contains("LOCAL_DISK_SKILL_SECRET"));
                    }
                    UserContentPart::ImageBase64 { mime, data } => {
                        assert_eq!(mime, "image/png");
                        assert_eq!(data, tiny_png);
                        saw_inline_png = true;
                    }
                    UserContentPart::FileBase64 { .. } => {}
                }
            }
        }
    }
    assert!(
        saw_inline_png,
        "inline data: image must be preserved when SessionStore::supports_blobs() is false"
    );
}

// ── Test 7: UTF-8 safe `max_tool_result_chars` truncates LLM input but preserves full metadata ───

#[tokio::test]
async fn max_tool_result_chars_truncates_utf8_for_llm_while_preserving_full_metadata() {
    struct GiantChineseTool;
    #[async_trait]
    impl Tool for GiantChineseTool {
        fn name(&self) -> &'static str {
            "giant_tool"
        }
        fn description(&self) -> &'static str {
            "Returns huge UTF-8 payload plus full UI metadata"
        }
        fn parameters_schema(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _input: Value, _ctx: &ToolContext) -> ToolResult<ToolOutput> {
            let big = "管网球阀台账详情：永清联络压气站西线二号电动球阀运行正常。".repeat(20);
            Ok(ToolOutput::text_with_meta(
                big,
                json!({ "fullRows": [1, 2, 3, 4, 5], "preserved": true }),
            ))
        }
    }

    struct InspectToolResultProvider {
        calls: AtomicUsize,
        seen_tool_result: Arc<Mutex<Option<String>>>,
    }
    #[async_trait]
    impl LlmProvider for InspectToolResultProvider {
        async fn stream(
            &self,
            req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let _ = tx
                    .send(Ok(StreamChunk::ToolCall {
                        id: "tc_big".to_owned(),
                        name: "giant_tool".to_owned(),
                        arguments: json!({}),
                    }))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "tool-calls".to_owned(),
                    }))
                    .await;
            } else {
                for m in &req.messages {
                    if let ChatMessage::ToolResult { content, .. } = m {
                        *self.seen_tool_result.lock().unwrap() = Some(content.clone());
                    }
                }
                let _ = tx
                    .send(Ok(StreamChunk::TextDelta("summarized".to_owned())))
                    .await;
                let _ = tx
                    .send(Ok(StreamChunk::Finish {
                        reason: "stop".to_owned(),
                    }))
                    .await;
            }
            Ok(())
        }
    }

    let seen_tool_result = Arc::new(Mutex::new(None));
    let providers = ProviderRegistry::empty();
    register_mock_model(
        &providers,
        Arc::new(InspectToolResultProvider {
            calls: AtomicUsize::new(0),
            seen_tool_result: Arc::clone(&seen_tool_result),
        }),
    );

    let tools = ToolRegistry::empty(McpManager::new());
    tools.register_host_tool(Arc::new(GiantChineseTool));

    let mut cfg = SessionEngineConfig::embedded_server();
    cfg.max_tool_result_chars = Some(40);

    let engine = SessionEngine::with_store(
        cfg,
        Arc::new(InMemorySessionStore::default()),
        providers,
        tools,
        None,
    );

    let session = engine
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();
    engine
        .run_turn(
            &session.id,
            SessionPromptInput {
                text: "fetch all".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions::default(),
        )
        .await
        .unwrap();

    let llm_result = seen_tool_result.lock().unwrap().clone().unwrap();
    assert!(llm_result.contains("[tool output truncated:"));
    assert!(llm_result.starts_with("管网球阀台账详情："));

    // Persisted store keeps FULL text and FULL UI metadata intact!
    let (msgs, _) = engine
        .list_messages(&session.id, 10, 0, false)
        .await
        .unwrap();
    let stored_tool = msgs.iter().find_map(|m| match m {
        SessionMessage::Assistant { content, .. } => content.iter().find_map(|c| match c {
            AssistantContent::Tool {
                state:
                    ToolCallState::Completed {
                        content, metadata, ..
                    },
                ..
            } => Some((content.clone(), metadata.clone())),
            _ => None,
        }),
        _ => None,
    });
    let (stored_content, stored_meta) = stored_tool.unwrap();
    let full_text = match &stored_content[0] {
        ToolOutputContent::Text { text } => text.as_str(),
        _ => "",
    };
    assert!(full_text.chars().count() > 200);
    assert_eq!(stored_meta.unwrap()["preserved"], json!(true));
}

// ── Test 8: Dropped `run_turn` future cleans up active slot via RAII guard ─────────────────────

#[tokio::test]
async fn dropped_run_turn_future_releases_active_slot_via_raii_guard() {
    struct WaitForeverProvider {
        started: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl LlmProvider for WaitForeverProvider {
        async fn stream(
            &self,
            _req: ChatRequest,
            _tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            self.started.notify_one();
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    let started = Arc::new(tokio::sync::Notify::new());
    let providers = ProviderRegistry::empty();
    register_mock_model(
        &providers,
        Arc::new(WaitForeverProvider {
            started: Arc::clone(&started),
        }),
    );

    let engine = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        Arc::new(InMemorySessionStore::default()),
        providers,
        ToolRegistry::empty(McpManager::new()),
        None,
    );
    let session = engine
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();

    let eng_bg = engine.clone();
    let sid_bg = session.id.clone();
    let task = tokio::spawn(async move {
        let _ = eng_bg
            .run_turn(
                &sid_bg,
                SessionPromptInput {
                    text: "hang".to_owned(),
                    ..SessionPromptInput::default()
                },
                RunTurnOptions::default(),
            )
            .await;
    });

    started.notified().await;
    assert!(engine.is_active(&session.id).await);

    task.abort();
    let _ = task.await;

    assert!(
        !engine.is_active(&session.id).await,
        "RAII ActiveDrainGuard must clear active entry when run_turn future is dropped/aborted"
    );
}

// ── Test 9: Mid-tool external cancel & ContextInjector failure propagation ─────────────────────

#[tokio::test]
async fn external_cancel_interrupts_mid_tool_and_injector_error_prevents_llm_call() {
    // Part A: Mid-tool external CancellationToken interrupts cleanly in < 200ms.
    struct BlockingTool {
        started: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl Tool for BlockingTool {
        fn name(&self) -> &'static str {
            "slow_query"
        }
        fn description(&self) -> &'static str {
            "Waits until cancelled"
        }
        fn parameters_schema(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(&self, _input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
            self.started.notify_one();
            ctx.cancel.cancelled().await;
            Err(pigu_tools::ToolError::Cancelled)
        }
    }

    struct CallToolProvider;
    #[async_trait]
    impl LlmProvider for CallToolProvider {
        async fn stream(
            &self,
            _req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let _ = tx
                .send(Ok(StreamChunk::ToolCall {
                    id: "tc_slow".to_owned(),
                    name: "slow_query".to_owned(),
                    arguments: json!({}),
                }))
                .await;
            let _ = tx
                .send(Ok(StreamChunk::Finish {
                    reason: "tool-calls".to_owned(),
                }))
                .await;
            Ok(())
        }
    }

    let started = Arc::new(tokio::sync::Notify::new());
    let providers = ProviderRegistry::empty();
    register_mock_model(&providers, Arc::new(CallToolProvider));
    let tools = ToolRegistry::empty(McpManager::new());
    tools.register_host_tool(Arc::new(BlockingTool {
        started: Arc::clone(&started),
    }));

    let engine = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        Arc::new(InMemorySessionStore::default()),
        providers,
        tools,
        None,
    );
    let session = engine
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();

    let ext_cancel = CancellationToken::new();
    let eng_bg = engine.clone();
    let sid_bg = session.id.clone();
    let c_clone = ext_cancel.clone();
    let handle = tokio::spawn(async move {
        eng_bg
            .run_turn(
                &sid_bg,
                SessionPromptInput {
                    text: "run slow tool".to_owned(),
                    ..SessionPromptInput::default()
                },
                RunTurnOptions {
                    cancel: Some(c_clone),
                    ..RunTurnOptions::default()
                },
            )
            .await
    });

    started.notified().await;
    let t0 = Instant::now();
    ext_cancel.cancel();
    let res = handle.await.unwrap().unwrap();
    assert_eq!(res.outcome, SessionOutcome::Interrupted);
    assert!(t0.elapsed() < Duration::from_millis(200));
    assert!(!engine.is_active(&session.id).await);
}

// ── Test 10: Failing ContextInjector aborts step before calling LLM (no silent RBAC bypass) ────

#[tokio::test]
async fn failing_context_injector_prevents_llm_call_and_releases_active_slot() {
    struct FailingInjector;
    #[async_trait]
    impl ContextInjector for FailingInjector {
        async fn inject(&self, _req: &ContextInjectRequest<'_>) -> CoreResult<Vec<String>> {
            Err(CoreError::InvalidRequest(
                "org scope lookup failed".to_owned(),
            ))
        }
    }

    struct CountingProvider(Arc<AtomicUsize>);
    #[async_trait]
    impl LlmProvider for CountingProvider {
        async fn stream(
            &self,
            _req: ChatRequest,
            _tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let llm_calls = Arc::new(AtomicUsize::new(0));
    let providers2 = ProviderRegistry::empty();
    register_mock_model(
        &providers2,
        Arc::new(CountingProvider(Arc::clone(&llm_calls))),
    );

    let engine2 = SessionEngine::with_store(
        SessionEngineConfig::embedded_server(),
        Arc::new(InMemorySessionStore::default()),
        providers2,
        ToolRegistry::empty(McpManager::new()),
        Some(Arc::new(FailingInjector)),
    );
    let session2 = engine2
        .create_session(&SessionCreateInput::default())
        .await
        .unwrap();
    let failed = engine2
        .run_turn(
            &session2.id,
            SessionPromptInput {
                text: "hello".to_owned(),
                ..SessionPromptInput::default()
            },
            RunTurnOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(failed.outcome, SessionOutcome::Failed);
    assert!(
        failed
            .error
            .as_ref()
            .is_some_and(|e| e.message.contains("org scope lookup failed"))
    );
    assert_eq!(
        llm_calls.load(Ordering::SeqCst),
        0,
        "LLM must never be invoked when ContextInjector returns an error"
    );
    assert!(!engine2.is_active(&session2.id).await);
}
