//! Dynamic tool registry combining built-in tools, host tools, SDK callback tools, and live MCP tools.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use pigu_providers::ToolDefinition;
use serde_json::Value;

use crate::builtins::all_builtin_tools;
use crate::error::{ToolError, ToolResult};
use crate::mcp::McpManager;
use crate::traits::{Tool, ToolContext, ToolOutput};

#[derive(Clone)]
struct SdkRegisteredTool {
    tool: Arc<dyn Tool>,
    session_id: Option<String>,
    owner_id: Option<String>,
}

/// Central tool catalog resolved per session step.
#[derive(Clone)]
pub struct ToolRegistry {
    builtins: Arc<RwLock<BTreeMap<String, Arc<dyn Tool>>>>,
    host_tools: Arc<RwLock<BTreeMap<String, Arc<dyn Tool>>>>,
    sdk_tools: Arc<RwLock<BTreeMap<String, SdkRegisteredTool>>>,
    mcp: McpManager,
}

impl ToolRegistry {
    /// Builds an empty tool registry containing zero built-in host filesystem/shell tools,
    /// intended for embedded server hosts that register only explicit native tools and/or MCP tools.
    #[must_use]
    pub fn empty(mcp: McpManager) -> Self {
        Self {
            builtins: Arc::new(RwLock::new(BTreeMap::new())),
            host_tools: Arc::new(RwLock::new(BTreeMap::new())),
            sdk_tools: Arc::new(RwLock::new(BTreeMap::new())),
            mcp,
        }
    }

    /// Builds the standard Pigu tool registry wired to `mcp`.
    #[must_use]
    pub fn with_defaults(mcp: McpManager) -> Self {
        let mut builtins = BTreeMap::new();
        for tool in all_builtin_tools() {
            builtins.insert(tool.name().to_owned(), tool);
        }
        Self {
            builtins: Arc::new(RwLock::new(builtins)),
            host_tools: Arc::new(RwLock::new(BTreeMap::new())),
            sdk_tools: Arc::new(RwLock::new(BTreeMap::new())),
            mcp,
        }
    }

    /// Registers an additional built-in/extension tool (e.g. `SubAgent` / Team tools or test tools).
    pub fn register_tool(&self, tool: Arc<dyn Tool>) {
        if let Ok(mut guard) = self.builtins.write() {
            guard.insert(tool.name().to_owned(), tool);
        }
    }

    /// Registers a host-provided native Rust tool (e.g. domain tools injected by an embedded server).
    ///
    /// Host tools are treated on par with SDK/MCP tools under `ToolProfile::Chat` and can be
    /// selectively allowlisted under `ToolProfile::None`, while still never overriding server-blocked
    /// host-privileged tool names.
    pub fn register_host_tool(&self, tool: Arc<dyn Tool>) {
        if let Ok(mut guard) = self.host_tools.write() {
            guard.insert(tool.name().to_owned(), tool);
        }
    }

    /// Returns `true` if `name` is registered as an embedded host native tool.
    #[must_use]
    pub fn is_host_tool(&self, name: &str) -> bool {
        self.host_tools
            .read()
            .is_ok_and(|guard| guard.contains_key(name))
    }

    /// Returns `true` if `name` is already registered as a built-in tool.
    #[must_use]
    pub fn has_builtin(&self, name: &str) -> bool {
        self.builtins
            .read()
            .is_ok_and(|guard| guard.contains_key(name))
    }

    /// Registers or replaces an externally driven SDK callback tool (optionally scoped to one session/owner).
    pub fn register_sdk_tool(
        &self,
        tool: Arc<dyn Tool>,
        session_id: Option<String>,
        owner_id: Option<String>,
    ) {
        if let Ok(mut guard) = self.sdk_tools.write() {
            guard.insert(
                tool.name().to_owned(),
                SdkRegisteredTool {
                    tool,
                    session_id,
                    owner_id,
                },
            );
        }
    }

    /// Removes a previously registered SDK callback tool by name.
    #[must_use]
    pub fn unregister_sdk_tool(&self, name: &str) -> bool {
        self.sdk_tools
            .write()
            .is_ok_and(|mut guard| guard.remove(name).is_some())
    }

