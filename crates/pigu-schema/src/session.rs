//! Core session records, messages, inbox, token usage, and external native-CLI session sync schemas.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::LocationRef;
use crate::permission::PermissionRule;
use crate::provider::ModelRef;
use crate::vcs::FileDiffInfo;

/// Supported 9 native CLI agent engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExternalSourceApp {
    /// `OpenAI` Codex CLI.
    #[serde(rename = "codex")]
    Codex,
    /// Anthropic Claude Code CLI.
    #[serde(rename = "claude")]
    Claude,
    /// Google Antigravity CLI.
    #[serde(rename = "agy")]
    Agy,
    /// Pi coding agent CLI.
    #[serde(rename = "pi")]
    Pi,
    /// Optional external `OpenCode` CLI.
    #[serde(rename = "opencode")]
    OpenCode,
    /// Cursor CLI.
    #[serde(rename = "cursor")]
    Cursor,
    /// Grok CLI.
    #[serde(rename = "grok")]
    Grok,
    /// `DeepSeek` Harness (DSH) CLI.
    #[serde(rename = "deepseek-harness")]
    DeepSeekHarness,
    /// `WorkBuddy` CLI.
    #[serde(rename = "workbuddy")]
    WorkBuddy,
}

impl ExternalSourceApp {
    /// Wire slug matching the external session ID prefix and provider ID.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Pi => "pi",
            Self::OpenCode => "opencode",
            Self::Cursor => "cursor",
            Self::Grok => "grok",
            Self::DeepSeekHarness => "deepseek-harness",
            Self::WorkBuddy => "workbuddy",
        }
    }

    /// Human-readable display badge shown in the desktop sidebar.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Agy => "Antigravity",
            Self::Pi => "Pi",
            Self::OpenCode => "OpenCode",
            Self::Cursor => "Cursor",
            Self::Grok => "Grok",
            Self::DeepSeekHarness => "DSH",
            Self::WorkBuddy => "WorkBuddy",
        }
    }

    /// Canonical `metadata.sourceLabel` stored in `session_v2` (matching desktop UI & TS spec).
    #[must_use]
    pub const fn source_label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Agy => "AGY",
            Self::Pi => "Pi",
            Self::OpenCode => "OpenCode",
            Self::Cursor => "Cursor",
            Self::Grok => "Grok",
            Self::DeepSeekHarness => "DSH",
            Self::WorkBuddy => "WorkBuddy",
        }
    }

    /// Parses a wire slug (e.g. `"pi"`, `"agy"`, `"deepseek-harness"`) into an [`ExternalSourceApp`].
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        match slug.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(Self::Codex),
            "claude" => Some(Self::Claude),
            "agy" | "antigravity" => Some(Self::Agy),
            "pi" => Some(Self::Pi),
            "opencode" => Some(Self::OpenCode),
            "cursor" => Some(Self::Cursor),
            "grok" => Some(Self::Grok),
            "deepseek-harness" | "dsh" => Some(Self::DeepSeekHarness),
            "workbuddy" => Some(Self::WorkBuddy),
            _ => None,
        }
    }

    /// Resolves a native CLI engine from a `(provider_id, model_id)` pair such as
    /// `("local", "codex/gpt-5.4")`, `("local:agy", "...")`, or `("claude", "sonnet")`.
    #[must_use]
    pub fn from_model_ref(provider_id: &str, model_id: &str) -> Option<Self> {
        if let Some(rest) = provider_id
            .strip_prefix("local:")
            .or_else(|| provider_id.strip_prefix("local/"))
            && let Some(engine) = Self::from_slug(rest)
        {
            return Some(engine);
        }
        if provider_id == "local"
            || provider_id == "native-cli"
            || provider_id.starts_with("local:")
            || provider_id.starts_with("local/")
        {
            let slug = model_id.split(['/', ':']).next().map_or("", str::trim);
            return Self::from_slug(slug);
        }
        Self::from_slug(provider_id)
    }

    /// Infers the source app from a deterministic external session ID (`ses_ext_<source>_<sha1>`).
    #[must_use]
    pub fn from_session_id(session_id: &str) -> Option<Self> {
        let rest = session_id.strip_prefix("ses_ext_")?;
        Self::all().iter().copied().find(|src| {
            rest.starts_with(src.as_str()) && rest[src.as_str().len()..].starts_with('_')
        })
    }

    /// All 9 supported native CLI engines in canonical discovery order.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::Claude,
            Self::Codex,
            Self::Agy,
            Self::DeepSeekHarness,
            Self::Cursor,
            Self::Pi,
            Self::Grok,
            Self::WorkBuddy,
            Self::OpenCode,
        ]
    }
}

