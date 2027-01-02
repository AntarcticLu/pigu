//! `SubAgent` role catalog, project/global overrides, local & cross-SSH delegation, and `subagent` tool.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use pigu_core::SessionEngine;
use pigu_schema::api::LocationRef;
use pigu_schema::event::event_types;
use pigu_schema::permission::{PermissionDecision, PermissionRule};
use pigu_schema::session::{
    AssistantContent, InboxDelivery, SessionCreateInput, SessionMessage, SessionPromptInput,
    SessionSyntheticInput,
};
use pigu_schema::swarm::{
    RemoteExecutionTarget, SubagentRole, SubagentRun, SubagentRunStatus, SubagentScope,
    SubagentSetEnabledInput, SubagentSetModelInput, SubagentSetTargetInput, SubagentSnapshot,
    SubagentSnapshotInput,
};
use pigu_tools::{Tool, ToolContext, ToolError, ToolOutput, ToolResult};
use serde_json::{Value, json};

use crate::error::{SwarmError, SwarmResult};
use crate::remote::{
    RemoteServerRegistry, build_remote_permissions, extract_remote_assistant_result,
};
use crate::store::{
    SubagentModelStore, format_model_ref, normalize_directory, now_millis, parse_model_ref_str,
    read_subagent_store, write_subagent_store,
};

/// Manages `SubAgent` role configuration, local/remote child runs, RPC methods, and the `subagent` tool.
#[derive(Clone)]
pub struct SubagentManager {
    inner: Arc<SubagentInner>,
}

struct SubagentInner {
    engine: SessionEngine,
    remotes: RemoteServerRegistry,
    config_dir: PathBuf,
    home_dir: PathBuf,
    runs: RwLock<BTreeMap<String, SubagentRun>>,
}

impl SubagentManager {
    /// Constructs a new [`SubagentManager`].
    #[must_use]
    pub fn new(
        engine: SessionEngine,
        remotes: RemoteServerRegistry,
        config_dir: PathBuf,
        home_dir: PathBuf,
    ) -> Self {
        Self {
            inner: Arc::new(SubagentInner {
                engine,
                remotes,
                config_dir,
                home_dir,
                runs: RwLock::new(BTreeMap::new()),
            }),
        }
    }

    /// Returns a [`Tool`] implementation for the `subagent` delegation tool.
    #[must_use]
    pub fn as_tool(&self) -> Arc<dyn Tool> {
        Arc::new(SubagentTool {
            manager: self.clone(),
        })
    }