    /// Removes all SDK callback tools registered under `owner_id`, returning removed tool names.
    #[must_use]
    pub fn unregister_sdk_tools_by_owner(&self, owner_id: &str) -> Vec<String> {
        let Ok(mut guard) = self.sdk_tools.write() else {
            return Vec::new();
        };
        let to_remove: Vec<String> = guard
            .iter()
            .filter(|(_, entry)| entry.owner_id.as_deref() == Some(owner_id))
            .map(|(name, _)| name.clone())
            .collect();
        for name in &to_remove {
            guard.remove(name);
        }
        to_remove
    }

    /// Returns `true` if `name` is an active SDK-registered callback tool.
    #[must_use]
    pub fn is_sdk_tool(&self, name: &str) -> bool {
        self.sdk_tools
            .read()
            .is_ok_and(|guard| guard.contains_key(name))
    }

    /// Reference to the managed MCP client pool.
    #[must_use]
    pub fn mcp(&self) -> &McpManager {
        &self.mcp
    }

    /// Collects all tool definitions available for a session step.
    pub async fn definitions_for(&self, ctx: &ToolContext) -> Vec<ToolDefinition> {
        let mut defs: Vec<ToolDefinition> = self
            .builtins
            .read()
            .map(|guard| guard.values().map(|t| t.definition()).collect())
            .unwrap_or_default();

        if let Ok(guard) = self.host_tools.read() {
            defs.extend(guard.values().map(|t| t.definition()));
        }

        if let Ok(guard) = self.sdk_tools.read() {
            for entry in guard.values() {
                if entry.session_id.is_none()
                    || entry.session_id.as_deref() == Some(ctx.session_id.as_str())
                {
                    defs.push(entry.tool.definition());
                }
            }
        }

        for mcp_tool in self.mcp.export_tools().await {
            defs.push(mcp_tool.definition());
        }
        defs
    }

    /// Resolves and executes one tool call by name (accepting `"todo"` as an alias for `"todowrite"`).
    pub async fn execute(
        &self,
        name: &str,
        input: Value,
        ctx: &ToolContext,
    ) -> ToolResult<ToolOutput> {
        let lookup_name = if name == "todo" { "todowrite" } else { name };
        let builtin = self
            .builtins
            .read()
            .ok()
            .and_then(|guard| guard.get(lookup_name).cloned());
        if let Some(tool) = builtin {
            return tool.execute(input, ctx).await;
        }
        let host_tool = self
            .host_tools
            .read()
            .ok()
            .and_then(|guard| guard.get(name).cloned());
        if let Some(tool) = host_tool {
            return tool.execute(input, ctx).await;
        }
        let sdk_tool = self.sdk_tools.read().ok().and_then(|guard| {
            guard.get(name).and_then(|entry| {
                (entry.session_id.is_none()
                    || entry.session_id.as_deref() == Some(ctx.session_id.as_str()))
                .then(|| Arc::clone(&entry.tool))
            })
        });
        if let Some(tool) = sdk_tool {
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
            session_metadata: None,
            turn_metadata: None,
            extensions: Arc::new(crate::traits::ToolExtensions::new()),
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

    #[tokio::test]
    async fn empty_registry_excludes_builtins_and_executes_host_tools() {
        struct CustomHostTool;
        #[async_trait::async_trait]
        impl Tool for CustomHostTool {
            fn name(&self) -> &'static str {
                "pipenet_query"
            }
            fn description(&self) -> &'static str {
                "Custom domain query"
            }
            fn parameters_schema(&self) -> Value {
                json!({ "type": "object", "properties": {} })
            }
            async fn execute(&self, _input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
                let tag = ctx.extension::<String>().map_or("none", String::as_str);
                Ok(ToolOutput::text(format!("host:{tag}")))
            }
        }

        let dir = TempDir::new().unwrap();
        let mut ctx = test_ctx(&dir);
        ctx.extensions = Arc::new(crate::traits::ToolExtensions::new().with("orgA".to_owned()));

        let registry = ToolRegistry::empty(McpManager::new());
        assert!(!registry.has_builtin("bash"));
        assert!(!registry.has_builtin("read"));
        assert_eq!(registry.definitions_for(&ctx).await.len(), 0);

        registry.register_host_tool(Arc::new(CustomHostTool));
        assert!(registry.is_host_tool("pipenet_query"));
        assert!(!registry.has_builtin("pipenet_query"));

        let defs = registry.definitions_for(&ctx).await;
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].name, "pipenet_query");

        let out = registry
            .execute("pipenet_query", json!({}), &ctx)
            .await
            .unwrap();
        assert_eq!(out.as_combined_text(), "host:orgA");
    }
}
