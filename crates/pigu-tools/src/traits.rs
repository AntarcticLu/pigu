//! Core `Tool` trait, execution context, permission/form callback hooks, and session todo store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use pigu_providers::ToolDefinition;
use pigu_pty::memory::MemoryStore;
use pigu_pty::skill::SkillDiscoveryConfig;
use pigu_schema::form::FormField;
use pigu_schema::session::ToolOutputContent;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::{ToolError, ToolResult};

/// Outcome returned by one tool invocation.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    /// Non-empty content blocks visible to the LLM.
    pub content: Vec<ToolOutputContent>,
    /// Optional structured UI metadata.
    pub metadata: Option<Value>,
}

impl ToolOutput {
    /// Creates a plain-text tool output.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolOutputContent::Text { text: text.into() }],
            metadata: None,
        }
    }

    /// Creates a plain-text tool output with extra UI metadata.
    #[must_use]
    pub fn text_with_meta(text: impl Into<String>, metadata: Value) -> Self {
        Self {
            content: vec![ToolOutputContent::Text { text: text.into() }],
            metadata: Some(metadata),
        }
    }

    /// Concatenates all text content blocks for feeding back into LLM tool-result messages.
    #[must_use]
    pub fn as_combined_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|c| match c {
                ToolOutputContent::Text { text } => Some(text.as_str()),
                ToolOutputContent::File { .. } | ToolOutputContent::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Request passed to [`PermissionChecker::authorize`].
#[derive(Debug, Clone)]
pub struct PermissionCheckRequest {
    /// Owning session ID.
    pub session_id: String,
    /// Owning project ID.
    pub project_id: String,
    /// Action category (`"shell"`, `"edit"`, `"write"`, `"webfetch"`, `"mcp"`).
    pub action: String,
    /// Concrete target resources being accessed.
    pub resources: Vec<String>,
    /// Patterns saved if user chooses `"always"`.
    pub save_patterns: Vec<String>,
    /// Optional UI display metadata.
    pub metadata: Option<Value>,
}

/// Async permission hook injected by `pigu-core` into [`ToolContext`].
#[async_trait]
pub trait PermissionChecker: Send + Sync {
    /// Authorizes the requested action or returns [`ToolError::PermissionDenied`].
    async fn authorize(
        &self,
        request: PermissionCheckRequest,
        cancel: CancellationToken,
    ) -> ToolResult<()>;
}

/// Async interactive form/question hook injected by `pigu-core` into [`ToolContext`].
#[async_trait]
pub trait FormPrompter: Send + Sync {
    /// Displays an interactive form to the user and awaits their submitted answers JSON.
    async fn prompt(
        &self,
        session_id: &str,
        title: Option<String>,
        description: Option<String>,
        fields: Vec<FormField>,
        cancel: CancellationToken,
    ) -> ToolResult<Value>;
}

/// One task item tracked by the built-in `todo` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    /// Stable task identifier.
    pub id: String,
    /// Task description.
    pub content: String,
    /// Status (`"pending"`, `"in_progress"`, `"completed"`, `"cancelled"`).
    pub status: String,
    /// Optional priority (`"low"`, `"medium"`, `"high"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
}

/// Thread-safe per-session todo checklist store.
#[derive(Clone, Default)]
pub struct TodoStore {
    inner: Arc<RwLock<BTreeMap<String, Vec<TodoItem>>>>,
}

impl TodoStore {
    /// Creates an empty todo store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the current checklist for `session_id`.
    #[must_use]
    pub fn list(&self, session_id: &str) -> Vec<TodoItem> {
        self.inner
            .read()
            .ok()
            .and_then(|map| map.get(session_id).cloned())
            .unwrap_or_default()
    }

    /// Replaces the checklist for `session_id`.
    pub fn replace(&self, session_id: &str, items: Vec<TodoItem>) {
        if let Ok(mut map) = self.inner.write() {
            map.insert(session_id.to_owned(), items);
        }
    }
}

/// Per-invocation runtime context supplied to every [`Tool::execute`] call.
#[derive(Clone)]
pub struct ToolContext {
    /// Owning session ID.
    pub session_id: String,
    /// Owning project ID.
    pub project_id: String,
    /// Canonical working directory for this session.
    pub cwd: PathBuf,
    /// True for top-level user sessions; false for delegated `SubAgent`/Team child sessions.
    pub is_top_level_session: bool,
    /// User home directory.
    pub home_dir: PathBuf,
    /// Visual Markdown memory store.
    pub memory: MemoryStore,
    /// Skill discovery roots configuration.
    pub skill_config: SkillDiscoveryConfig,
    /// Shared per-session todo store.
    pub todos: TodoStore,
    /// Shared HTTP client for web/bridge/MCP tools.
    pub http_client: reqwest::Client,
    /// Optional permission checker hook.
    pub permission_checker: Option<Arc<dyn PermissionChecker>>,
    /// Optional interactive form prompter hook.
    pub form_prompter: Option<Arc<dyn FormPrompter>>,
    /// Cancellation token for aborting long-running tools.
    pub cancel: CancellationToken,
}

impl ToolContext {
    /// Checks permission if a [`PermissionChecker`] is installed on this context.
    pub async fn require_permission(
        &self,
        action: impl Into<String>,
        resources: Vec<String>,
        save_patterns: Vec<String>,
        metadata: Option<Value>,
    ) -> ToolResult<()> {
        let Some(checker) = &self.permission_checker else {
            return Ok(());
        };
        checker
            .authorize(
                PermissionCheckRequest {
                    session_id: self.session_id.clone(),
                    project_id: self.project_id.clone(),
                    action: action.into(),
                    resources,
                    save_patterns,
                    metadata,
                },
                self.cancel.clone(),
            )
            .await
    }

    /// Resolves a workspace-relative or absolute path against `self.cwd`.
    #[must_use]
    pub fn resolve_path(&self, raw: &str) -> PathBuf {
        let candidate = Path::new(raw);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.cwd.join(candidate)
        }
    }
}

/// Executable tool interface implemented by built-in tools, VS Code bridge tools, and MCP proxies.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Unique tool name advertised to the model.
    fn name(&self) -> &str;
    /// Human-readable tool description.
    fn description(&self) -> &str;
    /// JSON Schema for tool input arguments.
    fn parameters_schema(&self) -> Value;
    /// Converts this tool's metadata into a [`ToolDefinition`] for LLM requests.
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: self.description().to_owned(),
            parameters: self.parameters_schema(),
        }
    }
    /// Executes the tool with parsed JSON `input` under `ctx`.
    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput>;
}

/// Helper extracting a required non-empty string field from tool JSON input.
pub fn req_str<'a>(input: &'a Value, field: &str) -> ToolResult<&'a str> {
    input
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidInput(format!("missing or empty `{field}`")))
}

/// Helper extracting an optional string field from tool JSON input.
#[must_use]
pub fn opt_str<'a>(input: &'a Value, field: &str) -> Option<&'a str> {
    input
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}
