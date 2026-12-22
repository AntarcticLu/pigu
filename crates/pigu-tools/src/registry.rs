//! Dynamic tool registry combining built-in tools, top-level VS Code bridge tools, and live MCP tools.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use pigu_providers::ToolDefinition;
use serde_json::Value;

use crate::builtins::all_builtin_tools;
use crate::error::{ToolError, ToolResult};
use crate::mcp::McpManager;
use crate::traits::{Tool, ToolContext, ToolOutput};
use crate::vscode::{all_vscode_tools, default_bridge_config_path, read_bridge_config};

/// Central tool catalog resolved per session step.
#[derive(Clone)]
pub struct ToolRegistry {
    builtins: Arc<RwLock<BTreeMap<String, Arc<dyn Tool>>>>,
    vscode_tools: Arc<BTreeMap<String, Arc<dyn Tool>>>,
    mcp: McpManager,
}

impl ToolRegistry {
    /// Builds the standard Pigu tool registry wired to `mcp`.
    #[must_use]
    pub fn with_defaults(mcp: McpManager) -> Self {
        let mut builtins = BTreeMap::new();
        for tool in all_builtin_tools() {
            builtins.insert(tool.name().to_owned(), tool);
        }
        let mut vscode_tools = BTreeMap::new();
        for tool in all_vscode_tools() {
            vscode_tools.insert(tool.name().to_owned(), tool);
        }
        Self {
            builtins: Arc::new(RwLock::new(builtins)),
            vscode_tools: Arc::new(vscode_tools),
            mcp,
        }
    }

    /// Registers an additional custom tool (e.g. Phase 3 `SubAgent` / Team tools or test tools).
    pub fn register_tool(&self, tool: Arc<dyn Tool>) {
        if let Ok(mut guard) = self.builtins.write() {
            guard.insert(tool.name().to_owned(), tool);
        }
    }

    /// Reference to the managed MCP client pool.
    #[must_use]
    pub fn mcp(&self) -> &McpManager {
        &self.mcp
    }

    /// Collects all tool definitions available for a session step.
    ///
    /// Automatically omits `vscode_*` tools in headless environments (no `bridge.json`) and in
    /// delegated child sessions (`!is_top_level_session`).
    pub async fn definitions_for(&self, ctx: &ToolContext) -> Vec<ToolDefinition> {
        let mut defs: Vec<ToolDefinition> = self
            .builtins
            .read()
            .map(|guard| guard.values().map(|t| t.definition()).collect())
            .unwrap_or_default();

        if ctx.is_top_level_session
            && read_bridge_config(&default_bridge_config_path(&ctx.home_dir)).is_some()
        {
            defs.extend(self.vscode_tools.values().map(|t| t.definition()));
        }

        for mcp_tool in self.mcp.export_tools().await {
            defs.push(mcp_tool.definition());
        }
        defs
    }

    /// Resolves and executes one tool call by name.
    pub async fn execute(
        &self,
        name: &str,
        input: Value,
        ctx: &ToolContext,
    ) -> ToolResult<ToolOutput> {
        let builtin = self
            .builtins
            .read()
            .ok()
            .and_then(|guard| guard.get(name).cloned());
        if let Some(tool) = builtin {
            return tool.execute(input, ctx).await;
        }
        if let Some(tool) = self.vscode_tools.get(name) {
            return tool.execute(input, ctx).await;
        }
        for mcp_tool in self.mcp.export_tools().await {
            if mcp_tool.name() == name {
                return mcp_tool.execute(input, ctx).await;
            }
        }
        Err(ToolError::NotFound(name.to_owned()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pigu_pty::memory::{MemoryStore, MemoryStoreConfig};
    use pigu_pty::skill::SkillDiscoveryConfig;
    use serde_json::json;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::traits::TodoStore;

    fn test_ctx(dir: &TempDir) -> ToolContext {
        ToolContext {
            session_id: "ses_test".into(),
            project_id: "proj_test".into(),
            cwd: dir.path().to_path_buf(),
            is_top_level_session: true,
            home_dir: dir.path().join("home"),
            memory: MemoryStore::new(MemoryStoreConfig {
                data_dir: dir.path().join("data"),
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
            }),
            skill_config: SkillDiscoveryConfig {
                home_dir: dir.path().join("home"),
                config_dir: dir.path().join("config"),
            },
            todos: TodoStore::new(),
            http_client: reqwest::Client::new(),
            permission_checker: None,
            form_prompter: None,
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn exercises_write_read_edit_glob_grep_shell_memory_and_todo() {
        let dir = TempDir::new().unwrap();
        let ctx = test_ctx(&dir);
        let registry = ToolRegistry::with_defaults(McpManager::new());

        // Write -> Read -> Edit -> Glob -> Grep
        registry
            .execute(
                "write",
                json!({ "path": "src/demo.rs", "content": "fn main() {\n    println!(\"v1\");\n}\n" }),
                &ctx,
            )
            .await
            .unwrap();
        let read_out = registry
            .execute("read", json!({ "path": "src/demo.rs" }), &ctx)
            .await
            .unwrap();
        assert!(read_out.as_combined_text().contains("println!(\"v1\")"));

        registry
            .execute(
                "edit",
                json!({ "path": "src/demo.rs", "old_string": "v1", "new_string": "v2" }),
                &ctx,
            )
            .await
            .unwrap();

        let glob_out = registry
            .execute("glob", json!({ "pattern": "**/*.rs" }), &ctx)
            .await
            .unwrap();
        assert!(glob_out.as_combined_text().contains("src/demo.rs"));

        let grep_out = registry
            .execute("grep", json!({ "pattern": "v2" }), &ctx)
            .await
            .unwrap();
        assert!(grep_out.as_combined_text().contains("src/demo.rs:2"));

        // Shell
        let sh_out = registry
            .execute("shell", json!({ "command": "echo rust-tools-ok" }), &ctx)
            .await
            .unwrap();
        assert!(sh_out.as_combined_text().contains("rust-tools-ok"));

        // Memory + Todo
        registry
            .execute(
                "memory_save",
                json!({ "scope": "global", "title": "Rule", "content": "Always run clippy" }),
                &ctx,
            )
            .await
            .unwrap();
        let mem_list = registry
            .execute("memory_list", json!({}), &ctx)
            .await
            .unwrap();
        assert!(mem_list.as_combined_text().contains("Always run clippy"));

        registry
            .execute(
                "todo",
                json!({ "items": [{ "id": "1", "content": "Finish Phase 2", "status": "in_progress" }] }),
                &ctx,
            )
            .await
            .unwrap();
        let todo_read = registry.execute("todo", json!({}), &ctx).await.unwrap();
        assert!(todo_read.as_combined_text().contains("Finish Phase 2"));
    }
}
