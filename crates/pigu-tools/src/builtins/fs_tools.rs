//! Built-in filesystem tools: `read`, `write`, `edit`, and `patch`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use pigu_schema::session::ToolOutputContent;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput, opt_str};

const MAX_READ_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_BINARY_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;
const DEFAULT_READ_LIMIT: usize = 500;

fn media_mime_for_path(path: &Path) -> Option<(&'static str, bool)> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)?;
    match ext.as_str() {
        "png" => Some(("image/png", true)),
        "jpg" | "jpeg" => Some(("image/jpeg", true)),
        "webp" => Some(("image/webp", true)),
        "gif" => Some(("image/gif", true)),
        "pdf" => Some(("application/pdf", false)),
        _ => None,
    }
}

/// Built-in `read` tool: reads a file (text, image, or PDF) or lists a directory with 1-based line numbers.
pub struct ReadTool;

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }

    fn description(&self) -> &'static str {
        "Read a file (text, image, or PDF) or list a directory from disk with 1-based line numbers. Supports optional `offset` (1-based start line) and `limit` (max lines)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "filePath": { "type": "string", "description": "Workspace-relative or absolute file/directory path" },
                "path": { "type": "string", "description": "Workspace-relative or absolute file/directory path" },
                "offset": { "type": "integer", "minimum": 1, "description": "1-based starting line number" },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of lines to return" }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let raw_path = opt_str(&input, "filePath")
            .or_else(|| opt_str(&input, "path"))
            .ok_or_else(|| {
                ToolError::InvalidInput("missing `path` (or `filePath`) string".to_owned())
            })?;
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
        let display = path.display().to_string();
        ctx.require_permission(
            "read",
            vec![display.clone()],
            vec![display.clone()],
            Some(json!({ "path": display })),
        )
        .await?;

        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| ToolError::Execution(format!("failed to read {}: {e}", path.display())))?;

        if meta.is_dir() {
            let mut entries = tokio::fs::read_dir(&path).await.map_err(|e| {
                ToolError::Execution(format!("failed to list {}: {e}", path.display()))
            })?;
            let mut names = Vec::new();
            while let Ok(Some(entry)) = entries.next_entry().await {
                let mut name = entry.file_name().to_string_lossy().into_owned();
                if entry.file_type().await.is_ok_and(|ft| ft.is_dir()) {
                    name.push('/');
                }
                names.push(name);
            }
            names.sort();
            let total = names.len();
            let start_idx = offset.saturating_sub(1).min(total);
            let end_idx = start_idx.saturating_add(limit).min(total);
            let rendered = names[start_idx..end_idx].join("\n");
            return Ok(ToolOutput::text_with_meta(
                rendered,
                json!({
                    "path": path.display().to_string(),
                    "isDirectory": true,
                    "totalEntries": total,
                }),
            ));
        }

        if let Some((mime, is_image)) = media_mime_for_path(&path) {
            let bytes = tokio::fs::read(&path).await.map_err(|e| {
                ToolError::Execution(format!("failed to read {}: {e}", path.display()))
            })?;
            if bytes.len() > MAX_BINARY_ATTACHMENT_BYTES {
                return Err(ToolError::Execution(format!(
                    "media file {} is too large ({} bytes, max {} bytes)",
                    path.display(),
                    bytes.len(),
                    MAX_BINARY_ATTACHMENT_BYTES
                )));
            }
            let encoded = BASE64.encode(&bytes);
            let label = format!("Read {} ({mime}, {} bytes).", path.display(), bytes.len());
            let media_part = if is_image {
                ToolOutputContent::Image {
                    mime: mime.to_owned(),
                    data: encoded,
                }
            } else {
                ToolOutputContent::File {
                    uri: format!("data:{mime};base64,{encoded}"),
                    mime: mime.to_owned(),
                    name: path.file_name().and_then(|n| n.to_str()).map(str::to_owned),
                }
            };
            return Ok(ToolOutput {
                content: vec![ToolOutputContent::Text { text: label }, media_part],
                metadata: Some(json!({
                    "path": path.display().to_string(),
                    "mime": mime,
                    "bytes": bytes.len(),
                })),
                suspend_turn: false,
            });
        }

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

        // Slice requested line range BEFORE enforcing the output byte cap so high offsets in large files work.
        let content = String::from_utf8_lossy(&bytes);
        let all_lines: Vec<&str> = content.lines().collect();
        let total_lines = all_lines.len();
        let start_idx = offset.saturating_sub(1).min(total_lines);
        let end_idx = start_idx.saturating_add(limit).min(total_lines);

        let mut rendered = String::new();
        let mut actual_end = start_idx;
        let mut byte_capped = false;
        for (idx, line) in all_lines[start_idx..end_idx].iter().enumerate() {
            let line_no = start_idx + idx + 1;
            let formatted = format!("{line_no:>5} | {line}\n");
            if rendered.len() + formatted.len() > MAX_READ_OUTPUT_BYTES {
                byte_capped = true;
                break;
            }
            rendered.push_str(&formatted);
            actual_end = line_no;
        }
        if actual_end < total_lines || byte_capped {
            let _ = writeln!(
                rendered,
                "... (showing lines {}-{actual_end} of {total_lines}{})",
                start_idx + 1,
                if byte_capped { ", byte-capped" } else { "" }
            );
        }
        Ok(ToolOutput::text_with_meta(
            rendered,
            json!({
                "path": path.display().to_string(),
                "totalLines": total_lines,
                "startLine": start_idx + 1,
                "endLine": actual_end,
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
                "content": { "type": "string", "description": "Full file content to write" },
                "filePath": { "type": "string", "description": "Alias for path" }
            },
            "required": ["path", "content"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let raw_path = opt_str(&input, "filePath")
            .or_else(|| opt_str(&input, "path"))
            .ok_or_else(|| {
                ToolError::InvalidInput("missing `path` (or `filePath`) string".to_owned())
            })?;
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

        let before = tokio::fs::read_to_string(&path).await.unwrap_or_default();
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&path, content.as_bytes()).await?;
        let filediff = build_file_diff_meta(&path, &ctx.cwd, &before, content);
        Ok(ToolOutput::text_with_meta(
            format!("Wrote {} bytes to {}", content.len(), path.display()),
            json!({
                "path": path.display().to_string(),
                "bytes": content.len(),
                "filediff": filediff,
                "files": [filediff],
            }),
        ))
    }
}

/// Built-in `edit` tool: exact string find-and-replace within a file (with CRLF/trimmed fallback and `FileDiff` metadata).
pub struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }

    fn description(&self) -> &'static str {
        "Replace exact text `oldString` (`old_string`) with `newString` (`new_string`) inside a file. Set `replaceAll: true` to replace every occurrence."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path to edit" },
                "oldString": { "type": "string", "description": "Exact existing text to replace" },
                "newString": { "type": "string", "description": "Replacement text" },
                "replaceAll": { "type": "boolean", "description": "Replace all occurrences instead of requiring uniqueness" },
                "filePath": { "type": "string", "description": "Alias for path" },
                "old_string": { "type": "string", "description": "Alias for oldString" },
                "new_string": { "type": "string", "description": "Alias for newString" },
                "replace_all": { "type": "boolean", "description": "Alias for replaceAll" }
            },
            "required": ["path", "oldString", "newString"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let raw_path = opt_str(&input, "filePath")
            .or_else(|| opt_str(&input, "path"))
            .ok_or_else(|| {
                ToolError::InvalidInput("missing `filePath`/`path` string".to_owned())
            })?;
        let old_str = input
            .get("oldString")
            .or_else(|| input.get("old_string"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::InvalidInput("missing `oldString`/`old_string`".to_owned())
            })?;
        let new_str = input
            .get("newString")
            .or_else(|| input.get("new_string"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ToolError::InvalidInput("missing `newString`/`new_string`".to_owned())
            })?;
        let replace_all = input
            .get("replaceAll")
            .or_else(|| input.get("replace_all"))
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

        let (updated, applied) = apply_flexible_edit(&existing, old_str, new_str, replace_all)
            .map_err(|reason| ToolError::Execution(format!("{reason} in {}", path.display())))?;

        tokio::fs::write(&path, updated.as_bytes()).await?;
        let filediff = build_file_diff_meta(&path, &ctx.cwd, &existing, &updated);
        Ok(ToolOutput::text_with_meta(
            format!("Applied {applied} edit(s) to {}", path.display()),
            json!({
                "path": path.display().to_string(),
                "replacements": applied,
                "filediff": filediff,
                "files": [filediff],
            }),
        ))
    }
}