/// Single normalized tool call captured inside an external CLI assistant turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalToolEntry {
    /// Tool call identifier (`call_...`).
    pub id: String,
    /// Canonical tool name (`shell`, `read`, `write`, `edit`, `grep`, etc.).
    pub name: String,
    /// Structured JSON input arguments.
    pub input: Value,
    /// Truncated textual tool output.
    pub output: String,
    /// Whether the tool call failed.
    #[serde(default, rename = "isError")]
    pub is_error: bool,
    /// Completion timestamp (Unix ms).
    pub time: i64,
}

/// Single parsed user/assistant/compaction turn extracted from an external CLI transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ExternalTranscriptEntry {
    /// Visible human prompt turn.
    User {
        /// Cleaned prompt text.
        text: String,
        /// Turn timestamp (Unix ms).
        time: i64,
    },
    /// Assistant reply turn.
    Assistant {
        /// Visible reply text.
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Optional reasoning/thinking block.
        #[serde(skip_serializing_if = "Option::is_none")]
        thinking: Option<String>,
        /// Optional tool calls executed during this assistant step.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tools: Vec<ExternalToolEntry>,
        /// Optional model ID reported on this turn.
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Turn timestamp (Unix ms).
        time: i64,
    },
    /// Context compaction boundary preserved from the external CLI transcript.
    Compaction {
        /// Compaction trigger (`"auto"` or `"manual"`).
        #[serde(default)]
        reason: String,
        /// Compaction summary text.
        summary: String,
        /// Turn timestamp (Unix ms).
        time: i64,
    },
}

/// Summary of one discovered external CLI session on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalSessionSummary {
    /// Deterministic Pigu session ID (`ses_ext_<source>_<sha1>`).
    pub id: String,
    /// Native CLI source engine.
    pub source: ExternalSourceApp,
    /// Source display label.
    #[serde(rename = "sourceLabel")]
    pub source_label: String,
    /// Raw upstream conversation/thread ID.
    #[serde(rename = "externalID")]
    pub external_id: String,
    /// Absolute transcript file path on disk.
    #[serde(rename = "filePath")]
    pub file_path: String,
    /// Recovered working directory for project grouping.
    pub cwd: String,
    /// Cleaned human-readable conversation title.
    pub title: String,
    /// Optional model identifier discovered from the transcript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Last modification timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
    /// File byte size at scan time.
    #[serde(rename = "fileSize")]
    pub file_size: u64,
    /// Parsed conversation turns extracted from the transcript (omitted when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<ExternalTranscriptEntry>,
}

/// Aggregate result returned by an external session discovery/sync pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSyncReport {
    /// Total sessions scanned across all configured native CLI transcript directories.
    pub discovered: usize,
    /// Number of newly inserted or updated sessions in `pigu.db`.
    pub upserted: usize,
    /// Number of unchanged sessions skipped by mtime/size check.
    pub skipped: usize,
    /// Duration of the sync pass in milliseconds.
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
}

/// Compact session row stored in `pigu.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Unique session ID.
    pub id: String,
    /// Owning project ID.
    #[serde(rename = "projectID")]
    pub project_id: String,
    /// Optional parent session ID (for `SubAgent` / Team child sessions).
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// URL-safe session slug.
    pub slug: String,
    /// Working directory path.
    pub directory: String,
    /// Display title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "timeCreated")]
    pub time_created: i64,
    /// Last update timestamp (Unix ms).
    #[serde(rename = "timeUpdated")]
    pub time_updated: i64,
}

/// Prompt-cache token breakdown inside [`TokenUsage`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCacheUsage {
    /// Prompt tokens served from cache.
    pub read: u64,
    /// Prompt tokens written into cache.
    pub write: u64,
}

/// Token consumption metrics for one step or cumulative across a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Input/prompt tokens.
    pub input: u64,
    /// Output/completion tokens.
    pub output: u64,
    /// Reasoning/thinking tokens.
    pub reasoning: u64,
    /// Prompt cache read/write breakdown.
    pub cache: TokenCacheUsage,
}

impl TokenUsage {
    /// Total tokens across input, output, reasoning, and cache read/write.
    #[must_use]
    pub const fn total(self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.reasoning)
            .saturating_add(self.cache.read)
            .saturating_add(self.cache.write)
    }

    /// Accumulates another [`TokenUsage`] sample into `self`.
    pub const fn add_assign(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
        self.cache.read = self.cache.read.saturating_add(other.cache.read);
        self.cache.write = self.cache.write.saturating_add(other.cache.write);
    }
}

/// Structured session/step error matching `Session.StructuredError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionError {
    /// Machine-readable error category (`"provider_error"`, `"tool_error"`, `"interrupted"`, etc.).
    #[serde(rename = "type")]
    pub error_type: String,
    /// Human-readable message.
    pub message: String,
    /// Optional upstream HTTP status code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Optional upstream response body payload (`{ body: string }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    /// Optional retry delay hint (ms).
    #[serde(
        default,
        rename = "retryAfterMs",
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_after_ms: Option<u64>,
}

