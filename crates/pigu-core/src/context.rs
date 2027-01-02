//! Dynamic per-step system context injection hook for embedded server hosts.

use async_trait::async_trait;
use pigu_schema::session::SessionInfo;
use pigu_tools::ToolExtensions;
use serde_json::Value;

use crate::error::CoreResult;

/// Read-only request passed to [`ContextInjector::inject`] before each LLM step.
pub struct ContextInjectRequest<'a> {
    /// Current session state and metadata.
    pub session: &'a SessionInfo,
    /// Selected agent identifier for this step.
    pub agent_id: &'a str,
    /// Turn-level metadata attached to the active prompt (`SessionPromptInput.metadata`), if any.
    pub turn_metadata: Option<&'a Value>,
    /// Type-safe host extensions attached to the active turn (e.g. caller identity/scope/mode).
    pub extensions: &'a ToolExtensions,
}

/// Async hook allowing embedded hosts to inject dynamic system prompt blocks before each LLM step
/// (for example live database skills, memories, tenant policies, or runtime-mode instructions)
/// without scanning local container disks.
#[async_trait]
pub trait ContextInjector: Send + Sync {
    /// Returns zero or more additional system prompt blocks appended for this step.
    async fn inject(&self, req: &ContextInjectRequest<'_>) -> CoreResult<Vec<String>>;
}
