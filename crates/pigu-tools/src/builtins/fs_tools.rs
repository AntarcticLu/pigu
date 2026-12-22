//! Built-in filesystem tools: `read`, `write`, `edit`, and `patch`.

use std::fmt::Write as _;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput, req_str};

const MAX_READ_BYTES: usize = 256 * 1024;
const DEFAULT_READ_LIMIT: usize = 500;

/// Built-in `read` tool: reads a workspace file with 1-based line numbers and optional `offset`/`limit`.
pub struct ReadTool;

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }

    fn description(&self) -> &'static str {
        "Read a file from disk with 1-based line numbers. Supports optional `offset` (1-based start line) and `limit` (max lines)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative or absolute file path" },
                "offset": { "type": "integer", "minimum": 1, "description": "1-based starting line number" },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of lines to return" }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let raw_path = req_str(&input, "path")?;
        let offset = input
            .get("offset")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(1)
            .max(1);
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_READ_LIMIT)
            .clamp(1, 2_000);

        let path = ctx.resolve_path(raw_path);
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| ToolError::Execution(format!("failed to read {}: {e}", path.display())))?;

        if bytes.iter().take(4096).any(|&b| b == 0) {
            return Err(ToolError::Execution(format!(
                "cannot display binary file {} ({} bytes)",
                path.display(),
                bytes.len()
            )));
        }

        let truncated_bytes = bytes.len() > MAX_READ_BYTES;
        let slice = if truncated_bytes {
            &bytes[..MAX_READ_BYTES]
        } else {
            &bytes
        };
        let content = String::from_utf8_lossy(slice);
        let all_lines: Vec<&str> = content.lines().collect();
        let total_lines = all_lines.len();
        let start_idx = offset.saturating_sub(1).min(total_lines);
        let end_idx = start_idx.saturating_add(limit).min(total_lines);

        let mut rendered = String::new();
        for (idx, line) in all_lines[start_idx..end_idx].iter().enumerate() {
            let line_no = start_idx + idx + 1;
            let _ = writeln!(rendered, "{line_no:>5} | {line}");
        }
        if end_idx < total_lines || truncated_bytes {
            let _ = writeln!(
                rendered,
                "... (showing lines {}-{end_idx} of {total_lines}{})",
                start_idx + 1,
                if truncated_bytes { ", byte-capped" } else { "" }
            );
        }
        Ok(ToolOutput::text_with_meta(
            rendered,
            json!({
                "path": path.display().to_string(),
                "totalLines": total_lines,
                "startLine": start_idx + 1,
                "endLine": end_idx,
            }),
        ))
    }
}

/// Built-in `write` tool: creates or overwrites a file (creating parent directories as needed).
pub struct WriteTool;

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> &'static str {
        "write"
    }

    fn description(&self) -> &'static str {
        "Create or overwrite a file with UTF-8 content, creating parent directories automatically."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Target file path" },
                "content": { "type": "string", "description": "Full file content to write" }
            },
            "required": ["path", "content"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let raw_path = req_str(&input, "path")?;
        let content = input
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidInput("missing `content` string".to_owned()))?;
        let path = ctx.resolve_path(raw_path);
        let display = path.display().to_string();

        ctx.require_permission(
            "write",
            vec![display.clone()],
            vec![display.clone()],
            Some(json!({ "path": display, "bytes": content.len() })),
        )
        .await?;

        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&path, content.as_bytes()).await?;
        Ok(ToolOutput::text_with_meta(
            format!("Wrote {} bytes to {}", content.len(), path.display()),
            json!({ "path": path.display().to_string(), "bytes": content.len() }),
        ))
    }
}