/// Terminal idle outcome recorded on a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionOutcome {
    /// Last drain completed cleanly.
    Succeeded,
    /// Last drain ended with an error.
    Failed,
    /// Last drain was interrupted by user or shutdown.
    Interrupted,
}

impl SessionOutcome {
    /// Canonical string representation stored in SQLite `idle_outcome`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    /// Parses a stored SQLite `idle_outcome` string.
    #[must_use]
    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

/// Timestamps nested under `SessionInfo.time` (all Unix epoch ms).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTime {
    /// Creation time (ms).
    pub created: i64,
    /// Last modification time (ms).
    pub updated: i64,
    /// Active execution start time when busy (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busy: Option<i64>,
    /// Last idle transition time (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle: Option<i64>,
    /// Last viewed watermark (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewed: Option<i64>,
    /// Archive timestamp when archived (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<i64>,
}

/// Boundary marker recorded on a forked session (`Session.ForkBoundary`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SessionForkBoundary {
    /// Copied all projected messages strictly before `message_id`.
    Before {
        /// Exclusive message ID boundary in the source session.
        #[serde(rename = "messageID")]
        message_id: String,
    },
    /// Copied projected messages up through and including `message_id`.
    Through {
        /// Inclusive message ID boundary in the source session.
        #[serde(rename = "messageID")]
        message_id: String,
    },
}

/// Provenance recorded on a forked session (`Session.Info.fork`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionForkRef {
    /// Source session ID this session was forked from.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Message boundary copied from the source session.
    pub boundary: SessionForkBoundary,
}

/// Reversible rollback boundary staged on a session (`Session.Revert`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRevert {
    /// Boundary message ID: this message and everything after it are staged for rollback.
    #[serde(rename = "messageID")]
    pub message_id: String,
    /// Optional legacy part identifier.
    #[serde(rename = "partID", default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,
    /// Optional shadow-Git tree ID captured right before the revert was first staged (used for redo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// Optional per-file diffs undone by this staged revert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<FileDiffInfo>>,
}

/// Filesystem snapshot metadata attached to an assistant step (`Session.Message.Assistant.snapshot`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSnapshot {
    /// Shadow-Git tree ID captured immediately before the step started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// Shadow-Git tree ID captured immediately after the step completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// Project-relative paths changed between `start` and `end`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
}

/// Request payload for `POST /api/session/{sessionID}/revert/stage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRevertStageInput {
    /// Target boundary message ID to rewind to.
    #[serde(rename = "messageID")]
    pub message_id: String,
    /// Whether to restore workspace files (defaults to `true` when omitted).
    #[serde(default)]
    pub files: Option<bool>,
}

/// Request payload for `POST /api/session/{sessionID}/fork`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionForkInput {
    /// Optional exclusive boundary message ID; omit to copy full history.
    #[serde(default)]
    pub before: Option<String>,
}

/// Built-in tool security profile restricting which tools a session or server exposes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolProfile {
    /// Full workspace agent profile: all built-in, VS Code, MCP, and SDK callback tools (default).
    #[default]
    Full,
    /// Safe conversational / public `SaaS` profile: disables host filesystem, shell, VS Code,
    /// sandbox, skill, subagent/swarm, and native-CLI execution; allows safe non-host tools
    /// (`memory_*`, `websearch`, `webfetch`, `todowrite`, `question`), SDK callback tools, and MCP.
    Chat,
    /// Locked-down no-tool profile: disables all built-in tools (only explicitly allowlisted tools
    /// in `allowedTools` remain exposed).
    None,
}

impl ToolProfile {
    /// Canonical lowercase wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Chat => "chat",
            Self::None => "none",
        }
    }

    /// Parses a case-insensitive profile name (`"full"`, `"chat"`, `"none"`).
    #[must_use]
    pub fn parse_str(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "chat" | "safe" => Some(Self::Chat),
            "none" | "off" => Some(Self::None),
            _ => None,
        }
    }

    /// Combines a server-level security ceiling (`self`) with a per-session request so a session
    /// can tighten restrictions but never weaken the server's ceiling.
    #[must_use]
    pub const fn restrict_with(self, requested: Self) -> Self {
        match (self, requested) {
            (Self::None, _) | (_, Self::None) => Self::None,
            (Self::Chat, _) | (_, Self::Chat) => Self::Chat,
            (Self::Full, Self::Full) => Self::Full,
        }
    }
}