fn apply_flexible_edit(
    existing: &str,
    old_str: &str,
    new_str: &str,
    replace_all: bool,
) -> Result<(String, usize), String> {
    if old_str.is_empty() {
        return Err("oldString must not be empty".to_owned());
    }

    // 1. Exact match.
    let count = existing.matches(old_str).count();
    if count > 0 {
        if count > 1 && !replace_all {
            return Err(format!(
                "oldString matched {count} times; provide more context or set replaceAll=true"
            ));
        }
        let updated = if replace_all {
            existing.replace(old_str, new_str)
        } else {
            existing.replacen(old_str, new_str, 1)
        };
        return Ok((updated, if replace_all { count } else { 1 }));
    }

    // 2. CRLF-normalized fallback.
    let uses_crlf = existing.contains("\r\n");
    if uses_crlf || old_str.contains("\r\n") {
        let norm_existing = existing.replace("\r\n", "\n");
        let norm_old = old_str.replace("\r\n", "\n");
        let norm_new = new_str.replace("\r\n", "\n");
        let norm_count = norm_existing.matches(&norm_old).count();
        if norm_count > 0 {
            if norm_count > 1 && !replace_all {
                return Err(format!(
                    "oldString matched {norm_count} times (after line-ending normalization); provide more context or set replaceAll=true"
                ));
            }
            let replaced = if replace_all {
                norm_existing.replace(&norm_old, &norm_new)
            } else {
                norm_existing.replacen(&norm_old, &norm_new, 1)
            };
            let restored = if uses_crlf {
                replaced.replace('\n', "\r\n")
            } else {
                replaced
            };
            return Ok((restored, if replace_all { norm_count } else { 1 }));
        }
    }

    // 3. Line-trimmed block match fallback (for indentation/trailing-space drift).
    let file_lines: Vec<&str> = existing.split('\n').collect();
    let old_norm = old_str.replace("\r\n", "\n");
    let needle_lines: Vec<&str> = old_norm.split('\n').map(str::trim).collect();
    let nlen = needle_lines.len();
    if nlen > 0 && nlen <= file_lines.len() {
        let mut match_starts = Vec::new();
        for start in 0..=(file_lines.len() - nlen) {
            let matches =
                (0..nlen).all(|offset| file_lines[start + offset].trim() == needle_lines[offset]);
            if matches {
                match_starts.push(start);
            }
        }
        if !match_starts.is_empty() {
            if match_starts.len() > 1 && !replace_all {
                return Err(format!(
                    "oldString matched {} times (whitespace-trimmed); provide more context or set replaceAll=true",
                    match_starts.len()
                ));
            }
            let replacement_lines: Vec<String> = new_str
                .replace("\r\n", "\n")
                .split('\n')
                .map(|l| {
                    if uses_crlf {
                        format!("{l}\r")
                    } else {
                        l.to_owned()
                    }
                })
                .collect();
            let mut out_lines: Vec<String> = Vec::with_capacity(file_lines.len());
            let mut cursor = 0usize;
            let mut applied = 0usize;
            for start in match_starts {
                if start < cursor {
                    continue;
                }
                for line in &file_lines[cursor..start] {
                    out_lines.push((*line).to_owned());
                }
                out_lines.extend(replacement_lines.iter().cloned());
                cursor = start + nlen;
                applied += 1;
                if !replace_all {
                    break;
                }
            }
            for line in &file_lines[cursor..] {
                out_lines.push((*line).to_owned());
            }
            return Ok((out_lines.join("\n"), applied));
        }
    }

    Err("oldString not found".to_owned())
}

