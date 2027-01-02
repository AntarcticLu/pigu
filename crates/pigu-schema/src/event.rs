//! Real-time Server-Sent Events (SSE) envelope and canonical event type constants.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::LocationRef;

/// Wire-compatible SSE event frame published over `GET /api/event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerEvent {
    /// Monotonic or unique event identifier (`evt_...`).
    pub id: String,
    /// Dotted event type discriminator (e.g. `"server.connected"`, `"session.text.delta"`).
    #[serde(rename = "type")]
    pub event_type: String,
    /// Optional event creation timestamp (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    /// Optional location scope associated with the event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<LocationRef>,
    /// Optional structured event metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Typed event payload serialized as JSON.
    pub data: Value,
}

/// Canonical event type string constants shared across `pigu-core` and `pigu-server`.
pub mod event_types {
    /// Initial handshake event emitted immediately when an SSE subscriber connects.
    pub const SERVER_CONNECTED: &str = "server.connected";
    /// Emitted when a new session is created.
    pub const SESSION_CREATED: &str = "session.created";
    /// Emitted when a session title changes.
    pub const SESSION_RENAMED: &str = "session.renamed";
    /// Emitted when session metadata changes.
    pub const SESSION_METADATA_UPDATED: &str = "session.metadata.updated";
    /// Emitted when session permissions change.
    pub const SESSION_PERMISSIONS: &str = "session.permissions";
    /// Emitted when a session agent switches.
    pub const SESSION_AGENT_SELECTED: &str = "session.agent.selected";
    /// Emitted when a session model switches.
    pub const SESSION_MODEL_SELECTED: &str = "session.model.selected";
    /// Emitted when a session is archived.
    pub const SESSION_ARCHIVED: &str = "session.archived";
    /// Emitted when a session is unarchived.
    pub const SESSION_UNARCHIVED: &str = "session.unarchived";
    /// Emitted when a session is marked viewed.
    pub const SESSION_VIEWED: &str = "session.viewed";
    /// Emitted when a session is deleted.
    pub const SESSION_DELETED: &str = "session.deleted";
    /// Emitted when a session is forked from a parent session.
    pub const SESSION_FORKED: &str = "session.forked";
    /// Emitted when a session moves to a different workspace directory.
    pub const SESSION_MOVED: &str = "session.moved";
    /// Emitted when a direct session shell command starts executing.
    pub const SESSION_SHELL_STARTED: &str = "session.shell.started";
    /// Emitted when a direct session shell command completes.
    pub const SESSION_SHELL_ENDED: &str = "session.shell.ended";
    /// Emitted when a reversible rollback boundary is staged on a session.
    pub const SESSION_REVERT_STAGED: &str = "session.revert.staged";
    /// Emitted when a staged session revert is cleared (redo).
    pub const SESSION_REVERT_CLEARED: &str = "session.revert.cleared";
    /// Emitted when a staged session revert is permanently committed.
    pub const SESSION_REVERT_COMMITTED: &str = "session.revert.committed";
    /// Emitted when an inbox item is durably enqueued.
    pub const SESSION_INBOX_ENQUEUED: &str = "session.inbox.enqueued";
    /// Emitted when an inbox item is atomically delivered into session messages.
    pub const SESSION_INBOX_DELIVERED: &str = "session.inbox.delivered";
    /// Emitted when a pending inbox item is cancelled.
    pub const SESSION_INBOX_CANCELLED: &str = "session.inbox.cancelled";
    /// Emitted when a pending inbox item delivery mode changes (`steer` <-> `queue`).
    pub const SESSION_INBOX_DELIVERY_CHANGED: &str = "session.inbox.delivery.changed";
    /// Emitted when session execution starts draining.
    pub const SESSION_EXECUTION_STARTED: &str = "session.execution.started";
    /// Emitted when session execution completes successfully.
    pub const SESSION_EXECUTION_SUCCEEDED: &str = "session.execution.succeeded";
    /// Emitted when session execution fails.
    pub const SESSION_EXECUTION_FAILED: &str = "session.execution.failed";
    /// Emitted when session execution is interrupted.
    pub const SESSION_EXECUTION_INTERRUPTED: &str = "session.execution.interrupted";
    /// Emitted when one explicit LLM step starts.
    pub const SESSION_STEP_STARTED: &str = "session.step.started";
    /// Emitted when the LLM response stream finishes before tool settlement.
    pub const SESSION_STEP_STREAMED: &str = "session.step.streamed";
    /// Emitted when one explicit LLM step completes.
    pub const SESSION_STEP_ENDED: &str = "session.step.ended";
    /// Emitted when one explicit LLM step fails.
    pub const SESSION_STEP_FAILED: &str = "session.step.failed";
    /// Emitted when a transient provider failure schedules a retry wait.
    pub const SESSION_RETRY_SCHEDULED: &str = "session.retry.scheduled";
    /// Emitted when a synthetic user-side continuation message is appended.
    pub const SESSION_SYNTHETIC: &str = "session.synthetic";
    /// Emitted when an assistant text block starts.
    pub const SESSION_TEXT_STARTED: &str = "session.text.started";
    /// Ephemeral assistant text delta chunk.
    pub const SESSION_TEXT_DELTA: &str = "session.text.delta";
    /// Emitted when an assistant text block finishes.
    pub const SESSION_TEXT_ENDED: &str = "session.text.ended";
    /// Emitted when an assistant reasoning block starts.
    pub const SESSION_REASONING_STARTED: &str = "session.reasoning.started";
    /// Ephemeral assistant reasoning delta chunk.
    pub const SESSION_REASONING_DELTA: &str = "session.reasoning.delta";
    /// Emitted when an assistant reasoning block finishes.
    pub const SESSION_REASONING_ENDED: &str = "session.reasoning.ended";
    /// Emitted when tool input streaming starts.
    pub const SESSION_TOOL_INPUT_STARTED: &str = "session.tool.input.started";
    /// Emitted when a tool call begins execution.
    pub const SESSION_TOOL_CALLED: &str = "session.tool.called";
    /// Ephemeral progress update for a running tool.
    pub const SESSION_TOOL_PROGRESS: &str = "session.tool.progress";
    /// Emitted when a tool finishes successfully.
    pub const SESSION_TOOL_SUCCESS: &str = "session.tool.success";
    /// Emitted when a tool finishes with an error.
    pub const SESSION_TOOL_FAILED: &str = "session.tool.failed";
    /// Emitted when session usage totals update.
    pub const SESSION_USAGE_UPDATED: &str = "session.usage.updated";
    /// Emitted when context compaction starts.
    pub const SESSION_COMPACTION_STARTED: &str = "session.compaction.started";
    /// Ephemeral compaction summary delta.
    pub const SESSION_COMPACTION_DELTA: &str = "session.compaction.delta";
    /// Emitted when context compaction succeeds.
    pub const SESSION_COMPACTION_ENDED: &str = "session.compaction.ended";
    /// Emitted when context compaction fails.
    pub const SESSION_COMPACTION_FAILED: &str = "session.compaction.failed";
    /// Emitted when a permission approval is requested from the user.
    pub const PERMISSION_ASKED: &str = "permission.asked";
    /// Emitted when a pending permission request is answered.
    pub const PERMISSION_REPLIED: &str = "permission.replied";
    /// Emitted when an interactive form/question is created.
    pub const FORM_CREATED: &str = "form.created";
    /// Emitted when an interactive form/question is answered.
    pub const FORM_REPLIED: &str = "form.replied";
    /// Emitted when an interactive form/question is cancelled.
    pub const FORM_CANCELLED: &str = "form.cancelled";
    /// Emitted when MCP server registry/connection status changes (legacy Pigu event).
    pub const MCP_UPDATED: &str = "mcp.updated";
    /// Emitted when MCP server connection status changes (canonical `OpenCode` client event).
    pub const MCP_STATUS_CHANGED: &str = "mcp.status.changed";
    /// Emitted when MCP resources/templates change (canonical `OpenCode` client event).
    pub const MCP_RESOURCES_CHANGED: &str = "mcp.resources.changed";
    /// Emitted when a location reloads and shuts down prior services.
    pub const LOCATION_SHUTDOWN: &str = "location.shutdown";
    /// Emitted when project metadata changes.
    pub const PROJECT_UPDATED: &str = "project.updated";
    /// Emitted when a project's git worktrees are created, removed, or refreshed.
    pub const WORKTREE_UPDATED: &str = "worktree.updated";
    /// Emitted when a tracked background shell is created.
    pub const SHELL_CREATED: &str = "shell.created";
    /// Emitted when a tracked background shell exits.
    pub const SHELL_EXITED: &str = "shell.exited";
    /// Emitted when a tracked background shell is removed.
    pub const SHELL_DELETED: &str = "shell.deleted";
    /// Emitted when Visual Markdown memory items change.
    pub const MEMORY_CHANGED: &str = "rpc.opencode.memory.changed";
    /// Emitted when `/goal` plugin state changes.
    pub const GOAL_CHANGED: &str = "rpc.opencode.goal.changed";
    /// Emitted when Sandbox preview artifacts change.
    pub const SANDBOX_CHANGED: &str = "rpc.opencode.sandbox.changed";
    /// Emitted when a Swarm/Team snapshot changes (members, board messages, tasks, worktrees).
    /// Matches `Rpc.define({ id: "opencode.swarm" })` event wire format (`rpc.<id>.<event>`).
    pub const SWARM_CHANGED: &str = "rpc.opencode.swarm.changed";
    /// Emitted when `SubAgent` roles or child runs change.
    /// Matches `Rpc.define({ id: "opencode.subagent" })` event wire format (`rpc.<id>.<event>`).
    pub const SUBAGENT_CHANGED: &str = "rpc.opencode.subagent.changed";
    /// Emitted when a mobile IM robot's configuration or connection status changes.
    pub const MOBILE_UPDATED: &str = "mobile.updated";
    /// Emitted when server configuration changes.
    pub const CONFIG_UPDATED: &str = "config.updated";
    /// Emitted when integration connection state changes.
    pub const INTEGRATION_UPDATED: &str = "integration.updated";
    /// Emitted when stored credentials change.
    pub const CREDENTIAL_UPDATED: &str = "credential.updated";
    /// Emitted when provider registry reloads.
    pub const PROVIDER_UPDATED: &str = "provider.updated";
    /// Emitted when available model catalog updates.
    pub const MODEL_UPDATED: &str = "model.updated";
    /// Emitted when plugin catalog updates.
    pub const PLUGIN_UPDATED: &str = "plugin.updated";
    /// Emitted when a dynamic agent is registered or removed.
    pub const AGENT_UPDATED: &str = "agent.updated";
    /// Emitted when an SDK callback tool is registered or unregistered.
    pub const SDK_TOOL_UPDATED: &str = "sdk.tool.updated";
    /// Emitted when the model invokes a registered SDK callback tool and awaits a reply.
    pub const SDK_TOOL_REQUESTED: &str = "sdk.tool.requested";
    /// Emitted when a pending SDK callback tool invocation receives its reply.
    pub const SDK_TOOL_REPLIED: &str = "sdk.tool.replied";
}