/// Structured output format constraint forwarded to cloud model providers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
    /// Standard unstructured text output.
    Text,
    /// Valid JSON object output (`{ "type": "json_object" }`).
    JsonObject,
    /// JSON conforming to an explicit JSON Schema (`{ "type": "json_schema", ... }`).
    JsonSchema {
        /// Identifier name for the schema (e.g. `"extraction_result"`).
        name: String,
        /// Optional human-readable description of the schema.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// JSON Schema object describing the required output structure.
        schema: Value,
        /// Request strict schema enforcement where supported by the provider (defaults to `true`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict: Option<bool>,
    },
}

/// Full wire-compatible session info returned by `GET /api/session`, `POST /api/session`, `GET /api/session/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Unique session ID (`ses_...`).
    pub id: String,
    /// Owning project ID.
    #[serde(rename = "projectID")]
    pub project_id: String,
    /// Optional multi-tenant / user isolation namespace (e.g. `"user_123"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Optional parent session ID.
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Optional fork provenance when created via `POST /api/session/{id}/fork`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<SessionForkRef>,
    /// URL-safe slug.
    pub slug: String,
    /// Selected agent ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Selected model reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Cumulative session cost (USD).
    pub cost: f64,
    /// Cumulative token usage.
    pub tokens: TokenUsage,
    /// Last terminal idle outcome.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SessionOutcome>,
    /// Lifecycle timestamps.
    pub time: SessionTime,
    /// Display title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Canonical working directory / location.
    pub location: LocationRef,
    /// Optional subdirectory relative to the project root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    /// Optional arbitrary metadata map.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// Optional session-scoped permission rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<PermissionRule>>,
    /// Active staged rollback state, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert: Option<SessionRevert>,
}

/// Cursor metadata returned alongside paginated lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListCursor {
    /// Cursor for fetching the previous page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
    /// Cursor for fetching the next page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// Paginated list wrapper (`{ data, cursor? }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaginatedResponse<T> {
    /// Page items.
    pub data: Vec<T>,
    /// Pagination cursor if more rows exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<ListCursor>,
}

/// Request body for `POST /api/session`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionCreateInput {
    /// Optional caller-provided session ID (reusing an existing ID adopts the existing session).
    #[serde(default)]
    pub id: Option<String>,
    /// Optional parent session ID (inherits location when provided).
    #[serde(rename = "parentID", default)]
    pub parent_id: Option<String>,
    /// Optional explicit location override.
    #[serde(default)]
    pub location: Option<LocationRef>,
    /// Optional initial title.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional initial agent ID.
    #[serde(default)]
    pub agent: Option<String>,
    /// Optional initial model ref.
    #[serde(default)]
    pub model: Option<ModelRef>,
    /// Optional custom system prompt addendum persisted in session metadata (`systemPrompt`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// Optional multi-tenant / user isolation namespace (`[a-zA-Z0-9._:-]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Optional built-in tool security profile (`"full"`, `"chat"`, or `"none"`).
    #[serde(
        rename = "toolProfile",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_profile: Option<ToolProfile>,
    /// Optional explicit allowlist of tool names permitted in this session.
    #[serde(
        rename = "allowedTools",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_tools: Option<Vec<String>>,
    /// Optional explicit denylist of tool names blocked in this session.
    #[serde(
        rename = "disabledTools",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub disabled_tools: Option<Vec<String>>,
    /// Optional default structured output format constraint for all turns in this session.
    #[serde(
        rename = "responseFormat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub response_format: Option<ResponseFormat>,
    /// Optional initial metadata.
    #[serde(default)]
    pub metadata: Option<Value>,
    /// Optional session permission rules.
    #[serde(default)]
    pub permissions: Option<Vec<PermissionRule>>,
}

/// Request body for `PATCH /api/session/{sessionID}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionUpdateInput {
    /// Updated title (non-empty renames; empty requests auto-generation).
    #[serde(default)]
    pub title: Option<String>,
    /// Updated metadata JSON object.
    #[serde(default)]
    pub metadata: Option<Value>,
    /// Updated permission ruleset.
    #[serde(default)]
    pub permissions: Option<Vec<PermissionRule>>,
    /// Archive (`true`) or unarchive (`false`).
    #[serde(default)]
    pub archived: Option<bool>,
}

/// Inbox delivery scheduling mode (`steer` by default; `queue` waits for idle boundary).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InboxDelivery {
    /// Deliver at the next safe step boundary (default).
    #[default]
    Steer,
    /// Wait until the session reaches an idle boundary before promoting one item.
    Queue,
}

impl InboxDelivery {
    /// Canonical SQLite string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Steer => "steer",
            Self::Queue => "queue",
        }
    }

    /// Parses a stored SQLite `delivery` value.
    #[must_use]
    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "steer" => Some(Self::Steer),
            "queue" => Some(Self::Queue),
            _ => None,
        }
    }
}

