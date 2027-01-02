//! Multi-Agent Team / Swarm orchestrator: shared group-chat board with `@mention` routing,
//! shared task board, Git worktree isolation & merge, cross-SSH workers, and 3 Swarm tools.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use pigu_core::SessionEngine;
use pigu_schema::api::LocationRef;
use pigu_schema::event::event_types;
use pigu_schema::permission::{PermissionDecision, PermissionRule};
use pigu_schema::session::{
    AssistantContent, InboxDelivery, SessionCreateInput, SessionMessage, SessionSyntheticInput,
    ToolCallState,
};
use pigu_schema::swarm::{
    LEADER_NAME, RemoteExecutionTarget, SWARM_MEMBER_METADATA_KEY, SWARM_ROLE_METADATA_KEY,
    SWARM_ROOT_SESSION_METADATA_KEY, SwarmAddMemberInput, SwarmBoardMessage, SwarmMemberRole,
    SwarmMemberStatus, SwarmMergeWorktreeResult, SwarmMessageKind, SwarmPostInput,
    SwarmRemoveMemberInput, SwarmSetMemberModelInput, SwarmSetMemberTargetInput,
    SwarmSetMemberWorkspaceInput, SwarmSnapshot, SwarmSnapshotInput, SwarmStopAllInput,
    SwarmTaskItem, SwarmTaskStatus, SwarmToolActivity, SwarmToolStatus, SwarmWorkspaceMode,
    SwarmWorktreeActionInput, SwarmWorktreeDiffResult, SwarmWorktreeStats, extract_mentions,
    is_valid_worker_name, normalize_worker_name,
};
use pigu_tools::{Tool, ToolContext, ToolError, ToolOutput, ToolResult};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::error::{SwarmError, SwarmResult};
use crate::remote::{
    RemoteServerRegistry, build_remote_permissions, extract_remote_assistant_result,
};
use crate::store::{
    DraftWorker, MAX_AUTO_WAKE_CHAIN, MAX_BOARD_MESSAGES, MAX_TOOL_HISTORY, StoredMember,
    StoredSwarm, delete_swarm, format_model_ref, normalize_directory, now_millis,
    parse_model_ref_str, read_draft_store, read_swarm, write_draft_store, write_swarm,
};
use crate::worktree::{
    create_worktree, diff_worktree, inspect_worktree, is_git_repo_with_head, merge_worktree,
    remove_worktree,
};

/// Central runtime manager for Pigu Team / Swarm multi-agent orchestration.
#[derive(Clone)]
pub struct SwarmManager {
    inner: Arc<SwarmInner>,
}

struct SwarmInner {
    engine: SessionEngine,
    remotes: RemoteServerRegistry,
    data_dir: PathBuf,
    /// In-memory cache of loaded Swarms keyed by `swarm_id`.
    swarms: Mutex<BTreeMap<String, StoredSwarm>>,
    /// Reverse index mapping any member `session_id` -> `(swarm_id, member_name)`.
    session_index: Mutex<BTreeMap<String, (String, String)>>,
}

impl SwarmManager {
    /// Creates a new [`SwarmManager`] backed by `engine`, `remotes`, and `data_dir`, subscribing
    /// to live [`SessionEngine`] bus events for real-time status, tool cards, leader board sync,
    /// and root-session deletion cleanup.
    #[must_use]
    pub fn new(engine: SessionEngine, remotes: RemoteServerRegistry, data_dir: PathBuf) -> Self {
        let mgr = Self {
            inner: Arc::new(SwarmInner {
                engine,
                remotes,
                data_dir,
                swarms: Mutex::new(BTreeMap::new()),
                session_index: Mutex::new(BTreeMap::new()),
            }),
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            let listener = mgr.clone();
            tokio::spawn(async move {
                listener.run_event_loop().await;
            });
        }
        mgr
    }

