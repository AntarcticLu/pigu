//! Skill discovery and metadata schemas.

use serde::{Deserialize, Serialize};

/// One discovered skill returned by `GET /api/skill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    /// Unique skill identifier (derived from directory or file stem).
    pub id: String,
    /// Display name from frontmatter or fallback ID.
    pub name: String,
    /// Optional description from frontmatter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional auto-invoke preference (`false` when `disable-model-invocation` is enabled).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub autoinvoke: Option<bool>,
    /// Absolute path to the `SKILL.md` or `.md` file.
    pub path: String,
    /// Markdown body content with frontmatter stripped.
    pub content: String,
}