/// File attachment supplied inside a prompt request or stored on a `user` message.
///
/// Supports both Pigu's lightweight `{ uri, mime, name }` form and TypeScript `OpenCode`'s
/// `FileAttachment` (`{ data, mime, source, name?, description?, mention? }`) and
/// `MediaFileAttachment` (`{ uri, mime, source, bytes?, width?, height? }`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PromptFileAttachment {
    /// Data URI (`data:image/png;base64,...`), `media:<sha256>`, `file://` URI, or workspace path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uri: String,
    /// Base64 payload when stored in inline `FileAttachment` format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// Optional source descriptor (`{ type: "inline" }` or `{ type: "uri", uri: "..." }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
    /// Optional display file name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional MIME type or description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional MIME type if provided explicitly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Optional inline prompt mention span (`{ start, end, text }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<Value>,
    /// Optional blob byte size (for `MediaFileAttachment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Optional image width (for `MediaFileAttachment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Optional image height (for `MediaFileAttachment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Skill reference attached to a prompt (`Prompt.SkillAttachment`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptSkillAttachment {
    /// Skill identifier.
    pub id: String,
    /// Optional human-readable skill name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional pre-expanded skill text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Optional inline mention span (`{ start, end, text }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<Value>,
}

/// Request body for `POST /api/session/{sessionID}/prompt`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionPromptInput {
    /// Optional caller-provided idempotency message ID.
    #[serde(default)]
    pub id: Option<String>,
    /// User prompt text.
    pub text: String,
    /// Optional file/image attachments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PromptFileAttachment>,
    /// Optional attached skills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<PromptSkillAttachment>,
    /// Optional mentioned agents (`@agent`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<Value>,
    /// Optional arbitrary metadata.
    #[serde(default)]
    pub metadata: Option<Value>,
    /// Optional per-turn reasoning effort / thinking variant override (e.g. `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"off"`).
    #[serde(
        rename = "reasoningEffort",
        alias = "variant",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<String>,
    /// Optional per-turn structured output format constraint (`text`, `json_object`, or `json_schema`).
    #[serde(
        rename = "responseFormat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub response_format: Option<ResponseFormat>,
    /// Delivery mode (`steer` default, or `queue`).
    #[serde(default)]
    pub delivery: InboxDelivery,
    /// Whether to wake session execution immediately (`true` by default; `false` = admit-only).
    #[serde(default = "default_resume_true")]
    pub resume: bool,
}

impl Default for SessionPromptInput {
    fn default() -> Self {
        Self {
            id: None,
            text: String::new(),
            files: Vec::new(),
            skills: Vec::new(),
            agents: Vec::new(),
            metadata: None,
            reasoning_effort: None,
            response_format: None,
            delivery: InboxDelivery::Steer,
            resume: true,
        }
    }
}

fn default_resume_true() -> bool {
    true
}

/// Request body for `POST /api/session/{sessionID}/synthetic`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSyntheticInput {
    /// Optional idempotency ID.
    #[serde(default)]
    pub id: Option<String>,
    /// Synthetic message text.
    pub text: String,
    /// Optional short description.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional metadata.
    #[serde(default)]
    pub metadata: Option<Value>,
    /// Delivery mode (`steer` default).
    #[serde(default)]
    pub delivery: InboxDelivery,
    /// Whether to wake execution immediately.
    #[serde(default = "default_resume_true")]
    pub resume: bool,
}

/// Request body for `POST /api/session/{sessionID}/compact`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCompactInput {
    /// Optional control item ID.
    #[serde(default)]
    pub id: Option<String>,
    /// Delivery mode (`steer` default).
    #[serde(default)]
    pub delivery: InboxDelivery,
}

/// Request body for `PATCH /api/session/{sessionID}/inbox/{inboxID}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInboxUpdateInput {
    /// New delivery mode (`steer` or `queue`).
    pub delivery: InboxDelivery,
}

/// Timestamps nested under `SessionInboxItem.time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedTime {
    /// Creation timestamp (Unix ms).
    pub created: i64,
}

/// Durable pending inbox item stored in `session_inbox` and returned by `GET /api/session/{id}/inbox`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInboxItem {
    /// Durable inbox / future message ID (`msg_...`).
    pub id: String,
    /// Owning session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Item kind (`"user"`, `"synthetic"`, `"compaction"`, `"move"`).
    #[serde(rename = "type")]
    pub item_type: String,
    /// JSON payload specific to `item_type`.
    pub payload: Value,
    /// Delivery mode (`steer` or `queue`).
    pub delivery: InboxDelivery,
    /// Creation timestamp wrapper.
    pub time: CreatedTime,
}