    async fn run_event_loop(self) {
        let mut rx = self.inner.engine.bus().subscribe();
        loop {
            match rx.recv().await {
                Ok(envelope) => {
                    self.handle_bus_event(&envelope.event_type, &envelope.data)
                        .await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    async fn handle_bus_event(&self, event_type: &str, data: &Value) {
        let session_id = data
            .get("sessionID")
            .and_then(Value::as_str)
            .or_else(|| data.get("id").and_then(Value::as_str))
            .unwrap_or_default();
        if session_id.is_empty() {
            return;
        }

        if event_type == event_types::SESSION_DELETED {
            self.cleanup_deleted_session(session_id).await;
            return;
        }

        let Some((swarm_id, member_name)) = self.lookup_indexed_member(session_id).await else {
            return;
        };

        match event_type {
            event_types::SESSION_EXECUTION_STARTED => {
                let mut wake_user_prompt: Option<String> = None;
                if let Ok(mut swarm) = self.ensure_swarm(&swarm_id, "").await {
                    let now = now_millis();
                    let mut is_leader = false;
                    if let Some(m) = swarm.members.iter_mut().find(|m| m.name == member_name)
                        && m.status != SwarmMemberStatus::Killed
                    {
                        is_leader = m.role == SwarmMemberRole::Leader;
                        m.status = SwarmMemberStatus::Working;
                        m.updated_at = now;
                    }
                    // If user prompted the leader directly via chat composer, mirror the prompt onto
                    // the Swarm board and wake any explicitly `@mentioned` workers.
                    if is_leader
                        && let Some((msg_time, user_text)) =
                            self.latest_local_user_text(session_id).await
                    {
                        let last_user_board = swarm
                            .messages
                            .iter()
                            .rev()
                            .find(|m| m.from == "user")
                            .map(|m| (m.created_at, m.text.as_str()));
                        let is_new = match last_user_board {
                            Some((ts, txt)) => {
                                msg_time > ts.saturating_add(250) && txt != user_text
                            }
                            None => true,
                        };
                        if is_new {
                            let known_names: Vec<String> = swarm
                                .members
                                .iter()
                                .filter(|m| m.status != SwarmMemberStatus::Killed)
                                .map(|m| m.name.clone())
                                .collect();
                            let mentions = extract_mentions(&user_text, &known_names);
                            let worker_mentioned = mentions.iter().any(|m| {
                                m != LEADER_NAME && (m == "all" || known_names.contains(m))
                            });
                            if worker_mentioned {
                                wake_user_prompt = Some(user_text);
                            } else {
                                swarm.messages.push(SwarmBoardMessage {
                                    id: format!(
                                        "bmsg_{}",
                                        &Uuid::new_v4().simple().to_string()[..12]
                                    ),
                                    swarm_id: swarm.swarm_id.clone(),
                                    from: "user".to_owned(),
                                    mentions,
                                    text: user_text,
                                    kind: SwarmMessageKind::Chat,
                                    created_at: now,
                                });
                                if swarm.messages.len() > MAX_BOARD_MESSAGES {
                                    let excess = swarm.messages.len() - MAX_BOARD_MESSAGES;
                                    swarm.messages.drain(..excess);
                                }
                                swarm.auto_wake_chain_count = 0;
                            }
                        }
                    }
                    swarm.updated_at = now;
                    let _ = self.save_and_notify(&swarm).await;
                }
                if let Some(prompt_text) = wake_user_prompt {
                    let _ = self
                        .post_internal(&swarm_id, "user", &prompt_text, SwarmMessageKind::Chat)
                        .await;
                }
            }
            event_types::SESSION_EXECUTION_SUCCEEDED
            | event_types::SESSION_EXECUTION_FAILED
            | event_types::SESSION_EXECUTION_INTERRUPTED => {
                let mut leader_mention_post: Option<String> = None;
                if let Ok(mut swarm) = self.ensure_swarm(&swarm_id, "").await {
                    let now = now_millis();
                    let mut is_leader = false;
                    if let Some(m) = swarm.members.iter_mut().find(|m| m.name == member_name)
                        && m.status != SwarmMemberStatus::Killed
                    {
                        is_leader = m.role == SwarmMemberRole::Leader;
                        m.status = if event_type == event_types::SESSION_EXECUTION_FAILED {
                            SwarmMemberStatus::Error
                        } else if is_leader {
                            SwarmMemberStatus::Idle
                        } else {
                            SwarmMemberStatus::Waiting
                        };
                        if event_type == event_types::SESSION_EXECUTION_FAILED {
                            m.last_error = data
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned);
                        } else {
                            m.last_error = None;
                        }
                        m.updated_at = now;
                    }
                    if is_leader
                        && event_type == event_types::SESSION_EXECUTION_SUCCEEDED
                        && let Some((msg_time, reply_text)) =
                            self.latest_local_assistant_text(session_id).await
                    {
                        let already_posted = swarm.messages.iter().any(|m| {
                            m.from == LEADER_NAME
                                && (m.created_at >= msg_time || m.text.trim() == reply_text.trim())
                        });
                        if !already_posted {
                            let known_names: Vec<String> = swarm
                                .members
                                .iter()
                                .filter(|m| {
                                    m.status != SwarmMemberStatus::Killed && m.name != LEADER_NAME
                                })
                                .map(|m| m.name.clone())
                                .collect();
                            let mentions = extract_mentions(&reply_text, &known_names);
                            if !mentions.is_empty() {
                                leader_mention_post = Some(reply_text);
                            }
                        }
                    }
                    self.refresh_worktree_stats(&mut swarm).await;
                    swarm.updated_at = now;
                    let _ = self.save_and_notify(&swarm).await;
                }
                if let Some(reply_text) = leader_mention_post {
                    let _ = self
                        .post_internal(&swarm_id, LEADER_NAME, &reply_text, SwarmMessageKind::Chat)
                        .await;
                }
            }
            event_types::SESSION_TOOL_CALLED
            | event_types::SESSION_TOOL_SUCCESS
            | event_types::SESSION_TOOL_FAILED => {
                let tool_id = data.get("id").and_then(Value::as_str).unwrap_or_default();
                if tool_id.is_empty() {
                    return;
                }
                if let Ok(mut swarm) = self.ensure_swarm(&swarm_id, "").await {
                    let now = now_millis();
                    if let Some(member) = swarm.members.iter_mut().find(|m| m.name == member_name) {
                        let status = match event_type {
                            event_types::SESSION_TOOL_CALLED => SwarmToolStatus::Running,
                            event_types::SESSION_TOOL_SUCCESS => SwarmToolStatus::Completed,
                            _ => SwarmToolStatus::Error,
                        };
                        let tool_name = data
                            .get("name")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        let summary = data
                            .pointer("/input/path")
                            .or_else(|| data.pointer("/input/command"))
                            .or_else(|| data.pointer("/input/action"))
                            .or_else(|| data.pointer("/error/message"))
                            .and_then(Value::as_str)
                            .map(|s| s.chars().take(80).collect::<String>());
                        if let Some(existing) = member.tools.iter_mut().find(|t| t.id == tool_id) {
                            existing.status = status;
                            if let Some(s) = summary {
                                existing.summary = Some(s);
                            }
                            existing.updated_at = now;
                        } else {
                            member.tools.insert(
                                0,
                                SwarmToolActivity {
                                    id: tool_id.to_owned(),
                                    name: tool_name.unwrap_or_else(|| "tool".to_owned()),
                                    status,
                                    summary,
                                    updated_at: now,
                                },
                            );
                            member.tools.truncate(MAX_TOOL_HISTORY);
                        }
                        member.updated_at = now;
                        let snap = swarm.to_snapshot();
                        {
                            let mut cache = self.inner.swarms.lock().await;
                            cache.insert(swarm.swarm_id.clone(), swarm);
                        }
                        self.emit_changed(&snap);
                    }
                }
            }
            _ => {}
        }
    }

    async fn lookup_indexed_member(&self, session_id: &str) -> Option<(String, String)> {
        {
            let idx = self.inner.session_index.lock().await;
            if let Some(hit) = idx.get(session_id) {
                return Some(hit.clone());
            }
        }
        if let Some(loaded) = read_swarm(&self.inner.data_dir, session_id) {
            self.index_and_cache(&loaded).await;
            let idx = self.inner.session_index.lock().await;
            return idx.get(session_id).cloned();
        }
        None
    }

    async fn latest_local_user_text(&self, session_id: &str) -> Option<(i64, String)> {
        let (messages, _) = self
            .inner
            .engine
            .list_messages(session_id, 10, 0, true)
            .await
            .ok()?;
        for msg in messages {
            if let SessionMessage::User { text, time, .. } = msg
                && !text.trim().is_empty()
            {
                return Some((time.created, text.trim().to_owned()));
            }
        }
        None
    }

    async fn latest_local_assistant_text(&self, session_id: &str) -> Option<(i64, String)> {
        let (messages, _) = self
            .inner
            .engine
            .list_messages(session_id, 10, 0, true)
            .await
            .ok()?;
        for msg in messages {
            if let SessionMessage::Assistant { content, time, .. } = msg {
                let text = content
                    .iter()
                    .filter_map(|p| match p {
                        AssistantContent::Text { text, .. } if !text.trim().is_empty() => {
                            Some(text.trim())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !text.is_empty() {
                    return Some((time.created, text));
                }
            }
        }
        None
    }

    async fn cleanup_deleted_session(&self, session_id: &str) {
        let swarm_opt = {
            let mut cache = self.inner.swarms.lock().await;
            cache.remove(session_id)
        }
        .or_else(|| read_swarm(&self.inner.data_dir, session_id));
        let Some(swarm) = swarm_opt else {
            return;
        };
        let base_dir = PathBuf::from(&swarm.directory);
        let mut idx = self.inner.session_index.lock().await;
        idx.remove(session_id);
        for member in &swarm.members {
            idx.remove(&member.session_id);
        }
        drop(idx);

        for member in &swarm.members {
            if member.role == SwarmMemberRole::Leader {
                continue;
            }
            if let Some(wt) = &member.worktree {
                remove_worktree(&base_dir, Path::new(&wt.directory), wt.branch.as_deref()).await;
            }
            if member.target.is_none() && !member.session_id.is_empty() {
                let _ = self.inner.engine.remove_session(&member.session_id).await;
            }
        }
        delete_swarm(&self.inner.data_dir, &swarm.swarm_id);
    }

    /// Returns the 3 Swarm tools (`swarm_manage`, `swarm_post`, `swarm_task`) for `ToolRegistry`.
    #[must_use]
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(SwarmManageTool {
                manager: self.clone(),
            }),
            Arc::new(SwarmPostTool {
                manager: self.clone(),
            }),
            Arc::new(SwarmTaskTool {
                manager: self.clone(),
            }),
        ]
    }

    /// Returns the current [`SwarmSnapshot`] for either an active session or a pre-session draft directory.
    pub async fn snapshot(&self, input: &SwarmSnapshotInput) -> SwarmResult<SwarmSnapshot> {
        let dir = normalize_directory(input.directory.as_deref());
        let Some(sid) = input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(self.build_draft_snapshot(&dir).await);
        };

        let swarm_id = self
            .resolve_swarm_id(sid)
            .await
            .unwrap_or_else(|| sid.to_owned());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        let before = swarm.to_snapshot();
        self.refresh_worktree_stats(&mut swarm).await;
        let after = swarm.to_snapshot();
        if before != after {
            swarm.updated_at = now_millis();
            self.save_and_notify(&swarm).await?;
        }
        Ok(after)
    }

    /// Adds a worker to either a live Swarm (creating its local/worktree or cross-SSH session)
    /// or to the project's pre-session draft roster when `session_id` is absent.
    pub async fn add_member(&self, input: &SwarmAddMemberInput) -> SwarmResult<SwarmSnapshot> {
        let name = normalize_worker_name(&input.name);
        if !is_valid_worker_name(&name) {
            return Err(SwarmError::InvalidInput(format!(
                "invalid worker name `{}` (use 1..=24 lowercase a-z/0-9/-/_ and avoid reserved names)",
                input.name
            )));
        }
        let dir = normalize_directory(input.directory.as_deref());
        let target = input
            .server_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|sk| {
                let resolved_name = input
                    .server_name
                    .clone()
                    .or_else(|| self.inner.remotes.resolve(sk).map(|r| r.name));
                RemoteExecutionTarget {
                    server_key: sk.to_owned(),
                    server_name: resolved_name,
                    directory: input
                        .target_directory
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                }
            });

        let Some(sid) = input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            // Pre-session draft worker mutation.
            let mut drafts = read_draft_store(&self.inner.data_dir);
            let proj = drafts.projects.entry(dir.clone()).or_default();
            proj.workers.retain(|w| w.name != name);
            proj.workers.push(DraftWorker {
                name,
                model: input
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                brief: input
                    .brief
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                workspace: if target.is_some() {
                    SwarmWorkspaceMode::Inherit
                } else {
                    input.workspace.unwrap_or(SwarmWorkspaceMode::Inherit)
                },
                target,
                created_at: now_millis(),
            });
            write_draft_store(&self.inner.data_dir, &drafts)?;
            let snap = self.build_draft_snapshot(&dir).await;
            self.emit_changed(&snap);
            return Ok(snap);
        };

        let swarm_id = self
            .resolve_swarm_id(sid)
            .await
            .unwrap_or_else(|| sid.to_owned());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        if swarm
            .members
            .iter()
            .any(|m| m.name == name && m.status != SwarmMemberStatus::Killed)
        {
            return Err(SwarmError::InvalidInput(format!(
                "worker `@{name}` already exists in Swarm"
            )));
        }

        let workspace_mode = if target.is_some() {
            SwarmWorkspaceMode::Inherit
        } else {
            let requested = input.workspace.unwrap_or(SwarmWorkspaceMode::Inherit);
            if requested == SwarmWorkspaceMode::Worktree && swarm.git_available {
                SwarmWorkspaceMode::Worktree
            } else {
                SwarmWorkspaceMode::Inherit
            }
        };

        let mut worktree_stats: Option<SwarmWorktreeStats> = None;
        let mut worktree_base_commit: Option<String> = None;
        let worker_dir = if workspace_mode == SwarmWorkspaceMode::Worktree {
            let created = create_worktree(
                Path::new(&swarm.directory),
                &self.inner.data_dir,
                &swarm.swarm_id,
                &name,
            )
            .await?;
            worktree_base_commit = Some(created.base_commit);
            worktree_stats = Some(SwarmWorktreeStats {
                directory: created.directory.clone(),
                branch: Some(created.branch),
                changed_files: 0,
                files: Vec::new(),
                merged: None,
            });
            created.directory
        } else {
            swarm.directory.clone()
        };

        let leader_model = swarm
            .members
            .iter()
            .find(|m| m.role == SwarmMemberRole::Leader)
            .and_then(|m| m.model.clone());
        let explicit_model = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        // Local workers inherit leader's model when unset; remote SSH workers leave model
        // unset so the remote host uses its own default unless the user picks a remote model.
        let effective_model_str = if target.is_some() {
            explicit_model
        } else {
            explicit_model.or(leader_model)
        };

        let now = now_millis();
        let (member_session_id, resolved_target) = self
            .provision_worker_session(
                &swarm.swarm_id,
                &name,
                &worker_dir,
                effective_model_str.as_deref(),
                target,
            )
            .await?;

        let brief_text = input
            .brief
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let member = StoredMember {
            name: name.clone(),
            role: SwarmMemberRole::Worker,
            session_id: member_session_id.clone(),
            model: effective_model_str,
            brief: brief_text.clone(),
            workspace: workspace_mode,
            worktree: worktree_stats,
            worktree_base_commit,
            target: resolved_target,
            remote_initialized: Some(false),
            status: SwarmMemberStatus::Waiting,
            tools: Vec::new(),
            last_error: None,
            last_seen_message_index: swarm.messages.len(),
            created_at: now,
            updated_at: now,
        };
        swarm.members.retain(|m| m.name != name);
        swarm.members.push(member);
        swarm.updated_at = now;
        self.save_and_notify(&swarm).await?;

        // If a brief was provided, post it on the board as `@<name>` and wake the worker!
        if let Some(brief) = brief_text {
            let post_res = self
                .post_internal(
                    &swarm.swarm_id,
                    LEADER_NAME,
                    &format!("@{name} {brief}"),
                    SwarmMessageKind::Brief,
                )
                .await?;
            return Ok(post_res.0);
        }

        Ok(swarm.to_snapshot())
    }

    /// Removes / permanently kills a worker (interrupting its session and removing any isolated worktree).
    pub async fn remove_member(
        &self,
        input: &SwarmRemoveMemberInput,
    ) -> SwarmResult<SwarmSnapshot> {
        let name = normalize_worker_name(&input.name);
        if name == LEADER_NAME {
            return Err(SwarmError::InvalidInput(
                "cannot remove the team leader".to_owned(),
            ));
        }
        let dir = normalize_directory(input.directory.as_deref());
        let Some(sid) = input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            let mut drafts = read_draft_store(&self.inner.data_dir);
            if let Some(proj) = drafts.projects.get_mut(&dir) {
                proj.workers.retain(|w| w.name != name);
            }
            write_draft_store(&self.inner.data_dir, &drafts)?;
            let snap = self.build_draft_snapshot(&dir).await;
            self.emit_changed(&snap);
            return Ok(snap);
        };

        let swarm_id = self
            .resolve_swarm_id(sid)
            .await
            .unwrap_or_else(|| sid.to_owned());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        let base_dir = PathBuf::from(&swarm.directory);

        if let Some(member) = swarm.members.iter_mut().find(|m| m.name == name) {
            if let Some(tgt) = &member.target
                && let Some(remote) = self.inner.remotes.resolve(&tgt.server_key)
            {
                let _ = self
                    .inner
                    .remotes
                    .fetch_json(
                        &remote,
                        reqwest::Method::POST,
                        &format!("/api/session/{}/interrupt", member.session_id),
                        None,
                        5_000,
                    )
                    .await;
            } else {
                let _ = self.inner.engine.interrupt(&member.session_id).await;
            }
            if let Some(wt) = &member.worktree {
                remove_worktree(&base_dir, Path::new(&wt.directory), wt.branch.as_deref()).await;
            }
            member.status = SwarmMemberStatus::Killed;
            member.worktree = None;
            member.updated_at = now_millis();
        }
        swarm.updated_at = now_millis();
        self.save_and_notify(&swarm).await?;
        Ok(swarm.to_snapshot())
    }