/// Built-in `edit` tool: exact string find-and-replace within a file.
pub struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }

    fn description(&self) -> &'static str {
        "Replace exact text `old_string` with `new_string` inside a file. Set `replace_all: true` to replace every occurrence."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path to edit" },
                "old_string": { "type": "string", "description": "Exact existing text to replace" },
                "new_string": { "type": "string", "description": "Replacement text" },
                "replace_all": { "type": "boolean", "description": "Replace all occurrences instead of requiring uniqueness" }
            },
            "required": ["path", "old_string", "new_string"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let raw_path = req_str(&input, "path")?;
        let old_str = req_str(&input, "old_string")?;
        let new_str = input
            .get("new_string")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidInput("missing `new_string`".to_owned()))?;
        let replace_all = input
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let path = ctx.resolve_path(raw_path);
        let display = path.display().to_string();
        ctx.require_permission(
            "edit",
            vec![display.clone()],
            vec![display.clone()],
            Some(json!({ "path": display })),
        )
        .await?;

        let existing = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| ToolError::Execution(format!("failed to read {}: {e}", path.display())))?;
        let count = existing.matches(old_str).count();
        if count == 0 {
            return Err(ToolError::Execution(format!(
                "old_string not found in {}",
                path.display()
            )));
        }
        if count > 1 && !replace_all {
            return Err(ToolError::Execution(format!(
                "old_string matched {count} times in {}; provide more context or set replace_all=true",
                path.display()
            )));
        }

        let updated = if replace_all {
            existing.replace(old_str, new_str)
        } else {
            existing.replacen(old_str, new_str, 1)
        };
        tokio::fs::write(&path, updated.as_bytes()).await?;
        let applied = if replace_all { count } else { 1 };
        Ok(ToolOutput::text_with_meta(
            format!("Applied {applied} edit(s) to {}", path.display()),
            json!({ "path": path.display().to_string(), "replacements": applied }),
        ))
    }
}

/// Built-in `patch` tool: applies multi-file structured replacements atomically after validating all hunks.
pub struct PatchTool;

#[async_trait]
impl Tool for PatchTool {
    fn name(&self) -> &'static str {
        "patch"
    }

    fn description(&self) -> &'static str {
        "Apply a batch of exact text replacements across one or more files. Validates every hunk before writing any file."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "description": "Ordered list of file replacements",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": { "type": "string" },
                            "old_string": { "type": "string" },
                            "new_string": { "type": "string" }
                        },
                        "required": ["path", "old_string", "new_string"]
                    }
                }
            },
            "required": ["edits"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let edits = input
            .get("edits")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| ToolError::InvalidInput("missing non-empty `edits` array".to_owned()))?;

        let mut resources = Vec::new();
        let mut parsed_edits = Vec::with_capacity(edits.len());
        for entry in edits {
            let p = req_str(entry, "path")?;
            let old = req_str(entry, "old_string")?;
            let new = entry
                .get("new_string")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ToolError::InvalidInput("edit entry missing `new_string`".to_owned())
                })?;
            let resolved = ctx.resolve_path(p);
            resources.push(resolved.display().to_string());
            parsed_edits.push((resolved, old.to_owned(), new.to_owned()));
        }

        ctx.require_permission(
            "edit",
            resources.clone(),
            resources,
            Some(json!({ "editCount": parsed_edits.len() })),
        )
        .await?;

        // Validate and stage all edits in memory before touching disk.
        let mut staged: std::collections::BTreeMap<std::path::PathBuf, String> =
            std::collections::BTreeMap::new();
        for (path, old, new) in &parsed_edits {
            let content = if let Some(buf) = staged.get(path) {
                buf.clone()
            } else {
                tokio::fs::read_to_string(path).await.map_err(|e| {
                    ToolError::Execution(format!("failed to read {}: {e}", path.display()))
                })?
            };
            if !content.contains(old.as_str()) {
                return Err(ToolError::Execution(format!(
                    "patch hunk not found in {}",
                    path.display()
                )));
            }
            staged.insert(
                path.clone(),
                content.replacen(old.as_str(), new.as_str(), 1),
            );
        }

        let mut files_touched = Vec::with_capacity(staged.len());
        for (path, updated) in staged {
            tokio::fs::write(&path, updated.as_bytes()).await?;
            files_touched.push(path.display().to_string());
        }
        Ok(ToolOutput::text_with_meta(
            format!(
                "Patched {} file(s): {}",
                files_touched.len(),
                files_touched.join(", ")
            ),
            json!({ "files": files_touched }),
        ))
    }
}