/// Content item produced by a tool execution (`Tool.Content` + legacy image variant).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToolOutputContent {
    /// Plain text or markdown output.
    Text {
        /// Text content returned to the model.
        text: String,
    },
    /// File output reference (`Tool.FileContent`).
    File {
        /// File or data URI.
        uri: String,
        /// MIME type.
        mime: String,
        /// Optional display name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Base64-encoded image returned by a tool.
    Image {
        /// MIME type (e.g. `image/png`).
        mime: String,
        /// Base64 data.
        data: String,
    },
}

fn default_empty_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Timestamps nested under `AssistantContent::Tool.time` (`Session.Message.Assistant.Tool.time`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTime {
    /// Creation timestamp (Unix ms).
    pub created: i64,
    /// Execution start timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran: Option<i64>,
    /// Execution completion timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<i64>,
}

/// Timestamps nested under `AssistantContent::Reasoning.time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningTime {
    /// Creation timestamp (Unix ms).
    pub created: i64,
    /// Completion timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<i64>,
}

/// Timestamps nested under `SessionMessage::Shell.time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellTime {
    /// Creation timestamp (Unix ms).
    pub created: i64,
    /// Completion timestamp (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<i64>,
}

/// Lifecycle state of an assistant tool call part (`Session.Message.ToolState`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ToolCallState {
    /// Tool arguments are currently streaming from the LLM.
    Streaming {
        /// Raw partial JSON string accumulated so far.
        #[serde(default, alias = "raw")]
        input: String,
    },
    /// Tool is currently executing.
    Running {
        /// Parsed input arguments.
        input: Value,
        /// Live progress metadata (always an object in wire schema).
        #[serde(default = "default_empty_json_object")]
        metadata: Value,
        /// Legacy Rust-only execution start time (optional on decode, omitted on new writes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started: Option<i64>,
    },
    /// Tool completed successfully.
    Completed {
        /// Parsed input arguments.
        input: Value,
        /// Canonical non-empty output blocks returned to the model.
        #[serde(default)]
        content: Vec<ToolOutputContent>,
        /// Optional UI metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Legacy Rust-only execution start time (optional on decode, omitted on new writes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started: Option<i64>,
        /// Legacy Rust-only execution completion time (optional on decode, omitted on new writes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed: Option<i64>,
    },
    /// Tool failed with a structured error.
    Error {
        /// Parsed input arguments.
        input: Value,
        /// Structured error detail.
        error: SessionError,
        /// Optional partial content blocks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<Vec<ToolOutputContent>>,
        /// Optional UI metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Legacy Rust-only execution start time (optional on decode, omitted on new writes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started: Option<i64>,
        /// Legacy Rust-only execution failure time (optional on decode, omitted on new writes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed: Option<i64>,
    },
}

/// Ordered content block within an `assistant` session message (`session_part`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
#[allow(clippy::large_enum_variant)]
pub enum AssistantContent {
    /// Visible assistant text output.
    Text {
        /// Accumulated text.
        text: String,
        /// Optional provider-owned native replay metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<Value>,
        /// Creation timestamp (Unix ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created: Option<i64>,
        /// Completion timestamp (Unix ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed: Option<i64>,
    },
    /// Assistant chain-of-thought / reasoning block.
    Reasoning {
        /// Accumulated reasoning text.
        text: String,
        /// Optional provider-owned native replay metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<Value>,
        /// Structured reasoning timestamps (`Session.Message.Assistant.Reasoning.time`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time: Option<ReasoningTime>,
        /// Creation timestamp (Unix ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created: Option<i64>,
        /// Completion timestamp (Unix ms).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed: Option<i64>,
    },
    /// Assistant tool call and its settlement state.
    Tool {
        /// Provider/model tool call ID (`call_...`).
        id: String,
        /// Tool name (e.g. `"read"`, `"shell"`, `"render_html"`).
        name: String,
        /// Whether this tool was executed locally.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        executed: Option<bool>,
        /// Optional provider-owned native replay metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<Value>,
        /// Execution state (`streaming`, `running`, `completed`, `error`).
        state: ToolCallState,
        /// Tool lifecycle timestamps (`Session.Message.Assistant.Tool.time`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        time: Option<ToolTime>,
    },
}

/// Timestamps nested under `SessionMessage::Assistant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantTime {
    /// Step creation time (Unix ms).
    pub created: i64,
    /// When provider response body finished streaming (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streamed: Option<i64>,
    /// When step and all its tool calls completed (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<i64>,
}