    /// Updates a member's model in either a live Swarm or pre-session draft.
    pub async fn set_member_model(
        &self,
        input: &SwarmSetMemberModelInput,
    ) -> SwarmResult<SwarmSnapshot> {
        let name = normalize_worker_name(&input.name);
        let model = input.model.trim();
        let model_opt = (!model.is_empty()).then(|| model.to_owned());
        let dir = normalize_directory(input.directory.as_deref());

        let Some(sid) = input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            let mut drafts = read_draft_store(&self.inner.data_dir);
            let proj = drafts.projects.entry(dir.clone()).or_default();
            if name == LEADER_NAME {
                proj.leader_model = model_opt;
            } else if let Some(w) = proj.workers.iter_mut().find(|w| w.name == name) {
                w.model = model_opt;
            }
            write_draft_store(&self.inner.data_dir, &drafts)?;
            let snap = self.build_draft_snapshot(&dir).await;
            self.emit_changed(&snap);
            return Ok(snap);
        };

        let swarm_id = self
            .resolve_swarm_id(sid)
            .await
            .unwrap_or_else(|| sid.to_owned());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        let Some(member) = swarm.members.iter_mut().find(|m| m.name == name) else {
            return Err(SwarmError::NotFound(format!("member `@{name}`")));
        };
        member.model.clone_from(&model_opt);
        member.updated_at = now_millis();
        if let Some(mref) = parse_model_ref_str(model_opt.as_deref()) {
            if let Some(tgt) = &member.target
                && let Some(remote) = self.inner.remotes.resolve(&tgt.server_key)
            {
                let _ = self
                    .inner
                    .remotes
                    .fetch_json(
                        &remote,
                        reqwest::Method::POST,
                        &format!("/api/session/{}/model", member.session_id),
                        Some(&json!({ "model": mref })),
                        10_000,
                    )
                    .await;
            } else {
                let _ = self
                    .inner
                    .engine
                    .switch_model(&member.session_id, &mref)
                    .await;
            }
        }
        swarm.updated_at = now_millis();
        self.save_and_notify(&swarm).await?;
        Ok(swarm.to_snapshot())
    }

    /// Updates a worker's workspace mode (`inherit` vs `worktree`) in drafts or before edits.
    pub async fn set_member_workspace(
        &self,
        input: &SwarmSetMemberWorkspaceInput,
    ) -> SwarmResult<SwarmSnapshot> {
        let name = normalize_worker_name(&input.name);
        let dir = normalize_directory(input.directory.as_deref());
        let Some(sid) = input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            let mut drafts = read_draft_store(&self.inner.data_dir);
            if let Some(proj) = drafts.projects.get_mut(&dir)
                && let Some(w) = proj.workers.iter_mut().find(|w| w.name == name)
            {
                w.workspace = input.workspace;
            }
            write_draft_store(&self.inner.data_dir, &drafts)?;
            let snap = self.build_draft_snapshot(&dir).await;
            self.emit_changed(&snap);
            return Ok(snap);
        };

        let swarm_id = self
            .resolve_swarm_id(sid)
            .await
            .unwrap_or_else(|| sid.to_owned());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        let base_dir = PathBuf::from(&swarm.directory);
        let git_ok = swarm.git_available;
        if let Some(member) = swarm.members.iter_mut().find(|m| m.name == name) {
            if member.target.is_some() {
                member.workspace = SwarmWorkspaceMode::Inherit;
            } else {
                match input.workspace {
                    SwarmWorkspaceMode::Worktree if git_ok => {
                        if member.worktree.is_none() {
                            let created = create_worktree(
                                &base_dir,
                                &self.inner.data_dir,
                                &swarm.swarm_id,
                                &name,
                            )
                            .await?;
                            let wt_dir = created.directory.clone();
                            member.worktree_base_commit = Some(created.base_commit);
                            member.worktree = Some(SwarmWorktreeStats {
                                directory: created.directory,
                                branch: Some(created.branch),
                                changed_files: 0,
                                files: Vec::new(),
                                merged: None,
                            });
                            if !member.session_id.is_empty() {
                                let _ = self
                                    .inner
                                    .engine
                                    .move_session(&member.session_id, &wt_dir)
                                    .await;
                            }
                        }
                        member.workspace = SwarmWorkspaceMode::Worktree;
                    }
                    _ => {
                        if let Some(wt) = member.worktree.take() {
                            remove_worktree(
                                &base_dir,
                                Path::new(&wt.directory),
                                wt.branch.as_deref(),
                            )
                            .await;
                            member.worktree_base_commit = None;
                            if !member.session_id.is_empty() {
                                let _ = self
                                    .inner
                                    .engine
                                    .move_session(&member.session_id, &swarm.directory)
                                    .await;
                            }
                        }
                        member.workspace = SwarmWorkspaceMode::Inherit;
                    }
                }
            }
            member.updated_at = now_millis();
        }
        swarm.updated_at = now_millis();
        self.save_and_notify(&swarm).await?;
        Ok(swarm.to_snapshot())
    }

    /// Updates a worker's cross-SSH remote execution target.
    pub async fn set_member_target(
        &self,
        input: &SwarmSetMemberTargetInput,
    ) -> SwarmResult<SwarmSnapshot> {
        let name = normalize_worker_name(&input.name);
        let dir = normalize_directory(input.directory.as_deref());
        let target = input
            .server_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|sk| RemoteExecutionTarget {
                server_key: sk.to_owned(),
                server_name: input
                    .server_name
                    .clone()
                    .or_else(|| self.inner.remotes.resolve(sk).map(|r| r.name)),
                directory: input
                    .target_directory
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            });

        let Some(sid) = input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            let mut drafts = read_draft_store(&self.inner.data_dir);
            if let Some(proj) = drafts.projects.get_mut(&dir)
                && let Some(w) = proj.workers.iter_mut().find(|w| w.name == name)
            {
                w.target = target;
            }
            write_draft_store(&self.inner.data_dir, &drafts)?;
            let snap = self.build_draft_snapshot(&dir).await;
            self.emit_changed(&snap);
            return Ok(snap);
        };

        let swarm_id = self
            .resolve_swarm_id(sid)
            .await
            .unwrap_or_else(|| sid.to_owned());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        let base_dir = PathBuf::from(&swarm.directory);
        let existing_idx = swarm.members.iter().position(|m| m.name == name);
        if let Some(idx) = existing_idx {
            let old_target = swarm.members[idx].target.clone();
            let target_changed = old_target.as_ref().map(|t| (&t.server_key, &t.directory))
                != target.as_ref().map(|t| (&t.server_key, &t.directory));
            if target_changed {
                let old_sid = swarm.members[idx].session_id.clone();
                if let Some(old_tgt) = &old_target
                    && let Some(remote) = self.inner.remotes.resolve(&old_tgt.server_key)
                {
                    let _ = self
                        .inner
                        .remotes
                        .fetch_json(
                            &remote,
                            reqwest::Method::POST,
                            &format!("/api/session/{old_sid}/interrupt"),
                            None,
                            5_000,
                        )
                        .await;
                } else if !old_sid.is_empty() {
                    let _ = self.inner.engine.interrupt(&old_sid).await;
                }
                if target.is_some()
                    && let Some(wt) = swarm.members[idx].worktree.take()
                {
                    remove_worktree(&base_dir, Path::new(&wt.directory), wt.branch.as_deref())
                        .await;
                    swarm.members[idx].worktree_base_commit = None;
                    swarm.members[idx].workspace = SwarmWorkspaceMode::Inherit;
                }
                let old_host = old_target.as_ref().map(|t| t.server_key.as_str());
                let new_host = target.as_ref().map(|t| t.server_key.as_str());
                if old_host != new_host {
                    // Switching hosts invalidates host-specific model IDs; revert to target default.
                    swarm.members[idx].model = None;
                }
                let worker_dir = swarm.members[idx]
                    .worktree
                    .as_ref()
                    .map_or_else(|| swarm.directory.clone(), |wt| wt.directory.clone());
                let model_for_new = swarm.members[idx].model.clone();
                let (new_sid, resolved_target) = self
                    .provision_worker_session(
                        &swarm.swarm_id,
                        &name,
                        &worker_dir,
                        model_for_new.as_deref(),
                        target,
                    )
                    .await?;
                let member = &mut swarm.members[idx];
                member.session_id = new_sid;
                member.target = resolved_target;
                member.remote_initialized = Some(false);
                member.last_error = None;
                member.status = SwarmMemberStatus::Waiting;
                member.updated_at = now_millis();
            } else {
                let member = &mut swarm.members[idx];
                member.target = target;
                member.updated_at = now_millis();
            }
        }
        swarm.updated_at = now_millis();
        self.save_and_notify(&swarm).await?;
        Ok(swarm.to_snapshot())
    }

    async fn provision_worker_session(
        &self,
        swarm_id: &str,
        name: &str,
        local_dir: &str,
        model_str: Option<&str>,
        target: Option<RemoteExecutionTarget>,
    ) -> SwarmResult<(String, Option<RemoteExecutionTarget>)> {
        if let Some(tgt) = target {
            let remote =
                self.inner
                    .remotes
                    .resolve(&tgt.server_key)
                    .ok_or_else(|| SwarmError::Remote {
                        server: tgt.server_key.clone(),
                        message: format!("Remote SSH server `{}` is not connected", tgt.server_key),
                    })?;
            let remote_dir = self
                .inner
                .remotes
                .resolve_remote_directory(&remote, tgt.directory.as_deref())
                .await;
            let mut body = serde_json::Map::new();
            body.insert("title".to_owned(), Value::String(format!("team:{name}")));
            if let Some(rd) = &remote_dir {
                body.insert("location".to_owned(), json!({ "directory": rd }));
            }
            if let Some(m) = parse_model_ref_str(model_str) {
                body.insert("model".to_owned(), serde_json::to_value(m)?);
            }
            body.insert(
                "permissions".to_owned(),
                serde_json::to_value(build_remote_permissions(&worker_default_permissions()))?,
            );
            body.insert(
                "metadata".to_owned(),
                json!({
                    "piguRemoteTeamWorker": true,
                    SWARM_ROOT_SESSION_METADATA_KEY: swarm_id,
                    SWARM_MEMBER_METADATA_KEY: name,
                    SWARM_ROLE_METADATA_KEY: "worker",
                }),
            );
            let created = self
                .inner
                .remotes
                .fetch_json(
                    &remote,
                    reqwest::Method::POST,
                    "/api/session",
                    Some(&Value::Object(body)),
                    30_000,
                )
                .await?;
            let rsid = created
                .get("data")
                .and_then(|d| d.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| SwarmError::Remote {
                    server: remote.name.clone(),
                    message: "remote session creation returned no data.id".to_owned(),
                })?
                .to_owned();
            return Ok((
                rsid,
                Some(RemoteExecutionTarget {
                    server_key: remote.key,
                    server_name: Some(remote.name),
                    directory: remote_dir.or(tgt.directory),
                }),
            ));
        }
        let child = self
            .inner
            .engine
            .create_session(&SessionCreateInput {
                parent_id: Some(swarm_id.to_owned()),
                location: Some(LocationRef {
                    directory: local_dir.to_owned(),
                }),
                title: Some(format!("team:{name}")),
                agent: Some("pigu".to_owned()),
                model: parse_model_ref_str(model_str),
                permissions: Some(worker_default_permissions()),
                metadata: Some(json!({
                    SWARM_ROOT_SESSION_METADATA_KEY: swarm_id,
                    SWARM_MEMBER_METADATA_KEY: name,
                    SWARM_ROLE_METADATA_KEY: "worker",
                })),
                ..SessionCreateInput::default()
            })
            .await?;
        Ok((child.id, None))
    }

    /// Posts a message on the shared Swarm group-chat board and wakes `@mentioned` teammates.
    pub async fn post(&self, input: &SwarmPostInput) -> SwarmResult<SwarmSnapshot> {
        let dir = normalize_directory(input.directory.as_deref());
        let swarm_id = self
            .resolve_swarm_id(&input.session_id)
            .await
            .unwrap_or_else(|| input.session_id.clone());
        let _ = self.ensure_swarm(&swarm_id, &dir).await?;
        let sender = input
            .from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("user");
        let (snap, _) = self
            .post_internal(&swarm_id, sender, &input.text, SwarmMessageKind::Chat)
            .await?;
        Ok(snap)
    }

    /// Interrupts all active members in a Swarm.
    pub async fn stop_all(&self, input: &SwarmStopAllInput) -> SwarmResult<SwarmSnapshot> {
        let dir = normalize_directory(input.directory.as_deref());
        let swarm_id = self
            .resolve_swarm_id(&input.session_id)
            .await
            .unwrap_or_else(|| input.session_id.clone());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        for member in &mut swarm.members {
            if member.status == SwarmMemberStatus::Killed {
                continue;
            }
            if let Some(tgt) = &member.target
                && let Some(remote) = self.inner.remotes.resolve(&tgt.server_key)
            {
                let _ = self
                    .inner
                    .remotes
                    .fetch_json(
                        &remote,
                        reqwest::Method::POST,
                        &format!("/api/session/{}/interrupt", member.session_id),
                        None,
                        5_000,
                    )
                    .await;
            } else {
                let _ = self.inner.engine.interrupt(&member.session_id).await;
            }
            member.status = SwarmMemberStatus::Waiting;
            member.updated_at = now_millis();
        }
        swarm.updated_at = now_millis();
        self.save_and_notify(&swarm).await?;
        Ok(swarm.to_snapshot())
    }

    /// Computes unified diff for a worker's isolated Git worktree.
    pub async fn worktree_diff(
        &self,
        input: &SwarmWorktreeActionInput,
    ) -> SwarmResult<SwarmWorktreeDiffResult> {
        let name = normalize_worker_name(&input.name);
        let dir = normalize_directory(input.directory.as_deref());
        let swarm_id = self
            .resolve_swarm_id(&input.session_id)
            .await
            .unwrap_or_else(|| input.session_id.clone());
        let swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        let member = swarm
            .members
            .iter()
            .find(|m| m.name == name)
            .ok_or_else(|| SwarmError::NotFound(format!("worker `@{name}`")))?;
        let Some(wt) = &member.worktree else {
            return Ok(SwarmWorktreeDiffResult {
                diff: String::new(),
                files: Vec::new(),
            });
        };
        let (diff, files) = diff_worktree(
            Path::new(&wt.directory),
            member.worktree_base_commit.as_deref(),
        )
        .await;
        Ok(SwarmWorktreeDiffResult { diff, files })
    }

    /// Merges a worker's isolated Git worktree back into the main repository working tree.
    pub async fn merge_worktree(
        &self,
        input: &SwarmWorktreeActionInput,
    ) -> SwarmResult<SwarmMergeWorktreeResult> {
        let name = normalize_worker_name(&input.name);
        let dir = normalize_directory(input.directory.as_deref());
        let swarm_id = self
            .resolve_swarm_id(&input.session_id)
            .await
            .unwrap_or_else(|| input.session_id.clone());
        let mut swarm = self.ensure_swarm(&swarm_id, &dir).await?;
        let base_dir = PathBuf::from(&swarm.directory);

        let (wt_dir, base_commit) = {
            let member = swarm
                .members
                .iter()
                .find(|m| m.name == name)
                .ok_or_else(|| SwarmError::NotFound(format!("worker `@{name}`")))?;
            let Some(wt) = &member.worktree else {
                return Ok(SwarmMergeWorktreeResult {
                    ok: false,
                    message: format!("Worker `@{name}` does not use an isolated worktree."),
                    snapshot: swarm.to_snapshot(),
                });
            };
            (wt.directory.clone(), member.worktree_base_commit.clone())
        };

        let outcome =
            merge_worktree(&base_dir, Path::new(&wt_dir), base_commit.as_deref(), &name).await;
        if outcome.ok
            && let Some(member) = swarm.members.iter_mut().find(|m| m.name == name)
        {
            if let Some(wt) = &mut member.worktree {
                wt.merged = Some(true);
            }
            if let Some(sha) = outcome.merged_commit {
                member.worktree_base_commit = Some(sha);
            }
            member.updated_at = now_millis();
        }
        swarm.updated_at = now_millis();
        self.save_and_notify(&swarm).await?;

        Ok(SwarmMergeWorktreeResult {
            ok: outcome.ok,
            message: outcome.message,
            snapshot: swarm.to_snapshot(),
        })
    }

    /// Sets the Swarm's human-readable title.
    pub async fn set_title(&self, swarm_id: &str, title: &str) -> SwarmResult<SwarmSnapshot> {
        let mut swarm = self.ensure_swarm(swarm_id, "").await?;
        swarm.title = Some(title.trim().to_owned());
        swarm.updated_at = now_millis();
        self.save_and_notify(&swarm).await?;
        Ok(swarm.to_snapshot())
    }

    /// Performs a shared task board operation (`list`, `create`, `claim`, `update`, `complete`).
    #[allow(clippy::too_many_arguments)]
    pub async fn mutate_task(
        &self,
        swarm_id: &str,
        caller: &str,
        action: &str,
        id: Option<&str>,
        title: Option<&str>,
        description: Option<&str>,
        owner: Option<&str>,
        status: Option<SwarmTaskStatus>,
        depends_on: Option<Vec<String>>,
    ) -> SwarmResult<Vec<SwarmTaskItem>> {
        let mut swarm = self.ensure_swarm(swarm_id, "").await?;
        let now = now_millis();

        match action {
            "list" => return Ok(swarm.tasks),
            "create" => {
                let task_title = title
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| SwarmError::InvalidInput("title is required".to_owned()))?;
                swarm.tasks.push(SwarmTaskItem {
                    id: format!("task_{}", &Uuid::new_v4().simple().to_string()[..8]),
                    title: task_title.to_owned(),
                    description: description.map(ToOwned::to_owned),
                    status: status.unwrap_or(SwarmTaskStatus::Pending),
                    owner: owner.map(normalize_worker_name),
                    depends_on,
                    updated_at: now,
                });
            }
            "claim" | "update" | "complete" => {
                let target_id = id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| SwarmError::InvalidInput("task id is required".to_owned()))?;
                let task = swarm
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == target_id)
                    .ok_or_else(|| SwarmError::NotFound(format!("task `{target_id}`")))?;
                if action == "claim" {
                    task.owner = Some(caller.to_owned());
                    task.status = SwarmTaskStatus::InProgress;
                } else if action == "complete" {
                    task.status = SwarmTaskStatus::Completed;
                } else {
                    if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
                        t.trim().clone_into(&mut task.title);
                    }
                    if let Some(d) = description {
                        task.description = Some(d.to_owned());
                    }
                    if let Some(o) = owner {
                        task.owner = Some(normalize_worker_name(o));
                    }
                    if let Some(st) = status {
                        task.status = st;
                    }
                    if let Some(deps) = depends_on {
                        task.depends_on = Some(deps);
                    }
                }
                task.updated_at = now;
            }
            other => {
                return Err(SwarmError::InvalidInput(format!(
                    "unsupported task action `{other}`"
                )));
            }
        }

        swarm.updated_at = now;
        self.save_and_notify(&swarm).await?;
        Ok(swarm.tasks)
    }

    async fn post_internal(
        &self,
        swarm_id: &str,
        from: &str,
        text: &str,
        kind: SwarmMessageKind,
    ) -> SwarmResult<(SwarmSnapshot, Vec<String>)> {
        let mut swarm = self.ensure_swarm(swarm_id, "").await?;
        let known_names: Vec<String> = swarm
            .members
            .iter()
            .filter(|m| m.status != SwarmMemberStatus::Killed)
            .map(|m| m.name.clone())
            .collect();
        let mentions = extract_mentions(text, &known_names);

        let now = now_millis();
        let board_msg = SwarmBoardMessage {
            id: format!("bmsg_{}", &Uuid::new_v4().simple().to_string()[..12]),
            swarm_id: swarm.swarm_id.clone(),
            from: from.to_owned(),
            mentions: mentions.clone(),
            text: text.to_owned(),
            kind,
            created_at: now,
        };
        swarm.messages.push(board_msg);
        if swarm.messages.len() > MAX_BOARD_MESSAGES {
            let excess = swarm.messages.len() - MAX_BOARD_MESSAGES;
            swarm.messages.drain(..excess);
        }

        // Reset auto-wake chain on direct user input; enforce safety cap for agent-to-agent wakes.
        if from == "user" {
            swarm.auto_wake_chain_count = 0;
        } else {
            swarm.auto_wake_chain_count = swarm.auto_wake_chain_count.saturating_add(1);
        }
        let allow_wake = from == "user" || swarm.auto_wake_chain_count <= MAX_AUTO_WAKE_CHAIN;

        let mut recipients: Vec<StoredMember> = Vec::new();
        if allow_wake {
            let broadcast = mentions.iter().any(|m| m == "all");
            for member in &mut swarm.members {
                if member.status == SwarmMemberStatus::Killed || member.name == from {
                    continue;
                }
                let mentioned = broadcast || mentions.iter().any(|m| m == &member.name);
                // Direct user messages without explicit @mentions route to leader by default.
                let implicit_leader =
                    from == "user" && mentions.is_empty() && member.role == SwarmMemberRole::Leader;
                if mentioned || implicit_leader {
                    member.status = SwarmMemberStatus::Working;
                    member.updated_at = now;
                    recipients.push(member.clone());
                }
            }
        }
        swarm.updated_at = now;
        self.save_and_notify(&swarm).await?;

        let delivered_names: Vec<String> = recipients.iter().map(|m| m.name.clone()).collect();
        let active_roster = known_names
            .iter()
            .map(|n| format!("@{n}"))
            .collect::<Vec<_>>()
            .join(", ");
        let wake_started_at = now;
        for member in recipients {
            let mgr = self.clone();
            let sid_swarm = swarm.swarm_id.clone();
            let brief_note = member
                .brief
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|b| format!("\nYour role brief: {b}"))
                .unwrap_or_default();
            let prompt_body = if let Some(tgt) = &member.target {
                let host = tgt.server_name.as_deref().unwrap_or(&tgt.server_key);
                format!(
                    "<pigu_team_remote_role>\nYou are remote Team worker `@{}` executing on SSH host `{host}`.{brief_note}\nReply directly in plain text — your response will automatically be posted back to the Team group chat for `@{from}` and `@leader`.\n</pigu_team_remote_role>\n\n[Team Board message from @{from}]\n{text}",
                    member.name
                )
            } else if member.role == SwarmMemberRole::Leader {
                format!(
                    "<pigu_team_identity>\nYou are `@{LEADER_NAME}` (Team Leader) in this Pigu Team group chat.\nActive members: {active_roster}\nCoordinate via `swarm_post` (mention `@<worker>` to wake a teammate; use `swarm_manage` to add/manage workers).\nIMPORTANT: After delegating to a teammate with `swarm_post`, STOP your turn immediately — do NOT poll `swarm_manage(status)` in a loop; you will be woken automatically when teammates reply to `@{LEADER_NAME}`.\n</pigu_team_identity>\n\n[Team Board message from @{from}]\n{text}"
                )
            } else {
                format!(
                    "<pigu_team_identity>\nYou are `@{}` (Team Worker) in this Pigu Team group chat.{brief_note}\nActive members: {active_roster}\nIMPORTANT: You are `@{}` (NOT `@{LEADER_NAME}`). Execute the task yourself using your tools, then call `swarm_post` ONCE with your answer (include `@{LEADER_NAME}` when reporting back to the leader, or reply directly for `@user`). Do NOT `@mention` yourself (`@{}`) and do NOT poll `swarm_manage(status)`.\n</pigu_team_identity>\n\n[Team Board message from @{from}]\n{text}",
                    member.name, member.name, member.name
                )
            };
            let from_sender = from.to_owned();
            tokio::spawn(async move {
                mgr.wake_member(
                    &sid_swarm,
                    from_sender,
                    member,
                    prompt_body,
                    wake_started_at,
                )
                .await;
            });
        }

        Ok((swarm.to_snapshot(), delivered_names))
    }

    fn wake_member<'a>(
        &'a self,
        swarm_id: &'a str,
        from: String,
        member: StoredMember,
        prompt_body: String,
        wake_started_at: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            let result = if let Some(tgt) = &member.target {
                if let Some(remote) = self.inner.remotes.resolve(&tgt.server_key) {
                    let prompt_res = self
                        .inner
                        .remotes
                        .fetch_json(
                            &remote,
                            reqwest::Method::POST,
                            &format!("/api/session/{}/prompt", member.session_id),
                            Some(&json!({ "text": prompt_body })),
                            30_000,
                        )
                        .await;
                    if let Err(err) = prompt_res {
                        Err(err.to_string())
                    } else {
                        let _ = self
                            .inner
                            .remotes
                            .fetch_json(
                                &remote,
                                reqwest::Method::POST,
                                &format!("/api/session/{}/wait", member.session_id),
                                None,
                                300_000,
                            )
                            .await;
                        match self
                            .inner
                            .remotes
                            .fetch_json(
                                &remote,
                                reqwest::Method::GET,
                                &format!("/api/session/{}/message?limit=20", member.session_id),
                                None,
                                15_000,
                            )
                            .await
                        {
                            Ok(msgs) => extract_remote_assistant_result(&msgs),
                            Err(err) => Err(err.to_string()),
                        }
                    }
                } else {
                    Err(format!(
                        "Remote SSH server `{}` disconnected",
                        tgt.server_key
                    ))
                }
            } else {
                let admit = self
                    .inner
                    .engine
                    .synthetic(
                        &member.session_id,
                        SessionSyntheticInput {
                            id: None,
                            text: prompt_body,
                            description: Some(format!("Team board wake for @{}", member.name)),
                            metadata: None,
                            delivery: InboxDelivery::Steer,
                            resume: true,
                        },
                    )
                    .await;
                match admit {
                    Ok(_) => {
                        let _ = self.inner.engine.wait(&member.session_id).await;
                        Ok(self.collect_local_text(&member.session_id).await)
                    }
                    Err(err) => Err(err.to_string()),
                }
            };

            let mut mirror_post: Option<String> = None;
            if let Ok(mut swarm) = self.ensure_swarm(swarm_id, "").await {
                let now = now_millis();
                if let Some(m) = swarm.members.iter_mut().find(|m| m.name == member.name)
                    && m.status != SwarmMemberStatus::Killed
                {
                    match &result {
                        Ok(_) => {
                            m.status = SwarmMemberStatus::Waiting;
                            m.last_error = None;
                        }
                        Err(err_msg) => {
                            m.status = SwarmMemberStatus::Error;
                            m.last_error = Some(err_msg.clone());
                        }
                    }
                    m.updated_at = now;
                }

                let already_posted = swarm
                    .messages
                    .iter()
                    .any(|msg| msg.from == member.name && msg.created_at >= wake_started_at);
                if !already_posted
                    && let Ok(reply_text) = result
                    && !reply_text.trim().is_empty()
                {
                    let trimmed = reply_text.trim();
                    let known_names: Vec<String> = swarm
                        .members
                        .iter()
                        .filter(|m| m.status != SwarmMemberStatus::Killed)
                        .map(|m| m.name.clone())
                        .collect();
                    let mentions = extract_mentions(trimmed, &known_names);
                    if member.role == SwarmMemberRole::Worker
                        && from == LEADER_NAME
                        && mentions.is_empty()
                    {
                        // Worker was assigned work by `@leader` and replied in plain text; route
                        // back to `@leader` so the coordinator synthesizes the result cleanly.
                        mirror_post = Some(format!("@{LEADER_NAME} {trimmed}"));
                    } else {
                        // Mirror direct-text reply onto the Team board so it is never lost in UI.
                        mirror_post = Some(trimmed.to_owned());
                    }
                }
                self.refresh_worktree_stats(&mut swarm).await;
                swarm.updated_at = now;
                let _ = self.save_and_notify(&swarm).await;
            }

            if let Some(outbound) = mirror_post {
                let _ = self
                    .post_internal(swarm_id, &member.name, &outbound, SwarmMessageKind::Chat)
                    .await;
            }
        })
    }

    async fn collect_local_text(&self, session_id: &str) -> String {
        let Ok((messages, _)) = self
            .inner
            .engine
            .list_messages(session_id, 20, 0, true)
            .await
        else {
            return String::new();
        };
        for msg in messages {
            if let SessionMessage::Assistant { content, .. } = msg {
                let text = content
                    .iter()
                    .filter_map(|p| match p {
                        AssistantContent::Text { text, .. } if !text.is_empty() => {
                            Some(text.as_str())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !text.is_empty() {
                    return text;
                }
            }
        }
        String::new()
    }

    async fn resolve_swarm_id(&self, session_id: &str) -> Option<String> {
        {
            let idx = self.inner.session_index.lock().await;
            if let Some((swarm_id, _)) = idx.get(session_id) {
                return Some(swarm_id.clone());
            }
        }
        if let Ok(info) = self.inner.engine.get_session(session_id).await
            && let Some(root) = info
                .metadata
                .as_ref()
                .and_then(|m| m.get(SWARM_ROOT_SESSION_METADATA_KEY))
                .and_then(Value::as_str)
        {
            return Some(root.to_owned());
        }
        None
    }

    async fn resolve_member_for_session(
        &self,
        session_id: &str,
    ) -> Option<(String, String, SwarmMemberRole)> {
        let swarm_id = self
            .resolve_swarm_id(session_id)
            .await
            .unwrap_or_else(|| session_id.to_owned());
        let swarm = self.ensure_swarm(&swarm_id, "").await.ok()?;
        let member = swarm.members.iter().find(|m| m.session_id == session_id)?;
        Some((swarm.swarm_id, member.name.clone(), member.role))
    }

    async fn ensure_swarm(&self, swarm_id: &str, fallback_dir: &str) -> SwarmResult<StoredSwarm> {
        {
            let guard = self.inner.swarms.lock().await;
            if let Some(existing) = guard.get(swarm_id) {
                return Ok(existing.clone());
            }
        }
        if let Some(loaded) = read_swarm(&self.inner.data_dir, swarm_id) {
            self.index_and_cache(&loaded).await;
            return Ok(loaded);
        }

        let session_opt = self.inner.engine.get_session(swarm_id).await.ok();
        let dir = session_opt
            .as_ref()
            .map(|s| normalize_directory(Some(&s.location.directory)))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| normalize_directory(Some(fallback_dir)));
        let git_available = is_git_repo_with_head(Path::new(&dir)).await;
        let now = now_millis();

        let draft_proj = read_draft_store(&self.inner.data_dir)
            .projects
            .get(&dir)
            .cloned();
        let leader_model = session_opt
            .as_ref()
            .and_then(|s| s.model.as_ref())
            .map(format_model_ref)
            .or_else(|| draft_proj.as_ref().and_then(|p| p.leader_model.clone()));

        let mut swarm = StoredSwarm {
            version: 1,
            swarm_id: swarm_id.to_owned(),
            directory: dir.clone(),
            title: session_opt.and_then(|s| s.title),
            git_available,
            members: vec![StoredMember {
                name: LEADER_NAME.to_owned(),
                role: SwarmMemberRole::Leader,
                session_id: swarm_id.to_owned(),
                model: leader_model.clone(),
                brief: None,
                workspace: SwarmWorkspaceMode::Inherit,
                worktree: None,
                worktree_base_commit: None,
                target: None,
                remote_initialized: None,
                status: SwarmMemberStatus::Idle,
                tools: Vec::new(),
                last_error: None,
                last_seen_message_index: 0,
                created_at: now,
                updated_at: now,
            }],
            messages: Vec::new(),
            tasks: Vec::new(),
            auto_wake_chain_count: 0,
            created_at: now,
            updated_at: now,
        };

        // Promote any pre-session draft workers configured in the Team panel before the first message.
        if let Some(proj) = draft_proj {
            for worker in proj.workers {
                let name = normalize_worker_name(&worker.name);
                if !is_valid_worker_name(&name) || swarm.members.iter().any(|m| m.name == name) {
                    continue;
                }
                let workspace_mode = if worker.target.is_some() {
                    SwarmWorkspaceMode::Inherit
                } else if worker.workspace == SwarmWorkspaceMode::Worktree && git_available {
                    SwarmWorkspaceMode::Worktree
                } else {
                    SwarmWorkspaceMode::Inherit
                };
                let mut worktree_stats = None;
                let mut worktree_base_commit = None;
                let worker_dir = if workspace_mode == SwarmWorkspaceMode::Worktree {
                    if let Ok(created) =
                        create_worktree(Path::new(&dir), &self.inner.data_dir, swarm_id, &name)
                            .await
                    {
                        worktree_base_commit = Some(created.base_commit);
                        worktree_stats = Some(SwarmWorktreeStats {
                            directory: created.directory.clone(),
                            branch: Some(created.branch),
                            changed_files: 0,
                            files: Vec::new(),
                            merged: None,
                        });
                        created.directory
                    } else {
                        dir.clone()
                    }
                } else {
                    dir.clone()
                };
                let effective_model = if worker.target.is_some() {
                    worker.model
                } else {
                    worker.model.or_else(|| leader_model.clone())
                };
                let Ok((member_session_id, resolved_target)) = self
                    .provision_worker_session(
                        swarm_id,
                        &name,
                        &worker_dir,
                        effective_model.as_deref(),
                        worker.target,
                    )
                    .await
                else {
                    continue;
                };
                swarm.members.push(StoredMember {
                    name,
                    role: SwarmMemberRole::Worker,
                    session_id: member_session_id,
                    model: effective_model,
                    brief: worker.brief,
                    workspace: workspace_mode,
                    worktree: worktree_stats,
                    worktree_base_commit,
                    target: resolved_target,
                    remote_initialized: Some(false),
                    status: SwarmMemberStatus::Waiting,
                    tools: Vec::new(),
                    last_error: None,
                    last_seen_message_index: 0,
                    created_at: now,
                    updated_at: now,
                });
            }
        }

        self.save_and_notify(&swarm).await?;
        Ok(swarm)
    }

    async fn build_draft_snapshot(&self, dir: &str) -> SwarmSnapshot {
        let drafts = read_draft_store(&self.inner.data_dir);
        let proj = drafts.projects.get(dir).cloned().unwrap_or_default();
        let git_available = is_git_repo_with_head(Path::new(dir)).await;
        let now = now_millis();

        let mut members = vec![pigu_schema::swarm::SwarmMember {
            name: LEADER_NAME.to_owned(),
            role: SwarmMemberRole::Leader,
            session_id: String::new(),
            model: proj.leader_model,
            brief: None,
            workspace: SwarmWorkspaceMode::Inherit,
            worktree: None,
            target: None,
            status: SwarmMemberStatus::Idle,
            tools: Vec::new(),
            last_error: None,
            created_at: now,
            updated_at: now,
        }];
        for w in proj.workers {
            members.push(pigu_schema::swarm::SwarmMember {
                name: w.name,
                role: SwarmMemberRole::Worker,
                session_id: String::new(),
                model: w.model,
                brief: w.brief,
                workspace: w.workspace,
                worktree: None,
                target: w.target,
                status: SwarmMemberStatus::Waiting,
                tools: Vec::new(),
                last_error: None,
                created_at: w.created_at,
                updated_at: w.created_at,
            });
        }

        SwarmSnapshot {
            swarm_id: String::new(),
            directory: dir.to_owned(),
            title: None,
            git_available,
            members,
            messages: Vec::new(),
            tasks: Vec::new(),
            active_count: 0,
        }
    }

    async fn refresh_worktree_stats(&self, swarm: &mut StoredSwarm) {
        for member in &mut swarm.members {
            if let Some(wt) = &member.worktree {
                let refreshed = inspect_worktree(
                    Path::new(&wt.directory),
                    wt.branch.as_deref(),
                    member.worktree_base_commit.as_deref(),
                    wt.merged.unwrap_or(false),
                )
                .await;
                member.worktree = Some(refreshed);
            }
            if member.target.is_none() && !member.session_id.is_empty() {
                let tools = self.collect_local_tools(&member.session_id).await;
                if !tools.is_empty() {
                    member.tools = tools;
                }
            }
        }
    }

    async fn collect_local_tools(&self, session_id: &str) -> Vec<SwarmToolActivity> {
        let Ok((messages, _)) = self
            .inner
            .engine
            .list_messages(session_id, 20, 0, true)
            .await
        else {
            return Vec::new();
        };
        let mut activities = Vec::new();
        for msg in messages {
            let SessionMessage::Assistant { content, time, .. } = msg else {
                continue;
            };
            for part in content.iter().rev() {
                let AssistantContent::Tool {
                    id,
                    name,
                    state,
                    time: tool_time,
                    ..
                } = part
                else {
                    continue;
                };
                let (status, summary) = match state {
                    ToolCallState::Streaming { .. } | ToolCallState::Running { .. } => {
                        (SwarmToolStatus::Running, None)
                    }
                    ToolCallState::Completed { input, .. } => {
                        let brief = input
                            .get("path")
                            .or_else(|| input.get("command"))
                            .or_else(|| input.get("action"))
                            .or_else(|| input.get("text"))
                            .and_then(Value::as_str)
                            .map(|s| s.chars().take(80).collect::<String>());
                        (SwarmToolStatus::Completed, brief)
                    }
                    ToolCallState::Error { error, .. } => (
                        SwarmToolStatus::Error,
                        Some(error.message.chars().take(80).collect()),
                    ),
                };
                let updated_at = tool_time
                    .as_ref()
                    .and_then(|t| t.completed.or(t.ran).or(Some(t.created)))
                    .unwrap_or(time.created);
                activities.push(SwarmToolActivity {
                    id: id.clone(),
                    name: name.clone(),
                    status,
                    summary,
                    updated_at,
                });
                if activities.len() >= MAX_TOOL_HISTORY {
                    return activities;
                }
            }
        }
        activities
    }

    async fn index_and_cache(&self, swarm: &StoredSwarm) {
        {
            let mut cache = self.inner.swarms.lock().await;
            cache.insert(swarm.swarm_id.clone(), swarm.clone());
        }
        let mut idx = self.inner.session_index.lock().await;
        for m in &swarm.members {
            if !m.session_id.is_empty() {
                idx.insert(
                    m.session_id.clone(),
                    (swarm.swarm_id.clone(), m.name.clone()),
                );
            }
        }
    }

    async fn save_and_notify(&self, swarm: &StoredSwarm) -> SwarmResult<()> {
        write_swarm(&self.inner.data_dir, swarm)?;
        self.index_and_cache(swarm).await;
        self.emit_changed(&swarm.to_snapshot());
        Ok(())
    }

    fn emit_changed(&self, snapshot: &SwarmSnapshot) {
        self.inner.engine.bus().publish(
            event_types::SWARM_CHANGED,
            (!snapshot.directory.is_empty()).then_some(snapshot.directory.as_str()),
            json!({
                "directory": snapshot.directory,
                "swarmID": snapshot.swarm_id,
                "snapshot": snapshot,
            }),
        );
    }
}

fn worker_default_permissions() -> Vec<PermissionRule> {
    vec![
        PermissionRule {
            action: "subagent".to_owned(),
            pattern: "*".to_owned(),
            decision: PermissionDecision::Deny,
        },
        PermissionRule {
            action: "question".to_owned(),
            pattern: "*".to_owned(),
            decision: PermissionDecision::Deny,
        },
    ]
}

// ---------------------------------------------------------------------------
// Swarm Agent Tools (`swarm_manage`, `swarm_post`, `swarm_task`)
// ---------------------------------------------------------------------------

struct SwarmManageTool {
    manager: SwarmManager,
}

#[async_trait]
impl Tool for SwarmManageTool {
    fn name(&self) -> &'static str {
        "swarm_manage"
    }

    fn description(&self) -> &'static str {
        "Manage the active Pigu Swarm team: check status, add parallel workers (local worktree or remote SSH), switch a worker model, merge a worktree, kill a worker, or set the Swarm title."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["status", "add", "model", "kill", "merge", "title"] },
                "name": { "type": "string" },
                "brief": { "type": "string" },
                "model": { "type": "string" },
                "workspace": { "type": "string", "enum": ["inherit", "worktree"] },
                "server": { "type": "string" },
                "targetDirectory": { "type": "string" },
                "title": { "type": "string" }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let action = input
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidInput("missing `action`".to_owned()))?;
        let dir = ctx.cwd.display().to_string();
        let (swarm_id, _caller_name, role) = self
            .manager
            .resolve_member_for_session(&ctx.session_id)
            .await
            .unwrap_or_else(|| {
                (
                    ctx.session_id.clone(),
                    LEADER_NAME.to_owned(),
                    SwarmMemberRole::Leader,
                )
            });

        match action {
            "status" => {
                let snap = self
                    .manager
                    .snapshot(&SwarmSnapshotInput {
                        directory: Some(dir),
                        session_id: Some(swarm_id),
                    })
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                let remotes = self.manager.inner.remotes.list();
                let payload = json!({
                    "swarmID": snap.swarm_id,
                    "title": snap.title,
                    "gitAvailable": snap.git_available,
                    "members": snap.members,
                    "tasks": snap.tasks,
                    "remotes": remotes.iter().map(|r| json!({ "key": r.key, "name": r.name })).collect::<Vec<_>>(),
                });
                let text =
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned());
                Ok(ToolOutput::text_with_meta(text, payload))
            }
            "title" => {
                let title = input
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| ToolError::InvalidInput("missing `title`".to_owned()))?;
                let _ = self
                    .manager
                    .set_title(&swarm_id, title)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolOutput::text(format!("Swarm title set to `{title}`.")))
            }
            "add" => {
                let opt_str = |key: &str| {
                    input
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                };
                let name = input
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ToolError::InvalidInput("missing `name`".to_owned()))?;
                let workspace = opt_str("workspace").map(|w| match w.as_str() {
                    "worktree" => SwarmWorkspaceMode::Worktree,
                    _ => SwarmWorkspaceMode::Inherit,
                });
                let snap = self
                    .manager
                    .add_member(&SwarmAddMemberInput {
                        directory: Some(dir),
                        session_id: Some(swarm_id),
                        name: name.to_owned(),
                        brief: opt_str("brief"),
                        model: opt_str("model"),
                        workspace,
                        server_key: opt_str("server"),
                        server_name: None,
                        target_directory: opt_str("targetDirectory"),
                    })
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolOutput::text_with_meta(
                    format!("Added worker `@{}` to Swarm.", normalize_worker_name(name)),
                    serde_json::to_value(&snap).unwrap_or(Value::Null),
                ))
            }
            "model" => {
                let name = input
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidInput("missing `name`".to_owned()))?;
                let model = input
                    .get("model")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidInput("missing `model`".to_owned()))?;
                let _ = self
                    .manager
                    .set_member_model(&SwarmSetMemberModelInput {
                        directory: Some(dir),
                        session_id: Some(swarm_id),
                        name: name.to_owned(),
                        model: model.to_owned(),
                    })
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolOutput::text(format!(
                    "Switched `@{name}` to model `{model}`."
                )))
            }
            "merge" => {
                if role != SwarmMemberRole::Leader {
                    return Err(ToolError::PermissionDenied(
                        "Only team leader can merge a worker worktree.".to_owned(),
                    ));
                }
                let name = input
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidInput("missing `name`".to_owned()))?;
                let res = self
                    .manager
                    .merge_worktree(&SwarmWorktreeActionInput {
                        directory: Some(dir),
                        session_id: swarm_id,
                        name: name.to_owned(),
                    })
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolOutput::text_with_meta(
                    res.message.clone(),
                    serde_json::to_value(&res).unwrap_or(Value::Null),
                ))
            }
            "kill" => {
                let name = input
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidInput("missing `name`".to_owned()))?;
                let _ = self
                    .manager
                    .remove_member(&SwarmRemoveMemberInput {
                        directory: Some(dir),
                        session_id: Some(swarm_id),
                        name: name.to_owned(),
                    })
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolOutput::text(format!("Terminated worker `@{name}`.")))
            }
            other => Err(ToolError::InvalidInput(format!(
                "unknown swarm_manage action `{other}`"
            ))),
        }
    }
}

