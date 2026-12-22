//! Built-in Pigu agent definitions (`pigu`, `build`, `plan`, `explore`).

use std::collections::BTreeMap;

use pigu_schema::permission::{PermissionDecision, PermissionRule};
use pigu_schema::provider::{AgentInfo, AgentMode};

/// Registry of built-in and custom agents selectable per session.
#[derive(Debug, Clone)]
pub struct AgentRegistry {
    agents: BTreeMap<String, AgentInfo>,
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
            agents,
            default_agent_id: "pigu".to_owned(),
        }
    }

    /// Lists all registered agents.
    #[must_use]
    pub fn list(&self) -> Vec<AgentInfo> {
        self.agents.values().cloned().collect()
    }

    /// Looks up one agent by ID.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<AgentInfo> {
        self.agents.get(id).cloned()
    }

    /// Returns the default primary agent (`pigu`).
    #[must_use]
    pub fn default_agent(&self) -> AgentInfo {
        self.agents
            .get(&self.default_agent_id)
            .cloned()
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