/// Wire-compatible session timeline message stored in `session_message` + `session_part`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[allow(clippy::large_enum_variant)]
pub enum SessionMessage {
    /// Visible user prompt message.
    User {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Prompt text.
        text: String,
        /// Optional file attachments.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<PromptFileAttachment>,
        /// Optional mentioned agents.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agents: Option<Vec<Value>>,
        /// Optional attached skills.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skills: Option<Vec<Value>>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Synthetic system-injected user-side input.
    Synthetic {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Synthetic text.
        text: String,
        /// Optional description.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// System note message.
    System {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// System content.
        text: String,
        /// Optional short transcript description.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Loaded skill injection message (`Session.Message.Skill`).
    Skill {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Skill ID.
        skill: String,
        /// Skill display name.
        name: String,
        /// Injected skill text.
        text: String,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Assistant response representing one explicit LLM step and its tool settlements.
    Assistant {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Agent ID executing this step.
        agent: String,
        /// Model reference used for this step.
        model: ModelRef,
        /// Ordered text/reasoning/tool blocks.
        #[serde(default)]
        content: Vec<AssistantContent>,
        /// Optional filesystem snapshot metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<Value>,
        /// Step finish reason (`"stop"`, `"tool-calls"`, `"length"`, `"error"`, `"interrupted"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finish: Option<String>,
        /// Optional provider raw finish reason.
        #[serde(default, rename = "rawFinish", skip_serializing_if = "Option::is_none")]
        raw_finish: Option<String>,
        /// Optional provider-owned step native data.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<Value>,
        /// Structured step error when failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<SessionError>,
        /// Optional active retry indicator (`{ attempt, at, error }`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry: Option<Value>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Step cost (USD).
        #[serde(default)]
        cost: f64,
        /// Step token usage.
        #[serde(default)]
        tokens: TokenUsage,
        /// Step lifecycle timestamps.
        time: AssistantTime,
    },
    /// Context compaction summary boundary.
    Compaction {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Compaction status (`"running"`, `"completed"`, `"failed"`).
        status: String,
        /// Compaction trigger (`"auto"` or `"manual"`).
        #[serde(default)]
        reason: String,
        /// Summary text replacing older messages in subsequent steps (empty on failed compactions).
        #[serde(default)]
        summary: String,
        /// Optional model used for summarization.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<ModelRef>,
        /// Optional provider-native compaction payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native: Option<Value>,
        /// Optional failure detail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<SessionError>,
        /// Optional compaction cost.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost: Option<f64>,
        /// Optional compaction token usage.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<TokenUsage>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Marks a session transitioning back to idle after a turn completes.
    Idle {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Terminal outcome (`succeeded`, `failed`, `interrupted`).
        outcome: SessionOutcome,
        /// Optional error if `outcome == Failed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<SessionError>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Agent switch marker.
    AgentSwitched {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Newly selected agent ID.
        agent: String,
        /// Previous agent ID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous: Option<String>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Model switch marker.
    ModelSwitched {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Newly selected model reference.
        model: ModelRef,
        /// Previous model reference.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous: Option<ModelRef>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Working directory / worktree relocation marker (`Session.Message.LocationSwitched`).
    LocationSwitched {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Target location (`{ directory, workspaceID? }`).
        location: LocationRef,
        /// Target project ID.
        #[serde(default, rename = "projectID", skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        /// Target relative subpath.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subpath: Option<String>,
        /// Previous location snapshot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous: Option<Value>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation timestamp wrapper.
        time: CreatedTime,
    },
    /// Direct user shell command execution record.
    Shell {
        /// Unique message ID.
        id: String,
        /// Owning session ID.
        #[serde(
            default,
            rename = "sessionID",
            skip_serializing_if = "String::is_empty"
        )]
        session_id: String,
        /// Optional TS wire shell ID (`shl_...`).
        #[serde(default, rename = "shellID", skip_serializing_if = "Option::is_none")]
        shell_id: Option<String>,
        /// Command executed.
        command: String,
        /// Execution status (`running`, `completed`, `error`, etc.).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// Captured stdout/stderr output (string or structured `Shell.Output`).
        #[serde(default)]
        output: Value,
        /// Process exit code.
        #[serde(
            default,
            alias = "exitCode",
            rename = "exit",
            skip_serializing_if = "Option::is_none"
        )]
        exit_code: Option<i32>,
        /// Optional metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        /// Creation / completion timestamps.
        time: ShellTime,
    },
}

impl SessionMessage {
    /// Returns the unique message ID.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::User { id, .. }
            | Self::Synthetic { id, .. }
            | Self::System { id, .. }
            | Self::Skill { id, .. }
            | Self::Assistant { id, .. }
            | Self::Compaction { id, .. }
            | Self::Idle { id, .. }
            | Self::AgentSwitched { id, .. }
            | Self::ModelSwitched { id, .. }
            | Self::LocationSwitched { id, .. }
            | Self::Shell { id, .. } => id,
        }
    }

    /// Returns the wire/SQLite `type` discriminator for this message.
    #[must_use]
    pub const fn message_type(&self) -> &'static str {
        match self {
            Self::User { .. } => "user",
            Self::Synthetic { .. } => "synthetic",
            Self::System { .. } => "system",
            Self::Skill { .. } => "skill",
            Self::Assistant { .. } => "assistant",
            Self::Compaction { .. } => "compaction",
            Self::Idle { .. } => "idle",
            Self::AgentSwitched { .. } => "agent-switched",
            Self::ModelSwitched { .. } => "model-switched",
            Self::LocationSwitched { .. } => "location-switched",
            Self::Shell { .. } => "shell",
        }
    }

    /// Returns creation timestamp (Unix ms).
    #[must_use]
    pub const fn created_at(&self) -> i64 {
        match self {
            Self::User { time, .. }
            | Self::Synthetic { time, .. }
            | Self::System { time, .. }
            | Self::Skill { time, .. }
            | Self::Compaction { time, .. }
            | Self::Idle { time, .. }
            | Self::AgentSwitched { time, .. }
            | Self::ModelSwitched { time, .. }
            | Self::LocationSwitched { time, .. } => time.created,
            Self::Assistant { time, .. } => time.created,
            Self::Shell { time, .. } => time.created,
        }
    }

    /// Extracts plain text from a `Shell` message's `output` field (supporting both string and object shapes).
    #[must_use]
    pub fn shell_output_text(output: &Value) -> String {
        match output {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            Value::Object(map) => map
                .get("text")
                .or_else(|| map.get("stdout"))
                .or_else(|| map.get("combined"))
                .and_then(Value::as_str)
                .map_or_else(|| output.to_string(), ToOwned::to_owned),
            other => other.to_string(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn session_message_serializes_with_expected_kebab_tag() {
        let msg = SessionMessage::AgentSwitched {
            id: "msg_1".into(),
            session_id: "ses_1".into(),
            agent: "pigu".into(),
            previous: None,
            metadata: None,
            time: CreatedTime { created: 1_700_000 },
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["type"], "agent-switched");
        assert_eq!(json["sessionID"], "ses_1");
        assert_eq!(json["time"]["created"], 1_700_000);
    }

    #[test]
    fn token_usage_totals_and_accumulates_safely() {
        let mut a = TokenUsage {
            input: 100,
            output: 40,
            reasoning: 10,
            cache: TokenCacheUsage { read: 25, write: 5 },
        };
        assert_eq!(a.total(), 180);
        a.add_assign(TokenUsage {
            input: 20,
            output: 30,
            reasoning: 0,
            cache: TokenCacheUsage { read: 0, write: 10 },
        });
        assert_eq!(a.total(), 240);
    }

    #[test]
    fn deserializes_ts_wire_tool_calls_inline_files_and_location_switched() {
        // Real TypeScript OpenCode assistant message containing a tool call with `time` on the tool
        // and no `started`/`completed` inside `state`.
        let asst_json = r#"{
            "type": "assistant",
            "id": "msg_ext_1",
            "sessionID": "ses_1",
            "agent": "build",
            "model": { "providerID": "local", "id": "agy" },
            "content": [
                { "type": "reasoning", "text": "thinking" },
                {
                    "type": "tool",
                    "id": "call_1",
                    "name": "shell",
                    "state": {
                        "status": "completed",
                        "input": { "command": "ls" },
                        "content": [{ "type": "text", "text": "ok" }]
                    },
                    "time": { "created": 1000, "ran": 1001, "completed": 1002 }
                }
            ],
            "finish": "tool-calls",
            "time": { "created": 1000, "streamed": 1001, "completed": 1002 }
        }"#;
        let parsed: SessionMessage = serde_json::from_str(asst_json).unwrap();
        assert_eq!(parsed.message_type(), "assistant");

        // Real TypeScript inline FileAttachment without `uri`.
        let user_json = r#"{
            "type": "user",
            "id": "msg_u1",
            "text": "look at this",
            "files": [{
                "data": "AAAA",
                "mime": "image/png",
                "source": { "type": "inline" },
                "name": "shot.png"
            }],
            "time": { "created": 2000 }
        }"#;
        let user: SessionMessage = serde_json::from_str(user_json).unwrap();
        assert_eq!(user.message_type(), "user");

        // Real TypeScript LocationSwitched message.
        let loc_json = r#"{
            "type": "location-switched",
            "id": "msg_l1",
            "location": { "directory": "/tmp/worktree" },
            "projectID": "proj_1",
            "subpath": "",
            "time": { "created": 3000 }
        }"#;
        let loc: SessionMessage = serde_json::from_str(loc_json).unwrap();
        assert_eq!(loc.message_type(), "location-switched");
    }
}