struct SwarmPostTool {
    manager: SwarmManager,
}

#[async_trait]
impl Tool for SwarmPostTool {
    fn name(&self) -> &'static str {
        "swarm_post"
    }

    fn description(&self) -> &'static str {
        "Post a message to the shared Swarm group chat. Include `@leader`, `@<worker>`, or `@all` to wake teammates."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": { "type": "string" }
            },
            "required": ["text"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let text = input
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidInput("missing `text`".to_owned()))?;
        let (swarm_id, caller, _) = self
            .manager
            .resolve_member_for_session(&ctx.session_id)
            .await
            .unwrap_or_else(|| {
                (
                    ctx.session_id.clone(),
                    LEADER_NAME.to_owned(),
                    SwarmMemberRole::Leader,
                )
            });
        let (_, delivered) = self
            .manager
            .post_internal(&swarm_id, &caller, text, SwarmMessageKind::Chat)
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolOutput::text_with_meta(
            format!(
                "Posted to Swarm board (delivered to: {}).",
                delivered.join(", ")
            ),
            json!({ "ok": true, "deliveredTo": delivered }),
        ))
    }
}

struct SwarmTaskTool {
    manager: SwarmManager,
}

#[async_trait]
impl Tool for SwarmTaskTool {
    fn name(&self) -> &'static str {
        "swarm_task"
    }

    fn description(&self) -> &'static str {
        "View or update the shared Swarm task board (`list`, `create`, `claim`, `update`, `complete`)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["list", "create", "claim", "update", "complete"] },
                "id": { "type": "string" },
                "title": { "type": "string" },
                "description": { "type": "string" },
                "owner": { "type": "string" },
                "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "blocked"] },
                "dependsOn": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let action = input
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidInput("missing `action`".to_owned()))?;
        let (swarm_id, caller, _) = self
            .manager
            .resolve_member_for_session(&ctx.session_id)
            .await
            .unwrap_or_else(|| {
                (
                    ctx.session_id.clone(),
                    LEADER_NAME.to_owned(),
                    SwarmMemberRole::Leader,
                )
            });

        let opt_str = |key: &str| {
            input
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let status = opt_str("status").and_then(|s| match s {
            "pending" => Some(SwarmTaskStatus::Pending),
            "in_progress" => Some(SwarmTaskStatus::InProgress),
            "completed" => Some(SwarmTaskStatus::Completed),
            "blocked" => Some(SwarmTaskStatus::Blocked),
            _ => None,
        });
        let depends_on = input.get("dependsOn").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(ToOwned::to_owned)
                .collect()
        });

        let tasks = self
            .manager
            .mutate_task(
                &swarm_id,
                &caller,
                action,
                opt_str("id"),
                opt_str("title"),
                opt_str("description"),
                opt_str("owner"),
                status,
                depends_on,
            )
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let text = serde_json::to_string_pretty(&tasks).unwrap_or_else(|_| "[]".to_owned());
        Ok(ToolOutput::text_with_meta(
            text,
            json!({ "ok": true, "tasks": tasks }),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pigu_core::SessionEngineConfig;
    use pigu_db::{OpenOptions, PiguDb};
    use pigu_providers::{ChatRequest, LlmProvider, ProviderRegistry, ProviderResult, StreamChunk};
    use pigu_schema::provider::{
        ModelCapabilities, ModelCost, ModelInfo, ModelLimit, ProviderInfo, ProviderProtocol,
    };
    use pigu_tools::McpManager;
    use tempfile::TempDir;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::*;

    struct QuickProvider;

    #[async_trait]
    impl LlmProvider for QuickProvider {
        async fn stream(
            &self,
            _req: ChatRequest,
            tx: mpsc::Sender<ProviderResult<StreamChunk>>,
            _cancel: CancellationToken,
        ) -> ProviderResult<()> {
            let _ = tx
                .send(Ok(StreamChunk::TextDelta("Worker ACK".into())))
                .await;
            let _ = tx
                .send(Ok(StreamChunk::Finish {
                    reason: "stop".into(),
                }))
                .await;
            Ok(())
        }
    }

    #[tokio::test]
    async fn manages_swarm_roster_mentions_tasks_and_subagent_delegation() {
        let dir = TempDir::new().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();

        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let providers = ProviderRegistry::empty();
        let mut models = BTreeMap::new();
        models.insert(
            "fast".into(),
            ModelInfo {
                id: "fast".into(),
                provider_id: "mock".into(),
                name: "Mock Fast".into(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".into(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".into(),
                base_url: None,
                modality: None,
            },
        );
        providers.register_override(
            ProviderInfo {
                id: "mock".into(),
                name: "Mock".into(),
                source: "custom".into(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models,
            },
            Arc::new(QuickProvider),
        );

        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace.clone(),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                memory_data_dir: dir.path().join("data"),
                auto_approve_permissions: true,
                ..SessionEngineConfig::default()
            },
            db,
            providers,
            McpManager::new(),
        );
        let remotes = RemoteServerRegistry::new();
        let swarm_mgr = SwarmManager::new(engine.clone(), remotes.clone(), dir.path().join("data"));
        let subagent_mgr = crate::SubagentManager::new(
            engine.clone(),
            remotes,
            dir.path().join("config"),
            dir.path().join("home"),
        );

        let root = engine
            .create_session(&SessionCreateInput::default())
            .await
            .unwrap();

        // 1. SubAgent foreground delegation
        let sub_res = subagent_mgr
            .run_subagent(
                &root.id,
                &workspace.display().to_string(),
                "explore",
                "Inspect repo",
                "Check structure",
                None,
                None,
                false,
            )
            .await
            .unwrap();
        assert_eq!(sub_res["status"], "completed");
        assert_eq!(sub_res["output"], "Worker ACK");

        // 2. Swarm add worker + shared task + @mention post
        let snap = swarm_mgr
            .add_member(&SwarmAddMemberInput {
                directory: Some(workspace.display().to_string()),
                session_id: Some(root.id.clone()),
                name: "backend".into(),
                brief: Some("Build API".into()),
                model: None,
                workspace: Some(SwarmWorkspaceMode::Inherit),
                server_key: None,
                server_name: None,
                target_directory: None,
            })
            .await
            .unwrap();
        assert_eq!(snap.members.len(), 2);
        assert_eq!(snap.messages.len(), 1);
        assert_eq!(snap.messages[0].mentions, vec!["backend"]);

        let tasks = swarm_mgr
            .mutate_task(
                &root.id,
                LEADER_NAME,
                "create",
                None,
                Some("Implement handler"),
                None,
                Some("backend"),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(tasks.len(), 1);
        let done_tasks = swarm_mgr
            .mutate_task(
                &root.id,
                "backend",
                "complete",
                Some(&tasks[0].id),
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(done_tasks[0].status, SwarmTaskStatus::Completed);
    }
}
