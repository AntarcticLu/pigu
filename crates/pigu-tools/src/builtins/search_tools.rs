//! Native Rust `.gitignore`-aware `glob` and `grep` search tools (`ignore` + `globset` + `regex`).

use async_trait::async_trait;
use globset::Glob;
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput, opt_str, req_str};

const MAX_GLOB_RESULTS: usize = 200;
const MAX_GREP_MATCHES: usize = 200;

/// Built-in `glob` tool: fast `.gitignore`-aware file pattern matcher.
pub struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &'static str {
        "glob"
    }

    fn description(&self) -> &'static str {
        "Find files matching a glob pattern (e.g. `**/*.rs`, `src/**/*.ts`) respecting `.gitignore`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob pattern to match relative paths" },
                "path": { "type": "string", "description": "Optional base directory relative to workspace" }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let pattern = req_str(&input, "pattern")?.to_owned();
        let base_dir =
            opt_str(&input, "path").map_or_else(|| ctx.cwd.clone(), |p| ctx.resolve_path(p));
        let display = base_dir.display().to_string();
        ctx.require_permission("glob", vec![display.clone()], vec![display], None)
            .await?;

        let matcher = Glob::new(&pattern)
            .map_err(|e| ToolError::InvalidInput(format!("invalid glob `{pattern}`: {e}")))?
            .compile_matcher();

        let matched_paths = tokio::task::spawn_blocking(move || {
            let mut results = Vec::new();
            let walker = WalkBuilder::new(&base_dir)
                .hidden(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .build();

            for entry in walker.flatten() {
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&base_dir)
                    .unwrap_or_else(|_| entry.path());
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if matcher.is_match(&rel_str)
                    || entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| matcher.is_match(name))
                {
                    results.push(rel_str);
                    if results.len() >= MAX_GLOB_RESULTS {
                        break;
                    }
                }
            }
            results.sort();
            results
        })
        .await
        .map_err(|e| ToolError::Execution(format!("glob task failed: {e}")))?;

        let count = matched_paths.len();
        let text = if matched_paths.is_empty() {
            "No files matched.".to_owned()
        } else {
            matched_paths.join("\n")
        };
        Ok(ToolOutput::text_with_meta(
            text,
            json!({ "count": count, "truncated": count >= MAX_GLOB_RESULTS }),
        ))
    }
}

/// Built-in `grep` tool: fast `.gitignore`-aware regex content search.
pub struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> &'static str {
        "Search file contents using a regular expression, respecting `.gitignore`. Supports optional `path`, `include` glob, and `case_insensitive`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression pattern to search for" },
                "path": { "type": "string", "description": "Optional directory or file path relative to workspace" },
                "include": { "type": "string", "description": "Optional filename glob filter (e.g. `*.rs`)" },
                "case_insensitive": { "type": "boolean", "description": "Perform case-insensitive matching" }
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let pattern = req_str(&input, "pattern")?.to_owned();
        let base_dir =
            opt_str(&input, "path").map_or_else(|| ctx.cwd.clone(), |p| ctx.resolve_path(p));
        let display = base_dir.display().to_string();
        ctx.require_permission("grep", vec![display.clone()], vec![display], None)
            .await?;
        let case_insensitive = input
            .get("case_insensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let include_matcher = match opt_str(&input, "include") {
            Some(glob_str) => Some(
                Glob::new(glob_str)
                    .map_err(|e| ToolError::InvalidInput(format!("invalid include glob: {e}")))?
                    .compile_matcher(),
            ),
            None => None,
        };

        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(case_insensitive)
            .build()
            .map_err(|e| ToolError::InvalidInput(format!("invalid regex `{pattern}`: {e}")))?;

        let hits = tokio::task::spawn_blocking(move || {
            let mut results = Vec::new();
            let walker = WalkBuilder::new(&base_dir)
                .hidden(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .build();

            for entry in walker.flatten() {
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }
                if let Some(inc) = &include_matcher {
                    let fname = entry.file_name().to_string_lossy();
                    let rel = entry
                        .path()
                        .strip_prefix(&base_dir)
                        .unwrap_or_else(|_| entry.path())
                        .to_string_lossy()
                        .replace('\\', "/");
                    if !inc.is_match(fname.as_ref()) && !inc.is_match(&rel) {
                        continue;
                    }
                }
                let Ok(bytes) = std::fs::read(entry.path()) else {
                    continue;
                };
                // Skip binary or huge files (>2 MiB)
                if bytes.len() > 2 * 1024 * 1024 || bytes.iter().take(2048).any(|&b| b == 0) {
                    continue;
                }
                let content = String::from_utf8_lossy(&bytes);
                let rel_display = entry
                    .path()
                    .strip_prefix(&base_dir)
                    .unwrap_or_else(|_| entry.path())
                    .to_string_lossy()
                    .replace('\\', "/");

                for (idx, line) in content.lines().enumerate() {
                    if regex.is_match(line) {
                        results.push(format!("{rel_display}:{}: {}", idx + 1, line.trim_end()));
                        if results.len() >= MAX_GREP_MATCHES {
                            return results;
                        }
                    }
                }
            }
            results
        })
        .await
        .map_err(|e| ToolError::Execution(format!("grep task failed: {e}")))?;

        let count = hits.len();
        let text = if hits.is_empty() {
            "No matches found.".to_owned()
        } else {
            hits.join("\n")
        };
        Ok(ToolOutput::text_with_meta(
            text,
            json!({ "matches": count, "truncated": count >= MAX_GREP_MATCHES }),
        ))
    }
}
