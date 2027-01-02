//! Core `Tool` trait, execution context, permission/form callback hooks, and session todo store.

use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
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

/// Type-safe zero-copy container for host-supplied per-turn context objects
/// (for example caller identity, tenant/org scope, or runtime mode) forwarded to tools
/// and context injectors without coupling the kernel to host domain types.
#[derive(Default)]
pub struct ToolExtensions {
    map: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl ToolExtensions {
    /// Creates an empty [`ToolExtensions`] map.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a typed value, returning the previous value of the same type if present.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) -> Option<T> {
        self.map
            .insert(TypeId::of::<T>(), Box::new(value))
            .and_then(|prev| prev.downcast::<T>().ok().map(|b| *b))
    }

    /// Builder-style insertion for chaining extensions ergonomically.
    #[must_use]
    pub fn with<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        let _ = self.insert(value);
        self
    }

    /// Returns a shared reference to the stored value of type `T`, if present.
    #[must_use]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.map
            .get(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast_ref::<T>())
    }

    /// Returns `true` if a value of type `T` is present.
    #[must_use]
    pub fn contains<T: Send + Sync + 'static>(&self) -> bool {
        self.map.contains_key(&TypeId::of::<T>())
    }

    /// Returns the number of stored extension entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Returns `true` when no extension entries are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl fmt::Debug for ToolExtensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolExtensions")
            .field("len", &self.map.len())
            .finish()
    }
}

/// Outcome returned by one tool invocation.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    /// Non-empty content blocks visible to the LLM.
    pub content: Vec<ToolOutputContent>,
    /// Optional structured UI metadata.
    pub metadata: Option<Value>,
    /// When `true`, instructs the session engine to persist this tool result, end the current turn
    /// immediately without calling the LLM again, and release the turn lock (stateless
    /// human-in-the-loop suspension such as dry-run confirmation cards).
    pub suspend_turn: bool,
}

impl ToolOutput {
    /// Creates a plain-text tool output.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolOutputContent::Text { text: text.into() }],
            metadata: None,
            suspend_turn: false,
        }
    }

    /// Creates a plain-text tool output with extra UI metadata.
    #[must_use]
    pub fn text_with_meta(text: impl Into<String>, metadata: Value) -> Self {
        Self {
            content: vec![ToolOutputContent::Text { text: text.into() }],
            metadata: Some(metadata),
            suspend_turn: false,
        }
    }

    /// Marks whether this tool result should suspend the turn immediately after settling.
    #[must_use]
    pub const fn with_suspend_turn(mut self, suspend_turn: bool) -> Self {
        self.suspend_turn = suspend_turn;
        self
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
    /// Session-level metadata (`SessionInfo.metadata`), when available.
    pub session_metadata: Option<Value>,
    /// Turn-level metadata (`SessionPromptInput.metadata`), when available.
    pub turn_metadata: Option<Value>,
    /// Type-safe host extensions attached to this turn (zero-copy shared via `Arc`).
    pub extensions: Arc<ToolExtensions>,
    /// Cancellation token for aborting long-running tools.
    pub cancel: CancellationToken,
}

impl ToolContext {
    /// Looks up a strongly-typed host extension value attached to this turn.
    #[must_use]
    pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn tool_extensions_stores_and_retrieves_multiple_types_safely() {
        #[derive(Debug, PartialEq, Eq)]
        struct UserId(u64);
        #[derive(Debug, PartialEq, Eq)]
        struct Tenant(&'static str);

        let mut ext = ToolExtensions::new().with(UserId(42)).with(Tenant("bfgd"));
        assert_eq!(ext.len(), 2);
        assert!(!ext.is_empty());
        assert!(ext.contains::<UserId>());
        assert_eq!(ext.get::<UserId>(), Some(&UserId(42)));
        assert_eq!(ext.get::<Tenant>(), Some(&Tenant("bfgd")));
        assert_eq!(ext.get::<String>(), None);

        let prev = ext.insert(UserId(99));
        assert_eq!(prev, Some(UserId(42)));
        assert_eq!(ext.get::<UserId>(), Some(&UserId(99)));
        assert!(format!("{ext:?}").contains("ToolExtensions"));
    }

    #[test]
    fn tool_output_suspend_turn_defaults_false_and_toggles() {
        let normal = ToolOutput::text("hi");
        assert!(!normal.suspend_turn);
        let suspended = ToolOutput::text_with_meta("confirm", serde_json::json!({"ok": true}))
            .with_suspend_turn(true);
        assert!(suspended.suspend_turn);
    }
}