fn build_file_diff_meta(path: &Path, cwd: &Path, before: &str, after: &str) -> Value {
    let rel = path
        .strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let before_lines: Vec<&str> = before.lines().collect();
    let after_lines: Vec<&str> = after.lines().collect();
    let mut prefix = 0usize;
    while prefix < before_lines.len()
        && prefix < after_lines.len()
        && before_lines[prefix] == after_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while prefix + suffix < before_lines.len()
        && prefix + suffix < after_lines.len()
        && before_lines[before_lines.len() - 1 - suffix]
            == after_lines[after_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let removed = &before_lines[prefix..before_lines.len() - suffix];
    let added = &after_lines[prefix..after_lines.len() - suffix];
    let mut unified = format!(
        "--- a/{rel}\n+++ b/{rel}\n@@ -{},{} +{},{} @@\n",
        prefix + 1,
        removed.len(),
        prefix + 1,
        added.len()
    );
    for line in removed {
        let _ = writeln!(unified, "-{line}");
    }
    for line in added {
        let _ = writeln!(unified, "+{line}");
    }
    let status = if before.is_empty() && !after.is_empty() {
        "added"
    } else if !before.is_empty() && after.is_empty() {
        "deleted"
    } else {
        "modified"
    };
    json!({
        "file": rel,
        "before": before,
        "after": after,
        "additions": added.len(),
        "deletions": removed.len(),
        "diff": unified,
        "patch": unified,
        "status": status,
    })
}

/// Built-in `patch` tool: applies either standard unified `patchText` (`*** Begin Patch`)
/// or structured multi-file `edits` atomically after validating all hunks.
pub struct PatchTool;

#[async_trait]
impl Tool for PatchTool {
    fn name(&self) -> &'static str {
        "patch"
    }

    fn description(&self) -> &'static str {
        "Apply a multi-file patch using `patchText` (`*** Begin Patch` / `*** Add File:` / `*** Update File:` / `*** Delete File:`) or structured `edits`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patchText": { "type": "string", "description": "Unified apply_patch text starting with `*** Begin Patch`" },
                "edits": {
                    "type": "array",
                    "description": "Ordered list of structured file replacements",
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
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        if let Some(patch_text) = input.get("patchText").and_then(Value::as_str) {
            return apply_unified_patch_text(patch_text, ctx).await;
        }

        let edits = input
            .get("edits")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                ToolError::InvalidInput("missing `patchText` or non-empty `edits` array".to_owned())
            })?;

        let mut resources = Vec::new();
        let mut parsed_edits = Vec::with_capacity(edits.len());
        for entry in edits {
            let p = opt_str(entry, "filePath")
                .or_else(|| opt_str(entry, "path"))
                .ok_or_else(|| ToolError::InvalidInput("edit entry missing `path`".to_owned()))?;
            let old = entry
                .get("oldString")
                .or_else(|| entry.get("old_string"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ToolError::InvalidInput("edit entry missing `old_string`".to_owned())
                })?;
            let new = entry
                .get("newString")
                .or_else(|| entry.get("new_string"))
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
        let mut originals: std::collections::BTreeMap<PathBuf, String> =
            std::collections::BTreeMap::new();
        let mut staged: std::collections::BTreeMap<PathBuf, String> =
            std::collections::BTreeMap::new();
        for (path, old, new) in &parsed_edits {
            let content = if let Some(buf) = staged.get(path) {
                buf.clone()
            } else {
                let raw = tokio::fs::read_to_string(path).await.map_err(|e| {
                    ToolError::Execution(format!("failed to read {}: {e}", path.display()))
                })?;
                originals.insert(path.clone(), raw.clone());
                raw
            };
            let (updated, _) =
                apply_flexible_edit(&content, old, new, false).map_err(|reason| {
                    ToolError::Execution(format!("{reason} in {}", path.display()))
                })?;
            staged.insert(path.clone(), updated);
        }

        let mut files_touched = Vec::with_capacity(staged.len());
        let mut file_diffs = Vec::with_capacity(staged.len());
        for (path, updated) in staged {
            let before = originals.get(&path).map_or("", String::as_str);
            tokio::fs::write(&path, updated.as_bytes()).await?;
            files_touched.push(path.display().to_string());
            file_diffs.push(build_file_diff_meta(&path, &ctx.cwd, before, &updated));
        }
        Ok(ToolOutput::text_with_meta(
            format!(
                "Patched {} file(s): {}",
                files_touched.len(),
                files_touched.join(", ")
            ),
            json!({ "files": file_diffs }),
        ))
    }
}

