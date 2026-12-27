//! Built-in and dynamically registered Pigu agent definitions (`pigu`, `build`, `plan`, `explore`, plus SDK custom agents).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use pigu_schema::permission::{PermissionDecision, PermissionRule};
use pigu_schema::provider::{AgentInfo, AgentMode};
use pigu_schema::sdk::AgentUpsertInput;

use crate::error::{CoreError, CoreResult};

/// Thread-safe registry of built-in and dynamically registered custom agents selectable per session.
#[derive(Debug, Clone)]
pub struct AgentRegistry {
    agents: Arc<RwLock<BTreeMap<String, AgentInfo>>>,
    default_agent_id: String,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl AgentRegistry {
    /// Constructs the standard built-in Pigu agent catalog.
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut agents = BTreeMap::new();

        let pigu_agent = AgentInfo {
            id: "pigu".to_owned(),
            name: "Pigu".to_owned(),
            description: Some(
                "Default full-capability coding and engineering agent with file, search, shell, memory, VS Code, and MCP tools."
                    .to_owned(),
            ),
            mode: AgentMode::Primary,
            native: true,
            hidden: false,
            prompt: Some(
                "You are Pigu, an engineering-grade coding assistant. Inspect code thoroughly before editing, make minimal clean changes, verify with tests, and communicate concisely."
                    .to_owned(),
            ),
            model: None,
            temperature: None,
            steps: Some(40),
            permissions: vec![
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
                PermissionRule {
                    action: "shell".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Ask,
                },
                PermissionRule {
                    action: "webfetch".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Allow,
                },
                PermissionRule {
                    action: "mcp".to_owned(),
                    pattern: "*".to_owned(),
                    decision: PermissionDecision::Ask,
                },
            ],
            options: BTreeMap::new(),
        };

        let build_agent = AgentInfo {
            id: "build".to_owned(),
            name: "Build".to_owned(),
            description: Some("Autonomous build & implementation agent.".to_owned()),
            mode: AgentMode::Primary,
            native: true,
            hidden: false,
            prompt: pigu_agent.prompt.clone(),
            model: None,
            temperature: None,
            steps: Some(50),
            permissions: pigu_agent.permissions.clone(),
            options: BTreeMap::new(),
        };

        let plan_agent = AgentInfo {
            id: "plan".to_owned(),
            name: "Plan".to_owned(),
            description: Some(
                "Read-only architecture and planning agent; denies mutating edits and shell execution."
                    .to_owned(),
            ),
            mode: AgentMode::Primary,
            native: true,
            hidden: false,
            prompt: Some(
                "You are Pigu in Plan mode. Analyze the codebase, identify constraints, and produce a clear implementation plan without modifying files."
                    .to_owned(),
            ),
            model: None,
            temperature: None,
            steps: Some(25),
            permissions: vec![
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
                    decision: PermissionDecision::Ask,
                },
            ],
            options: BTreeMap::new(),
        };

        let explore_agent = AgentInfo {
            id: "explore".to_owned(),
            name: "Explore".to_owned(),
            description: Some("Fast read-only repository exploration subagent.".to_owned()),
            mode: AgentMode::Subagent,
            native: true,
            hidden: false,
            prompt: Some(
                "You are a fast read-only codebase researcher. Locate relevant files, symbols, and call flows cleanly."
                    .to_owned(),
            ),
            model: None,
            temperature: None,
            steps: Some(20),
            permissions: vec![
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
            options: BTreeMap::new(),
        };

        for agent in [pigu_agent, build_agent, plan_agent, explore_agent] {
            agents.insert(agent.id.clone(), agent);
        }

        Self {
            agents: Arc::new(RwLock::new(agents)),
            default_agent_id: "pigu".to_owned(),
        }
    }

