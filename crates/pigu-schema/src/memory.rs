//! Visual long-term Memory schemas (global and project Markdown memory files).

use serde::{Deserialize, Serialize};

/// Scope of a memory item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryScope {
    /// User-wide preference across all projects.
    Global,
    /// Repository-specific knowledge tied to a project directory.
    Project,
}

/// Semantic category of a memory item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryCategory {
    /// User workflow or style preference.
    Preference,
    /// Architecture or data-flow note.
    Architecture,
    /// Coding, testing, or commit convention.
    Convention,
    /// Endpoint, tool, or troubleshooting reference.
    Reference,
    /// General project context.
    Context,
}

/// Source kind for discovered external instruction files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryExternalSource {
    /// `AGENTS.md` instruction file.
    #[serde(rename = "agents-md")]
    AgentsMd,
    /// `CLAUDE.md` instruction file.
    #[serde(rename = "claude-md")]
    ClaudeMd,
    /// Claude memory markdown directory entry.
    #[serde(rename = "claude-memory")]
    ClaudeMemory,
    /// `GEMINI.md` instruction file.
    #[serde(rename = "gemini-md")]
    GeminiMd,
    /// Codex memory note.
    #[serde(rename = "codex-memory")]
    CodexMemory,
}

/// One Markdown memory item stored on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryItem {
    /// Deterministic path-derived ID (`mem_<hex>`).
    pub id: String,
    /// Memory scope.
    pub scope: MemoryScope,
    /// Project directory when `scope == Project`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// File basename on disk (e.g. `use-bun-check.md`).
    #[serde(rename = "fileName", skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    /// Canonical absolute path to the Markdown file.
    #[serde(rename = "filePath", skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// Display title.
    pub title: String,
    /// Optional one-line description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Markdown body content.
    pub content: String,
    /// Inferred or explicit category.
    pub category: MemoryCategory,
    /// Filter tags.
    pub tags: Vec<String>,
    /// Whether this memory is actively injected into agent prompts.
    pub enabled: bool,
    /// Optional pin flag for priority ordering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// Optional origin marker (`"ai"`, `"imported"`, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional originating session ID.
    #[serde(rename = "sessionID", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Creation timestamp (Unix ms).
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Last modification timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// One discovered external instruction file (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExternalFile {
    /// Stable ID derived from file path.
    pub id: String,
    /// External file type.
    pub source: MemoryExternalSource,
    /// Global or project scope.
    pub scope: MemoryScope,
    /// Project directory for project-scoped instruction files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// Human-readable display title.
    pub title: String,
    /// Absolute file path on disk.
    pub path: String,
    /// UTF-8 file contents (bounded).
    pub content: String,
    /// Whether editing through the Memory UI is allowed.
    pub writable: bool,
    /// Last modified timestamp (Unix ms).
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
}

/// Response payload for Memory `snapshot` RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    /// Visible memory items.
    pub items: Vec<MemoryItem>,
    /// Project directories included in this snapshot.
    #[serde(rename = "projectDirectories")]
    pub project_directories: Vec<String>,
    /// Discovered external instruction files.
    #[serde(rename = "externalFiles")]
    pub external_files: Vec<MemoryExternalFile>,
}

/// Request payload for Memory `snapshot` RPC.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemorySnapshotInput {
    /// Optional scope filter.
    #[serde(default)]
    pub scope: Option<MemoryScope>,
    /// Optional project directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional flag to include all projects.
    #[serde(rename = "includeAllProjects", default)]
    pub include_all_projects: Option<bool>,
    /// Optional multi-tenant / user isolation namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Request payload for Memory `upsert` RPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryUpsertInput {
    /// Optional existing memory ID to update in place.
    #[serde(default)]
    pub id: Option<String>,
    /// Target scope.
    pub scope: MemoryScope,
    /// Optional target project directory.
    #[serde(default)]
    pub directory: Option<String>,
    /// Optional explicit Markdown filename.
    #[serde(rename = "fileName", default)]
    pub file_name: Option<String>,
    /// Memory title.
    pub title: String,
    /// Optional one-line description.
    #[serde(default)]
    pub description: Option<String>,
    /// Markdown body content.
    pub content: String,
    /// Optional category override.
    #[serde(default)]
    pub category: Option<MemoryCategory>,
    /// Optional tag list.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Optional enabled flag.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional pinned flag.
    #[serde(default)]
    pub pinned: Option<bool>,
    /// Optional source string.
    #[serde(default)]
    pub source: Option<String>,
    /// Optional originating session ID.
    #[serde(rename = "sessionID", default)]
    pub session_id: Option<String>,
    /// Optional multi-tenant / user isolation namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Request payload for Memory `toggle` RPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryToggleInput {
    /// Target memory ID.
    pub id: String,
    /// Optional new enabled value.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional new pinned value.
    #[serde(default)]
    pub pinned: Option<bool>,
    /// Optional multi-tenant / user isolation namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Request payload for Memory `remove` RPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRemoveInput {
    /// Target memory ID.
    pub id: String,
    /// Optional multi-tenant / user isolation namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// Request payload for Memory `saveExternalFile` RPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySaveExternalInput {
    /// Absolute path to an allowed instruction file.
    pub path: String,
    /// New file content.
    pub content: String,
}

/// Request payload for Memory `importExternal` RPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryImportExternalInput {
    /// Source Markdown file path.
    pub path: String,
    /// Destination memory scope.
    pub scope: MemoryScope,
    /// Optional destination project directory.
    #[serde(default)]
    pub directory: Option<String>,
}