enum PatchOp {
    Add {
        path: PathBuf,
        content: String,
    },
    Delete {
        path: PathBuf,
    },
    Update {
        path: PathBuf,
        move_to: Option<PathBuf>,
        hunks: Vec<(String, String)>,
    },
}

async fn apply_unified_patch_text(patch_text: &str, ctx: &ToolContext) -> ToolResult<ToolOutput> {
    let owned_text = patch_text.replace("\r\n", "\n");
    let raw_lines: Vec<&str> = owned_text.lines().collect();
    let mut ops = Vec::new();
    let mut i = 0usize;
    while i < raw_lines.len() {
        let line = raw_lines[i];
        if let Some(rel) = line.strip_prefix("*** Add File:") {
            let path = ctx.resolve_path(rel.trim());
            i += 1;
            let mut body = Vec::new();
            while i < raw_lines.len() && !raw_lines[i].starts_with("*** ") {
                if let Some(added) = raw_lines[i].strip_prefix('+') {
                    body.push(added);
                }
                i += 1;
            }
            let content = if body.is_empty() {
                String::new()
            } else {
                format!("{}\n", body.join("\n"))
            };
            ops.push(PatchOp::Add { path, content });
        } else if let Some(rel) = line.strip_prefix("*** Delete File:") {
            let path = ctx.resolve_path(rel.trim());
            ops.push(PatchOp::Delete { path });
            i += 1;
        } else if let Some(rel) = line.strip_prefix("*** Update File:") {
            let path = ctx.resolve_path(rel.trim());
            i += 1;
            let mut move_to = None;
            if i < raw_lines.len()
                && let Some(dest) = raw_lines[i].strip_prefix("*** Move to:")
            {
                move_to = Some(ctx.resolve_path(dest.trim()));
                i += 1;
            }
            let mut hunks = Vec::new();
            let mut old_lines = Vec::new();
            let mut new_lines = Vec::new();
            let flush_hunk =
                |old_l: &mut Vec<&str>, new_l: &mut Vec<&str>, out: &mut Vec<(String, String)>| {
                    if !old_l.is_empty() || !new_l.is_empty() {
                        out.push((old_l.join("\n"), new_l.join("\n")));
                        old_l.clear();
                        new_l.clear();
                    }
                };
            while i < raw_lines.len() && !raw_lines[i].starts_with("*** ") {
                let l = raw_lines[i];
                if l.starts_with("@@") {
                    flush_hunk(&mut old_lines, &mut new_lines, &mut hunks);
                } else if let Some(rest) = l.strip_prefix(' ') {
                    old_lines.push(rest);
                    new_lines.push(rest);
                } else if let Some(rest) = l.strip_prefix('-') {
                    old_lines.push(rest);
                } else if let Some(rest) = l.strip_prefix('+') {
                    new_lines.push(rest);
                }
                i += 1;
            }
            flush_hunk(&mut old_lines, &mut new_lines, &mut hunks);
            ops.push(PatchOp::Update {
                path,
                move_to,
                hunks,
            });
        } else {
            i += 1;
        }
    }

    if ops.is_empty() {
        return Err(ToolError::InvalidInput(
            "patchText contained no file operations".to_owned(),
        ));
    }

    let resources: Vec<String> = ops
        .iter()
        .map(|op| match op {
            PatchOp::Add { path, .. } | PatchOp::Delete { path } | PatchOp::Update { path, .. } => {
                path.display().to_string()
            }
        })
        .collect();
    ctx.require_permission(
        "edit",
        resources.clone(),
        resources,
        Some(json!({ "opCount": ops.len() })),
    )
    .await?;

    let mut touched = Vec::new();
    let mut file_diffs = Vec::new();
    for op in ops {
        match op {
            PatchOp::Add { path, content } => {
                let before = tokio::fs::read_to_string(&path).await.unwrap_or_default();
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::write(&path, content.as_bytes()).await?;
                touched.push(path.display().to_string());
                file_diffs.push(build_file_diff_meta(&path, &ctx.cwd, &before, &content));
            }
            PatchOp::Delete { path } => {
                let before = tokio::fs::read_to_string(&path).await.unwrap_or_default();
                tokio::fs::remove_file(&path).await.map_err(|e| {
                    ToolError::Execution(format!("failed deleting {}: {e}", path.display()))
                })?;
                touched.push(path.display().to_string());
                file_diffs.push(build_file_diff_meta(&path, &ctx.cwd, &before, ""));
            }
            PatchOp::Update {
                path,
                move_to,
                hunks,
            } => {
                let original = tokio::fs::read_to_string(&path).await.map_err(|e| {
                    ToolError::Execution(format!("failed reading {}: {e}", path.display()))
                })?;
                let mut current = original.clone();
                for (old, new) in hunks {
                    if old.is_empty() {
                        current.push_str(&new);
                    } else {
                        let (next, _) =
                            apply_flexible_edit(&current, &old, &new, false).map_err(|reason| {
                                ToolError::Execution(format!("{reason} in {}", path.display()))
                            })?;
                        current = next;
                    }
                }
                let dest = move_to.as_ref().unwrap_or(&path);
                if let Some(parent) = dest.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                tokio::fs::write(dest, current.as_bytes()).await?;
                if move_to.is_some() && dest != &path {
                    let _ = tokio::fs::remove_file(&path).await;
                }
                touched.push(dest.display().to_string());
                file_diffs.push(build_file_diff_meta(dest, &ctx.cwd, &original, &current));
            }
        }
    }

    Ok(ToolOutput::text_with_meta(
        format!("Patched {} file(s): {}", touched.len(), touched.join(", ")),
        json!({ "files": file_diffs }),
    ))
}