    /// Returns all `SubAgent` tools (`subagent`, `subagent_create`, `subagent_list`) for `ToolRegistry`.
    #[must_use]
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(SubagentTool {
                manager: self.clone(),
            }),
            Arc::new(SubagentCreateTool {
                manager: self.clone(),
            }),
            Arc::new(SubagentListTool {
                manager: self.clone(),
            }),
        ]
    }

    /// Computes a full [`SubagentSnapshot`] for `(directory, session_id)`.
    #[must_use]
    pub fn snapshot(&self, input: &SubagentSnapshotInput) -> SubagentSnapshot {
        let dir = normalize_directory(input.directory.as_deref());
        let store = read_subagent_store(&self.inner.config_dir, &self.inner.home_dir);
        let roles = build_role_catalog(&dir, &store, &self.inner.config_dir, &self.inner.home_dir);

        let mut runs = Vec::new();
        let mut seen_run_ids = std::collections::HashSet::new();
        if let Ok(guard) = self.inner.runs.read() {
            for run in guard.values() {
                if let Some(parent_sid) = input.session_id.as_deref()
                    && run.parent_session_id != parent_sid
                {
                    continue;
                }
                seen_run_ids.insert(run.session_id.clone());
                runs.push(run.clone());
            }
        }
        // Hydrate persisted local child SubAgent sessions from SQLite when not in memory (e.g. after restart).
        if let Some(parent_sid) = input.session_id.as_deref()
            && let Some(db) = self.inner.engine.db()
            && let Ok((children, _)) = db.list_sessions_full(&pigu_db::SessionListFilter {
                parent_id: Some(parent_sid.to_owned()),
                limit: 50,
                ..pigu_db::SessionListFilter::default()
            })
        {
            for child in children {
                if !seen_run_ids.insert(child.id.clone()) {
                    continue;
                }
                let is_swarm_worker = child
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("swarmRole"))
                    .and_then(Value::as_str)
                    .is_some();
                if is_swarm_worker {
                    continue;
                }
                let agent_id = child
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("subagentID"))
                    .and_then(Value::as_str)
                    .or(child.agent.as_deref())
                    .unwrap_or("general")
                    .to_owned();
                let description = child
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| format!("SubAgent {agent_id}"));
                let model = child.model.as_ref().map(format_model_ref);
                runs.push(SubagentRun {
                    session_id: child.id,
                    parent_session_id: parent_sid.to_owned(),
                    title: description,
                    agent: agent_id,
                    model,
                    server_key: None,
                    server_name: None,
                    directory: Some(child.location.directory),
                    status: SubagentRunStatus::Completed,
                    created_at: child.time.created,
                    updated_at: child.time.updated,
                });
            }
        }
        runs.sort_by_key(|a| std::cmp::Reverse(a.updated_at));

        SubagentSnapshot {
            directory: dir,
            roles,
            runs,
        }
    }

    /// Updates a global or project-scoped model override for one `SubAgent` role.
    pub fn set_model(&self, input: &SubagentSetModelInput) -> SwarmResult<SubagentSnapshot> {
        let agent_id = input.agent_id.trim();
        if agent_id.is_empty() {
            return Err(SwarmError::InvalidInput(
                "agentID cannot be empty".to_owned(),
            ));
        }
        let mut store = read_subagent_store(&self.inner.config_dir, &self.inner.home_dir);
        let model = input.model.trim();
        let dir = normalize_directory(input.directory.as_deref());

        match input.scope {
            SubagentScope::Global => {
                if model.is_empty() {
                    store.global.remove(agent_id);
                } else {
                    store.global.insert(agent_id.to_owned(), model.to_owned());
                }
            }
            SubagentScope::Project => {
                if dir.is_empty() {
                    return Err(SwarmError::InvalidInput(
                        "directory is required for project scope".to_owned(),
                    ));
                }
                let entry = store.projects.entry(dir.clone()).or_default();
                if model.is_empty() {
                    entry.remove(agent_id);
                } else {
                    entry.insert(agent_id.to_owned(), model.to_owned());
                }
                if entry.is_empty() {
                    store.projects.remove(&dir);
                }
            }
        }
        write_subagent_store(&self.inner.config_dir, &store)?;
        let snap = self.snapshot(&SubagentSnapshotInput {
            directory: Some(dir.clone()),
            session_id: None,
        });
        self.emit_changed(&dir, &snap);
        Ok(snap)
    }

    /// Enables or disables one `SubAgent` role for a project directory.
    pub fn set_enabled(&self, input: &SubagentSetEnabledInput) -> SwarmResult<SubagentSnapshot> {
        let agent_id = input.agent_id.trim();
        let dir = normalize_directory(input.directory.as_deref());
        if agent_id.is_empty() || dir.is_empty() {
            return Err(SwarmError::InvalidInput(
                "agentID and directory are required".to_owned(),
            ));
        }
        let mut store = read_subagent_store(&self.inner.config_dir, &self.inner.home_dir);
        if is_builtin_subagent(agent_id) {
            let list = store
                .project_enabled_builtins
                .entry(dir.clone())
                .or_insert_with(|| vec!["explore".to_owned(), "general".to_owned()]);
            if input.enabled {
                if !list.iter().any(|x| x == agent_id) {
                    list.push(agent_id.to_owned());
                }
            } else {
                list.retain(|x| x != agent_id);
            }
        } else {
            let list = store
                .project_disabled_custom
                .entry(dir.clone())
                .or_default();
            if input.enabled {
                list.retain(|x| x != agent_id);
            } else if !list.iter().any(|x| x == agent_id) {
                list.push(agent_id.to_owned());
            }
        }
        write_subagent_store(&self.inner.config_dir, &store)?;
        let snap = self.snapshot(&SubagentSnapshotInput {
            directory: Some(dir.clone()),
            session_id: None,
        });
        self.emit_changed(&dir, &snap);
        Ok(snap)
    }

    /// Configures a cross-SSH remote execution target for one `SubAgent` role in a project.
    pub fn set_target(&self, input: &SubagentSetTargetInput) -> SwarmResult<SubagentSnapshot> {
        let agent_id = input.agent_id.trim();
        let dir = normalize_directory(input.directory.as_deref());
        if agent_id.is_empty() || dir.is_empty() {
            return Err(SwarmError::InvalidInput(
                "agentID and directory are required".to_owned(),
            ));
        }
        let mut store = read_subagent_store(&self.inner.config_dir, &self.inner.home_dir);
        let server_key = input.server_key.as_deref().unwrap_or("").trim();
        let old_host = store
            .project_targets
            .get(&dir)
            .and_then(|m| m.get(agent_id))
            .map(|t| t.server_key.clone());
        let new_host = (!server_key.is_empty()).then(|| server_key.to_owned());
        if old_host != new_host
            && let Some(proj_models) = store.projects.get_mut(&dir)
        {
            // Clear host-specific model override when switching execution host.
            proj_models.remove(agent_id);
            if proj_models.is_empty() {
                store.projects.remove(&dir);
            }
        }
        let entry = store.project_targets.entry(dir.clone()).or_default();
        if server_key.is_empty() {
            entry.remove(agent_id);
        } else {
            entry.insert(
                agent_id.to_owned(),
                RemoteExecutionTarget {
                    server_key: server_key.to_owned(),
                    server_name: input
                        .server_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                    directory: input
                        .target_directory
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                },
            );
        }
        if entry.is_empty() {
            store.project_targets.remove(&dir);
        }
        write_subagent_store(&self.inner.config_dir, &store)?;
        let snap = self.snapshot(&SubagentSnapshotInput {
            directory: Some(dir.clone()),
            session_id: None,
        });
        self.emit_changed(&dir, &snap);
        Ok(snap)
    }

    /// Creates or updates a persistent custom `SubAgent` role definition (project or global scope)
    /// via natural language, optionally binding a default model and/or remote SSH execution target.
    #[allow(clippy::too_many_arguments)]
    pub fn create_role(
        &self,
        parent_dir: &str,
        raw_id: &str,
        display_name: Option<&str>,
        description: &str,
        system_prompt: &str,
        model: Option<&str>,
        read_only: bool,
        scope: SubagentScope,
        server: Option<&str>,
        target_directory: Option<&str>,
    ) -> SwarmResult<Value> {
        let agent_id = sanitize_subagent_id(raw_id)?;
        let dir = normalize_directory(Some(parent_dir));
        let clean_name = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&agent_id);
        let clean_desc = description.trim();
        let clean_sys = system_prompt.trim();

        let agents_dir = match scope {
            SubagentScope::Global => self.inner.config_dir.join("agents"),
            SubagentScope::Project => {
                if dir.is_empty() {
                    return Err(SwarmError::InvalidInput(
                        "project directory is required for project-scoped subagent".to_owned(),
                    ));
                }
                Path::new(&dir).join(".pigu").join("agents")
            }
        };

        let mut file_path_str: Option<String> = None;
        if !is_builtin_subagent(&agent_id) {
            std::fs::create_dir_all(&agents_dir)?;
            let file_path = agents_dir.join(format!("{agent_id}.md"));
            let mut md = String::from("---\n");
            let _ = writeln!(md, "name: {}", yaml_quote(clean_name));
            if !clean_desc.is_empty() {
                let _ = writeln!(md, "description: {}", yaml_quote(clean_desc));
            }
            if read_only {
                md.push_str("readOnly: true\n");
            }
            md.push_str("---\n\n");
            if !clean_sys.is_empty() {
                md.push_str(clean_sys);
                md.push('\n');
            } else if !clean_desc.is_empty() {
                md.push_str(clean_desc);
                md.push('\n');
            }
            std::fs::write(&file_path, md)?;
            file_path_str = Some(file_path.display().to_string());
        }

        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            let _ = self.set_model(&SubagentSetModelInput {
                agent_id: agent_id.clone(),
                model: m.to_owned(),
                scope,
                directory: (!dir.is_empty()).then_some(dir.clone()),
            })?;
        }

        if let Some(srv) = server.map(str::trim).filter(|s| !s.is_empty())
            && !dir.is_empty()
        {
            let resolved = self.resolve_remote_key_and_name(srv);
            let (skey, sname) = resolved.unwrap_or_else(|| (srv.to_owned(), srv.to_owned()));
            let _ = self.set_target(&SubagentSetTargetInput {
                agent_id: agent_id.clone(),
                directory: Some(dir.clone()),
                server_key: Some(skey),
                server_name: Some(sname),
                target_directory: target_directory
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            })?;
        }

        let snap = self.snapshot(&SubagentSnapshotInput {
            directory: (!dir.is_empty()).then_some(dir.clone()),
            session_id: None,
        });
        self.emit_changed(&dir, &snap);

        Ok(json!({
            "id": agent_id,
            "name": clean_name,
            "description": clean_desc,
            "readOnly": read_only,
            "scope": match scope { SubagentScope::Global => "global", SubagentScope::Project => "project" },
            "filePath": file_path_str,
            "model": model,
            "server": server,
        }))
    }

    fn resolve_remote_key_and_name(&self, query: &str) -> Option<(String, String)> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        let list = self.inner.remotes.list();
        list.iter()
            .find(|r| r.key.eq_ignore_ascii_case(trimmed) || r.name.eq_ignore_ascii_case(trimmed))
            .or_else(|| {
                list.iter()
                    .find(|r| r.key.to_ascii_lowercase().contains(&lower))
            })
            .map(|r| (r.key.clone(), r.name.clone()))
    }

    /// Executes one local or cross-SSH `SubAgent` delegation (foreground or background).
    #[allow(clippy::too_many_arguments)]
    pub async fn run_subagent(
        &self,
        parent_session_id: &str,
        parent_dir: &str,
        agent_id: &str,
        description: &str,
        prompt: &str,
        model_override: Option<&str>,
        existing_session_id: Option<&str>,
        background: bool,
    ) -> SwarmResult<Value> {
        self.run_subagent_with_options(
            parent_session_id,
            parent_dir,
            agent_id,
            description,
            prompt,
            model_override,
            existing_session_id,
            background,
            None,
            None,
            None,
        )
        .await
    }

    /// Executes one local or cross-SSH `SubAgent` delegation with optional ad-hoc system prompt
    /// and remote server overrides.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_subagent_with_options(
        &self,
        parent_session_id: &str,
        parent_dir: &str,
        agent_id: &str,
        description: &str,
        prompt: &str,
        model_override: Option<&str>,
        existing_session_id: Option<&str>,
        background: bool,
        system_override: Option<&str>,
        server_override: Option<&str>,
        target_dir_override: Option<&str>,
    ) -> SwarmResult<Value> {
        // Normalize optional string inputs so strict-schema LLMs passing `""` for omitted
        // fields behave identically to omitting the field.
        let existing_session_id = existing_session_id.map(str::trim).filter(|s| !s.is_empty());
        let dir = normalize_directory(Some(parent_dir));
        let store = read_subagent_store(&self.inner.config_dir, &self.inner.home_dir);
        let roles = build_role_catalog(&dir, &store, &self.inner.config_dir, &self.inner.home_dir);
        let mut role = roles
            .into_iter()
            .find(|r| r.id.eq_ignore_ascii_case(agent_id))
            .unwrap_or_else(|| SubagentRole {
                id: agent_id.to_owned(),
                name: agent_id.to_owned(),
                description: format!("Delegated subagent `{agent_id}`"),
                builtin: false,
                enabled: true,
                read_only: false,
                system: None,
                steps: Some(25),
                permissions: Vec::new(),
                global_model: None,
                project_model: None,
                effective_model: None,
                configured_model: None,
                target: None,
            });
        if let Some(sys) = system_override.map(str::trim).filter(|s| !s.is_empty()) {
            role.system = Some(sys.to_owned());
        }

        // Check if existing run, explicit server override, or role target routes to a remote SSH server.
        let existing_run = existing_session_id.and_then(|sid| {
            self.inner
                .runs
                .read()
                .ok()
                .and_then(|g| g.get(sid).cloned())
        });
        let explicit_server_key = server_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|srv| {
                self.resolve_remote_key_and_name(srv)
                    .map_or_else(|| srv.to_owned(), |(k, _)| k)
            });
        let target_server_key = existing_run
            .as_ref()
            .and_then(|r| r.server_key.clone())
            .or(explicit_server_key)
            .or_else(|| role.target.as_ref().map(|t| t.server_key.clone()));

        let model_str = model_override
            .filter(|s| !s.trim().is_empty())
            .or(role.effective_model.as_deref());

        if let Some(server_key) = target_server_key {
            let remote_dir = target_dir_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| role.target.as_ref().and_then(|t| t.directory.as_deref()));
            return self
                .run_remote_subagent(
                    parent_session_id,
                    &dir,
                    &role,
                    &server_key,
                    remote_dir,
                    description,
                    prompt,
                    model_str,
                    existing_run,
                    background,
                )
                .await;
        }

        // Local child session execution. When no role/call override is configured, inherit
        // the parent session's active model instead of falling back to an unrelated global default.
        let resolved_model = match parse_model_ref_str(model_str) {
            Some(m) => Some(m),
            None => self
                .inner
                .engine
                .get_session(parent_session_id)
                .await
                .ok()
                .and_then(|parent| parent.model),
        };
        let child_session = if let Some(sid) = existing_session_id {
            let existing = self.inner.engine.get_session(sid).await?;
            if let Some(m) = &resolved_model {
                let _ = self.inner.engine.switch_model(sid, m).await;
            }
            existing
        } else {
            self.inner
                .engine
                .create_session(&SessionCreateInput {
                    parent_id: Some(parent_session_id.to_owned()),
                    location: Some(LocationRef {
                        directory: dir.clone(),
                    }),
                    title: Some(description.to_owned()),
                    agent: Some(if self.inner.engine.agents().get(&role.id).is_some() {
                        role.id.clone()
                    } else {
                        "pigu".to_owned()
                    }),
                    model: resolved_model.clone(),
                    permissions: (!role.permissions.is_empty()).then(|| role.permissions.clone()),
                    metadata: Some(json!({
                        "piguSubagentRole": role.id,
                        "piguSubagentParentSessionID": parent_session_id,
                    })),
                    ..SessionCreateInput::default()
                })
                .await?
        };

        let now = now_millis();
        let display_model = resolved_model
            .as_ref()
            .map(format_model_ref)
            .or_else(|| child_session.model.as_ref().map(format_model_ref));
        self.upsert_run(
            &dir,
            SubagentRun {
                session_id: child_session.id.clone(),
                parent_session_id: parent_session_id.to_owned(),
                title: description.to_owned(),
                agent: role.id.clone(),
                model: display_model,
                server_key: None,
                server_name: None,
                directory: Some(dir.clone()),
                status: SubagentRunStatus::Running,
                created_at: now,
                updated_at: now,
            },
        );

        let full_prompt = if existing_session_id.is_none()
            && let Some(sys) = role.system.as_deref().filter(|s| !s.trim().is_empty())
        {
            format!(
                "<subagent_role_instructions>\n{sys}\n</subagent_role_instructions>\n\n{prompt}"
            )
        } else {
            prompt.to_owned()
        };

        self.inner
            .engine
            .prompt(
                &child_session.id,
                SessionPromptInput {
                    text: full_prompt,
                    ..SessionPromptInput::default()
                },
            )
            .await?;

        if background {
            let mgr = self.clone();
            let child_sid = child_session.id.clone();
            let parent_sid = parent_session_id.to_owned();
            let role_id = role.id.clone();
            let desc = description.to_owned();
            let dir_clone = dir.clone();
            tokio::spawn(async move {
                let _ = mgr.inner.engine.wait(&child_sid).await;
                let text = mgr.collect_local_assistant_text(&child_sid).await;
                mgr.update_run_status(&dir_clone, &child_sid, SubagentRunStatus::Completed);
                let _ = mgr
                    .inner
                    .engine
                    .synthetic(
                        &parent_sid,
                        SessionSyntheticInput {
                            id: None,
                            text: format!(
                                "[SubAgent `{role_id}` ({desc}, sessionID: {child_sid}) completed]\n{text}"
                            ),
                            description: Some(format!("SubAgent `{role_id}` completed")),
                            metadata: Some(json!({ "subagentSessionID": child_sid })),
                            delivery: InboxDelivery::Steer,
                            resume: true,
                        },
                    )
                    .await;
            });

            return Ok(json!({
                "sessionID": child_session.id,
                "status": "running",
                "output": format!(
                    "SubAgent `{}` is running in the background (sessionID: {}). You will be notified automatically upon completion.",
                    role.id, child_session.id
                ),
            }));
        }

        self.inner.engine.wait(&child_session.id).await?;
        let text = self.collect_local_assistant_text(&child_session.id).await;
        self.update_run_status(&dir, &child_session.id, SubagentRunStatus::Completed);

        Ok(json!({
            "sessionID": child_session.id,
            "status": "completed",
            "output": text,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_remote_subagent(
        &self,
        parent_session_id: &str,
        parent_dir: &str,
        role: &SubagentRole,
        server_key: &str,
        target_dir: Option<&str>,
        description: &str,
        prompt: &str,
        model_str: Option<&str>,
        existing_run: Option<SubagentRun>,
        background: bool,
    ) -> SwarmResult<Value> {
        let remote = self
            .inner
            .remotes
            .resolve(server_key)
            .ok_or_else(|| SwarmError::Remote {
                server: server_key.to_owned(),
                message: format!(
                    "Remote SSH server `{server_key}` is not connected. Connect it in Pigu before running subagent `{}`.",
                    role.id
                ),
            })?;

        let parsed_model = parse_model_ref_str(model_str);
        let (remote_sid, resolved_dir) = if let Some(prev) = &existing_run {
            if let Some(m) = &parsed_model {
                let _ = self
                    .inner
                    .remotes
                    .fetch_json(
                        &remote,
                        reqwest::Method::POST,
                        &format!("/api/session/{}/model", prev.session_id),
                        Some(&json!({ "model": m })),
                        15_000,
                    )
                    .await;
            }
            (prev.session_id.clone(), prev.directory.clone())
        } else {
            let expanded_dir = self
                .inner
                .remotes
                .resolve_remote_directory(&remote, target_dir)
                .await;
            let mut body = serde_json::Map::new();
            body.insert("title".to_owned(), Value::String(description.to_owned()));
            if let Some(d) = &expanded_dir {
                body.insert("location".to_owned(), json!({ "directory": d }));
            }
            if let Some(m) = &parsed_model {
                body.insert("model".to_owned(), serde_json::to_value(m)?);
            }
            body.insert(
                "permissions".to_owned(),
                serde_json::to_value(build_remote_permissions(&role.permissions))?,
            );
            body.insert(
                "metadata".to_owned(),
                json!({
                    "piguRemoteSubagent": true,
                    "piguRemoteParentSessionID": parent_session_id,
                    "piguRemoteSubagentAgent": role.id,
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
            let sid = created
                .get("data")
                .and_then(|d| d.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| SwarmError::Remote {
                    server: remote.name.clone(),
                    message: "remote /api/session response missing data.id".to_owned(),
                })?
                .to_owned();
            let rdir = created
                .get("data")
                .and_then(|d| d.get("location"))
                .and_then(|l| l.get("directory"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or(expanded_dir);
            (sid, rdir)
        };

        let now = now_millis();
        self.upsert_run(
            parent_dir,
            SubagentRun {
                session_id: remote_sid.clone(),
                parent_session_id: parent_session_id.to_owned(),
                title: description.to_owned(),
                agent: role.id.clone(),
                model: model_str.map(ToOwned::to_owned),
                server_key: Some(remote.key.clone()),
                server_name: Some(remote.name.clone()),
                directory: resolved_dir.clone(),
                status: SubagentRunStatus::Running,
                created_at: existing_run.as_ref().map_or(now, |r| r.created_at),
                updated_at: now,
            },
        );

        let remote_text = if existing_run.is_none()
            && let Some(sys) = role.system.as_deref().filter(|s| !s.trim().is_empty())
        {
            format!(
                "<subagent_role_instructions>\n{sys}\n</subagent_role_instructions>\n\nYou are a subagent spawned by another session.\n{prompt}"
            )
        } else {
            prompt.to_owned()
        };

        self.inner
            .remotes
            .fetch_json(
                &remote,
                reqwest::Method::POST,
                &format!("/api/session/{remote_sid}/prompt"),
                Some(&json!({ "text": remote_text })),
                30_000,
            )
            .await?;

        if background {
            let mgr = self.clone();
            let remote_clone = remote.clone();
            let rsid = remote_sid.clone();
            let psid = parent_session_id.to_owned();
            let pdir = parent_dir.to_owned();
            let role_id = role.id.clone();
            let desc = description.to_owned();
            tokio::spawn(async move {
                let output = mgr.wait_and_read_remote(&remote_clone, &rsid).await;
                let (status, text) = match output {
                    Ok(t) => (SubagentRunStatus::Completed, t),
                    Err(err) => (SubagentRunStatus::Error, format!("Error: {err}")),
                };
                mgr.update_run_status(&pdir, &rsid, status);
                let _ = mgr
                    .inner
                    .engine
                    .synthetic(
                        &psid,
                        SessionSyntheticInput {
                            id: None,
                            text: format!(
                                "[Remote SubAgent `{role_id}` on {} ({desc}, sessionID: {rsid}) finished]\n{text}",
                                remote_clone.name
                            ),
                            description: Some(format!("Remote SubAgent `{role_id}` completed")),
                            metadata: Some(json!({ "remoteSessionID": rsid })),
                            delivery: InboxDelivery::Steer,
                            resume: true,
                        },
                    )
                    .await;
            });

            return Ok(json!({
                "sessionID": remote_sid,
                "status": "running",
                "output": format!(
                    "Remote SubAgent `{}` on {} is running in the background (sessionID: {remote_sid}).",
                    role.id, remote.name
                ),
            }));
        }

        let text = self.wait_and_read_remote(&remote, &remote_sid).await?;
        self.update_run_status(parent_dir, &remote_sid, SubagentRunStatus::Completed);
        Ok(json!({
            "sessionID": remote_sid,
            "status": "completed",
            "output": text,
        }))
    }

    async fn wait_and_read_remote(
        &self,
        remote: &pigu_schema::mobile::RemoteServerEntry,
        remote_sid: &str,
    ) -> SwarmResult<String> {
        let _ = self
            .inner
            .remotes
            .fetch_json(
                remote,
                reqwest::Method::POST,
                &format!("/api/session/{remote_sid}/wait"),
                None,
                300_000,
            )
            .await;
        // Brief safety pause if remote server does not implement `/wait` synchronously.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let msgs = self
            .inner
            .remotes
            .fetch_json(
                remote,
                reqwest::Method::GET,
                &format!("/api/session/{remote_sid}/message?limit=50"),
                None,
                15_000,
            )
            .await?;
        extract_remote_assistant_result(&msgs).map_err(|msg| SwarmError::Remote {
            server: remote.name.clone(),
            message: msg,
        })
    }

    async fn collect_local_assistant_text(&self, session_id: &str) -> String {
        let Ok((messages, _)) = self
            .inner
            .engine
            .list_messages(session_id, 50, 0, true)
            .await
        else {
            return "(unable to read subagent messages)".to_owned();
        };
        for msg in messages {
            if let SessionMessage::Assistant { content, error, .. } = msg {
                if let Some(err) = error {
                    return format!("SubAgent failed: {}", err.message);
                }
                let text = content
                    .iter()
                    .filter_map(|part| match part {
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
        "(completed with no text output)".to_owned()
    }

    fn upsert_run(&self, dir: &str, run: SubagentRun) {
        let parent_sid = run.parent_session_id.clone();
        if let Ok(mut guard) = self.inner.runs.write() {
            guard.insert(run.session_id.clone(), run);
        }
        let snap = self.snapshot(&SubagentSnapshotInput {
            directory: Some(dir.to_owned()),
            session_id: Some(parent_sid),
        });
        self.emit_changed(dir, &snap);
    }

    fn update_run_status(&self, dir: &str, session_id: &str, status: SubagentRunStatus) {
        let parent_sid = if let Ok(mut guard) = self.inner.runs.write()
            && let Some(run) = guard.get_mut(session_id)
        {
            run.status = status;
            run.updated_at = now_millis();
            Some(run.parent_session_id.clone())
        } else {
            None
        };
        if let Some(psid) = parent_sid {
            let snap = self.snapshot(&SubagentSnapshotInput {
                directory: Some(dir.to_owned()),
                session_id: Some(psid),
            });
            self.emit_changed(dir, &snap);
        }
    }

    fn emit_changed(&self, dir: &str, snapshot: &SubagentSnapshot) {
        self.inner.engine.bus().publish(
            event_types::SUBAGENT_CHANGED,
            (!dir.is_empty()).then_some(dir),
            json!({
                "directory": dir,
                "snapshot": snapshot,
            }),
        );
    }
}

fn is_builtin_subagent(agent_id: &str) -> bool {
    matches!(agent_id, "explore" | "general")
}

fn build_role_catalog(
    directory: &str,
    store: &SubagentModelStore,
    config_dir: &Path,
    home_dir: &Path,
) -> Vec<SubagentRole> {
    let mut roles = Vec::new();
    let project_models = store.projects.get(directory);
    let enabled_builtins = store.project_enabled_builtins.get(directory);
    let disabled_custom = store.project_disabled_custom.get(directory);
    let targets = store.project_targets.get(directory);

    let builtin_specs = [
        (
            "explore",
            "Explore",
            "Fast read-only codebase explorer for searching files, symbols, and call chains.",
            true,
            vec![
                PermissionRule {
                    action: "read".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Allow,
                },
                PermissionRule {
                    action: "write".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Deny,
                },
                PermissionRule {
                    action: "edit".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Deny,
                },
                PermissionRule {
                    action: "shell".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Deny,
                },
            ],
        ),
        (
            "general",
            "General",
            "Full-capability delegated worker for focused implementation, debugging, and verification.",
            false,
            vec![
                PermissionRule {
                    action: "read".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Allow,
                },
                PermissionRule {
                    action: "write".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Allow,
                },
                PermissionRule {
                    action: "edit".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Allow,
                },
            ],
        ),
    ];

    for (id, name, desc, read_only, perms) in builtin_specs {
        let global_model = store.global.get(id).cloned();
        let project_model = project_models.and_then(|m| m.get(id)).cloned();
        let effective_model = project_model.clone().or_else(|| global_model.clone());
        let enabled = enabled_builtins.is_none_or(|list| list.iter().any(|x| x == id));
        roles.push(SubagentRole {
            id: id.to_owned(),
            name: name.to_owned(),
            description: desc.to_owned(),
            builtin: true,
            enabled,
            read_only,
            system: Some(desc.to_owned()),
            steps: Some(25),
            permissions: perms,
            global_model,
            project_model,
            effective_model,
            configured_model: None,
            target: targets.and_then(|t| t.get(id)).cloned(),
        });
    }

    // Discover project-local and global custom agents in `.pigu/agents/*.md`, `.opencode/agents/*.md`,
    // `~/.config/pigu/agents/*.md`, and `~/.config/opencode/agents/*.md`.
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if !directory.is_empty() {
        let base = Path::new(directory);
        candidate_dirs.push(base.join(".pigu").join("agents"));
        candidate_dirs.push(base.join(".opencode").join("agents"));
    }
    candidate_dirs.push(config_dir.join("agents"));
    candidate_dirs.push(home_dir.join(".config").join("opencode").join("agents"));

    for agents_dir in candidate_dirs {
        let Ok(entries) = std::fs::read_dir(&agents_dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if roles.iter().any(|r| r.id == stem) {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            let display_name =
                extract_frontmatter_field(&content, "name").unwrap_or_else(|| stem.to_owned());
            let desc = extract_frontmatter_field(&content, "description")
                .unwrap_or_else(|| format!("Custom agent `{stem}`"));
            let read_only = extract_frontmatter_field(&content, "readOnly")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"));
            let global_model = store.global.get(stem).cloned();
            let project_model = project_models.and_then(|m| m.get(stem)).cloned();
            let effective_model = project_model.clone().or_else(|| global_model.clone());
            let enabled = !disabled_custom.is_some_and(|list| list.iter().any(|x| x == stem));
            let body = strip_frontmatter(&content);
            roles.push(SubagentRole {
                id: stem.to_owned(),
                name: display_name,
                description: desc,
                builtin: false,
                enabled,
                read_only,
                system: (!body.is_empty()).then_some(body),
                steps: Some(30),
                permissions: if read_only {
                    vec![
                        PermissionRule {
                            action: "write".to_owned(),
                            pattern: "*".to_owned(),
                            decision: PermissionDecision::Deny,
                        },
                        PermissionRule {
                            action: "edit".to_owned(),
                            pattern: "*".to_owned(),
                            decision: PermissionDecision::Deny,
                        },
                        PermissionRule {
                            action: "shell".to_owned(),
                            pattern: "*".to_owned(),
                            decision: PermissionDecision::Deny,
                        },
                    ]
                } else {
                    Vec::new()
                },
                global_model,
                project_model,
                effective_model,
                configured_model: None,
                target: targets.and_then(|t| t.get(stem)).cloned(),
            });
        }
    }

    roles
}

fn sanitize_subagent_id(raw: &str) -> SwarmResult<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let mut slug = String::with_capacity(trimmed.len());
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            slug.push(ch);
            prev_dash = false;
        } else if (ch == '-' || ch.is_whitespace() || ch == '/') && !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let cleaned = slug.trim_matches('-').to_owned();
    if cleaned.is_empty() || cleaned.len() > 48 {
        return Err(SwarmError::InvalidInput(format!(
            "invalid subagent role id `{raw}` (use 1-48 ASCII letters, digits, hyphens, or underscores)"
        )));
    }
    Ok(cleaned)
}

fn yaml_quote(raw: &str) -> String {
    let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn extract_frontmatter_field(md: &str, key: &str) -> Option<String> {
    let rest = md
        .strip_prefix("---\n")
        .or_else(|| md.strip_prefix("---\r\n"))?;
    let (fm, _) = rest.split_once("\n---")?;
    for line in fm.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case(key)
        {
            let cleaned = v.trim().trim_matches('"').trim_matches('\'');
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn strip_frontmatter(md: &str) -> String {
    let Some(rest) = md
        .strip_prefix("---\n")
        .or_else(|| md.strip_prefix("---\r\n"))
    else {
        return md.trim().to_owned();
    };
    if let Some((_, tail)) = rest.split_once("\n---") {
        let after = tail
            .strip_prefix("\r\n")
            .or_else(|| tail.strip_prefix('\n'))
            .unwrap_or(tail);
        return after.trim().to_owned();
    }
    md.trim().to_owned()
}

/// Built-in `subagent` tool registered into `ToolRegistry`.
struct SubagentTool {
    manager: SubagentManager,
}

#[async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &'static str {
        "subagent"
    }

    fn description(&self) -> &'static str {
        "Spawn a specialized SubAgent in a child session (locally or on its configured SSH remote host). Supports foreground (default) and background=true execution, plus follow-ups via `sessionID`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent": { "type": "string", "description": "SubAgent role ID (e.g. `explore`, `general`, or any custom/ad-hoc role name)" },
                "description": { "type": "string", "description": "Short 3-5 word label for the delegated task" },
                "prompt": { "type": "string", "description": "Complete task prompt for the SubAgent" },
                "system": { "type": "string", "description": "Optional ad-hoc role instructions / system prompt for this SubAgent" },
                "model": { "type": "string", "description": "Optional `providerID/modelID` override (e.g. `local/codex/gpt-5.4` or `pigutoken/claude-sonnet-4-6`)" },
                "server": { "type": "string", "description": "Optional remote SSH server name or key to run this SubAgent remotely" },
                "targetDirectory": { "type": "string", "description": "Optional remote working directory when `server` is specified" },
                "sessionID": { "type": "string", "description": "Optional existing SubAgent sessionID to continue" },
                "background": { "type": "boolean", "description": "Run asynchronously and report back automatically" }
            },
            "required": ["agent", "description", "prompt"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let agent = input
            .get("agent")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidInput("missing `agent`".to_owned()))?;
        let description = input
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidInput("missing `description`".to_owned()))?;
        let prompt = input
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidInput("missing `prompt`".to_owned()))?;
        let opt_str = |key: &str| {
            input
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let system = opt_str("system");
        let model = opt_str("model");
        let server = opt_str("server");
        let target_dir = opt_str("targetDirectory");
        let session_id = opt_str("sessionID");
        let background = input
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let dir = ctx.cwd.display().to_string();
        let res = self
            .manager
            .run_subagent_with_options(
                &ctx.session_id,
                &dir,
                agent,
                description,
                prompt,
                model,
                session_id,
                background,
                system,
                server,
                target_dir,
            )
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let text = res
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(ToolOutput::text_with_meta(text, res))
    }
}

/// Built-in `subagent_create` tool allowing natural-language creation & persistence of custom `SubAgent` roles.
struct SubagentCreateTool {
    manager: SubagentManager,
}

#[async_trait]
impl Tool for SubagentCreateTool {
    fn name(&self) -> &'static str {
        "subagent_create"
    }

    fn description(&self) -> &'static str {
        "Create and persist a reusable custom SubAgent role (stored in `.pigu/agents/<id>.md` or globally in `~/.config/pigu/agents/<id>.md`), with optional default model and remote SSH target. Immediately visible in Pigu's SubAgent panel and callable via `subagent`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Role slug ID (e.g. `security-reviewer`, `ui-tester`, `rust-auditor`)" },
                "name": { "type": "string", "description": "Optional human-readable display name" },
                "description": { "type": "string", "description": "Short summary of when this SubAgent should be used" },
                "system": { "type": "string", "description": "Detailed role instructions / system prompt for this SubAgent" },
                "model": { "type": "string", "description": "Optional default `providerID/modelID` (e.g. `local/codex/gpt-5.4`, `local/claude/claude-sonnet-4-6`, `pigutoken/claude-sonnet-4-6`)" },
                "readOnly": { "type": "boolean", "description": "Restrict this SubAgent to read-only inspection (no write/edit/shell)" },
                "scope": { "type": "string", "enum": ["project", "global"], "description": "Save to current project (default) or global user config" },
                "server": { "type": "string", "description": "Optional remote SSH server name or key for remote execution" },
                "targetDirectory": { "type": "string", "description": "Optional remote directory when `server` is specified" }
            },
            "required": ["id", "description", "system"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let id = input
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidInput("missing `id`".to_owned()))?;
        let opt_str = |key: &str| {
            input
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let name = opt_str("name");
        let description = input
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let system = input
            .get("system")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let model = opt_str("model");
        let read_only = input
            .get("readOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let scope = match opt_str("scope") {
            Some("global") => SubagentScope::Global,
            _ => SubagentScope::Project,
        };
        let server = opt_str("server");
        let target_dir = opt_str("targetDirectory");

        let dir = ctx.cwd.display().to_string();
        let res = self
            .manager
            .create_role(
                &dir,
                id,
                name,
                description,
                system,
                model,
                read_only,
                scope,
                server,
                target_dir,
            )
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let text = serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".to_owned());
        Ok(ToolOutput::text_with_meta(
            format!("Created SubAgent role:\n{text}"),
            res,
        ))
    }
}

/// Built-in `subagent_list` tool returning configured `SubAgent` roles, connected SSH remotes, and active runs.
struct SubagentListTool {
    manager: SubagentManager,
}

#[async_trait]
impl Tool for SubagentListTool {
    fn name(&self) -> &'static str {
        "subagent_list"
    }

    fn description(&self) -> &'static str {
        "List all available Pigu SubAgent roles (built-in and custom), their configured models and remote SSH targets, connected SSH servers, and runs in this session."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn execute(&self, _input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let dir = ctx.cwd.display().to_string();
        let snap = self.manager.snapshot(&SubagentSnapshotInput {
            directory: Some(dir),
            session_id: Some(ctx.session_id.clone()),
        });
        let remotes = self.manager.inner.remotes.list();
        let payload = json!({
            "directory": snap.directory,
            "roles": snap.roles,
            "runs": snap.runs,
            "remotes": remotes.iter().map(|r| json!({ "key": r.key, "name": r.name })).collect::<Vec<_>>(),
        });
        let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned());
        Ok(ToolOutput::text_with_meta(text, payload))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use pigu_core::SessionEngineConfig;
    use pigu_db::{OpenOptions, PiguDb};
    use pigu_providers::ProviderRegistry;
    use pigu_tools::McpManager;

    use super::*;

    #[test]
    fn create_role_persists_markdown_and_model_override_and_appears_in_snapshot() {
        let dir = tempfile::TempDir::new().unwrap();
        let workspace = dir.path().join("project");
        let cfg = dir.path().join("cfg");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&cfg).unwrap();

        let db = PiguDb::open(&OpenOptions::fresh(dir.path().join("pigu.db"))).unwrap();
        let engine = SessionEngine::new(
            SessionEngineConfig {
                default_directory: workspace.clone(),
                home_dir: dir.path().to_path_buf(),
                config_dir: cfg.clone(),
                memory_data_dir: dir.path().join("mem"),
                auto_approve_permissions: true,
                ..SessionEngineConfig::default()
            },
            db,
            ProviderRegistry::empty(),
            McpManager::new(),
        );
        let mgr = SubagentManager::new(
            engine,
            RemoteServerRegistry::new(),
            cfg,
            dir.path().to_path_buf(),
        );

        let created = mgr
            .create_role(
                &workspace.display().to_string(),
                "Security Reviewer",
                Some("Security Reviewer"),
                "Audits auth and crypto boundaries",
                "You are a strict security auditor.",
                Some("local/codex/gpt-5.4"),
                true,
                SubagentScope::Project,
                None,
                None,
            )
            .unwrap();
        assert_eq!(created["id"], "security-reviewer");
        assert!(
            workspace
                .join(".pigu/agents/security-reviewer.md")
                .is_file()
        );

        let snap = mgr.snapshot(&SubagentSnapshotInput {
            directory: Some(workspace.display().to_string()),
            session_id: None,
        });
        let role = snap
            .roles
            .iter()
            .find(|r| r.id == "security-reviewer")
            .expect("created role should appear in snapshot");
        assert_eq!(role.name, "Security Reviewer");
        assert!(role.read_only);
        assert_eq!(role.effective_model.as_deref(), Some("local/codex/gpt-5.4"));
        assert_eq!(mgr.tools().len(), 3);

        // Verify disabling built-in roles persists cleanly (including disabling both).
        let after_disable_explore = mgr
            .set_enabled(&SubagentSetEnabledInput {
                directory: Some(workspace.display().to_string()),
                agent_id: "explore".to_owned(),
                enabled: false,
            })
            .unwrap();
        assert!(
            !after_disable_explore
                .roles
                .iter()
                .find(|r| r.id == "explore")
                .unwrap()
                .enabled
        );
        assert!(
            after_disable_explore
                .roles
                .iter()
                .find(|r| r.id == "general")
                .unwrap()
                .enabled
        );
        let after_disable_both = mgr
            .set_enabled(&SubagentSetEnabledInput {
                directory: Some(workspace.display().to_string()),
                agent_id: "general".to_owned(),
                enabled: false,
            })
            .unwrap();
        assert!(
            !after_disable_both
                .roles
                .iter()
                .find(|r| r.id == "general")
                .unwrap()
                .enabled
        );
    }
}