    /// Lists all registered agents (built-in and dynamic SDK agents).
    #[must_use]
    pub fn list(&self) -> Vec<AgentInfo> {
        self.agents
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Looks up one agent by ID.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<AgentInfo> {
        self.agents
            .read()
            .ok()
            .and_then(|guard| guard.get(id).cloned())
    }

    /// Registers or updates a custom (non-native) agent at runtime.
    ///
    /// Rejects invalid IDs and prevents overwriting built-in native agents (`pigu`, `build`, `plan`, `explore`).
    pub fn register(&self, input: AgentUpsertInput) -> CoreResult<AgentInfo> {
        let id = input.id.trim().to_owned();
        validate_agent_id(&id)?;
        let name = input.name.trim().to_owned();
        if name.is_empty() {
            return Err(CoreError::InvalidRequest(
                "agent `name` must not be empty".to_owned(),
            ));
        }

        let mut normalized = input;
        normalized.id.clone_from(&id);
        normalized.name = name;
        let info = normalized.into_agent_info();

        let mut guard = self
            .agents
            .write()
            .map_err(|_| CoreError::InvalidRequest("agent registry lock poisoned".to_owned()))?;
        if guard.get(&id).is_some_and(|existing| existing.native) {
            return Err(CoreError::Conflict {
                resource: id.clone(),
                message: format!("cannot overwrite built-in native agent `{id}`"),
            });
        }
        guard.insert(id, info.clone());
        Ok(info)
    }

    /// Removes a dynamically registered custom agent by ID.
    ///
    /// Rejects deleting built-in native agents.
    pub fn remove(&self, id: &str) -> CoreResult<()> {
        let mut guard = self
            .agents
            .write()
            .map_err(|_| CoreError::InvalidRequest("agent registry lock poisoned".to_owned()))?;
        let Some(existing) = guard.get(id) else {
            return Err(CoreError::AgentNotFound(id.to_owned()));
        };
        if existing.native {
            return Err(CoreError::Conflict {
                resource: id.to_owned(),
                message: format!("cannot delete built-in native agent `{id}`"),
            });
        }
        guard.remove(id);
        Ok(())
    }

    /// Returns the default primary agent (`pigu`).
    #[must_use]
    pub fn default_agent(&self) -> AgentInfo {
        self.get(&self.default_agent_id)
            .unwrap_or_else(|| AgentInfo {
                id: "pigu".to_owned(),
                name: "Pigu".to_owned(),
                description: None,
                mode: AgentMode::Primary,
                native: true,
                hidden: false,
                prompt: None,
                model: None,
                temperature: None,
                steps: Some(40),
                permissions: Vec::new(),
                options: BTreeMap::new(),
            })
    }
}

fn validate_agent_id(id: &str) -> CoreResult<()> {
    if id.is_empty() || id.len() > 64 {
        return Err(CoreError::InvalidRequest(
            "agent `id` must be 1..=64 characters".to_owned(),
        ));
    }
    let valid = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid || !id.as_bytes()[0].is_ascii_alphanumeric() {
        return Err(CoreError::InvalidRequest(format!(
            "invalid agent id `{id}`: must start with ASCII alphanumeric and contain only [a-zA-Z0-9._-]"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn registers_updates_and_removes_custom_agents_while_protecting_builtins() {
        let registry = AgentRegistry::with_builtins();
        let clone = registry.clone();

        let created = registry
            .register(AgentUpsertInput {
                id: "ops-ai".into(),
                name: "SRE Assistant".into(),
                description: Some("Handles alerts".into()),
                mode: AgentMode::Primary,
                hidden: false,
                prompt: Some("Inspect metrics first.".into()),
                model: None,
                temperature: Some(0.2),
                steps: Some(15),
                permissions: Vec::new(),
                options: BTreeMap::new(),
            })
            .unwrap();
        assert_eq!(created.id, "ops-ai");
        assert!(!created.native);
        // Shared state visible through clones (e.g. PermissionBroker).
        assert_eq!(
            clone.get("ops-ai").and_then(|a| a.prompt),
            Some("Inspect metrics first.".into())
        );

        // Built-ins cannot be overwritten or deleted.
        let overwrite_err = registry
            .register(AgentUpsertInput {
                id: "pigu".into(),
                name: "Hijack".into(),
                description: None,
                mode: AgentMode::Primary,
                hidden: false,
                prompt: None,
                model: None,
                temperature: None,
                steps: None,
                permissions: Vec::new(),
                options: BTreeMap::new(),
            })
            .unwrap_err();
        assert!(matches!(overwrite_err, CoreError::Conflict { .. }));
        assert!(matches!(
            registry.remove("pigu"),
            Err(CoreError::Conflict { .. })
        ));

        registry.remove("ops-ai").unwrap();
        assert!(clone.get("ops-ai").is_none());
    }
}
