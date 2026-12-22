//! Built-in meta tools: `todo`, `question`, `memory_list`, `memory_save`, `memory_delete`, and `skill`.

use async_trait::async_trait;
use pigu_pty::skill::discover_skills;
use pigu_schema::form::{FormField, FormFieldOption};
use pigu_schema::memory::{MemoryCategory, MemoryScope, MemorySnapshotInput, MemoryUpsertInput};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::traits::{TodoItem, Tool, ToolContext, ToolOutput, opt_str, req_str};

/// Built-in `todo` tool: reads or updates the current session's structured task list.
pub struct TodoTool;

#[async_trait]
impl Tool for TodoTool {
    fn name(&self) -> &'static str {
        "todo"
    }

    fn description(&self) -> &'static str {
        "Read or update the session's structured todo checklist. Omit `items` to read current items; pass `items` to replace the list."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "description": "Updated ordered checklist",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string" },
                            "content": { "type": "string" },
                            "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"] },
                            "priority": { "type": "string", "enum": ["low", "medium", "high"] }
                        },
                        "required": ["id", "content", "status"]
                    }
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        if let Some(items_val) = input.get("items") {
            let items: Vec<TodoItem> = serde_json::from_value(items_val.clone())
                .map_err(|e| ToolError::InvalidInput(format!("invalid `items`: {e}")))?;
            ctx.todos.replace(&ctx.session_id, items.clone());
            let summary = serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".to_owned());
            return Ok(ToolOutput::text_with_meta(
                summary,
                json!({ "count": items.len() }),
            ));
        }

        let current = ctx.todos.list(&ctx.session_id);
        let summary = serde_json::to_string_pretty(&current).unwrap_or_else(|_| "[]".to_owned());
        Ok(ToolOutput::text_with_meta(
            summary,
            json!({ "count": current.len() }),
        ))
    }
}

/// Built-in `question` tool: creates an interactive session form and awaits user answers.
pub struct QuestionTool;

#[async_trait]
impl Tool for QuestionTool {
    fn name(&self) -> &'static str {
        "question"
    }

    fn description(&self) -> &'static str {
        "Ask the user one or more structured clarifying questions via an interactive UI form and return their answers."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": { "type": "string" },
                "description": { "type": "string" },
                "questions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "label": { "type": "string" },
                            "type": { "type": "string", "enum": ["text", "select", "multiselect", "confirm"] },
                            "required": { "type": "boolean" },
                            "options": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "value": { "type": "string" },
                                        "label": { "type": "string" },
                                        "description": { "type": "string" }
                                    },
                                    "required": ["value", "label"]
                                }
                            }
                        },
                        "required": ["name", "label"]
                    }
                }
            },
            "required": ["questions"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let Some(prompter) = &ctx.form_prompter else {
            return Err(ToolError::Execution(
                "interactive question UI is not available in this context".to_owned(),
            ));
        };
        let raw_questions = input
            .get("questions")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                ToolError::InvalidInput("missing non-empty `questions` array".to_owned())
            })?;

        let mut fields = Vec::with_capacity(raw_questions.len());
        for q in raw_questions {
            let name = req_str(q, "name")?.to_owned();
            let label = req_str(q, "label")?.to_owned();
            let field_type = opt_str(q, "type").unwrap_or("text").to_owned();
            let required = q.get("required").and_then(Value::as_bool).unwrap_or(true);
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|o| {
                            Some(FormFieldOption {
                                value: o.get("value")?.as_str()?.to_owned(),
                                label: o.get("label")?.as_str()?.to_owned(),
                                description: o
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            fields.push(FormField {
                name,
                label,
                field_type,
                description: opt_str(q, "description").map(ToOwned::to_owned),
                required,
                options,
                default: q.get("default").cloned(),
            });
        }

        let answers = prompter
            .prompt(
                &ctx.session_id,
                opt_str(&input, "title").map(ToOwned::to_owned),
                opt_str(&input, "description").map(ToOwned::to_owned),
                fields,
                ctx.cancel.clone(),
            )
            .await?;
        let text = serde_json::to_string_pretty(&answers).unwrap_or_else(|_| "{}".to_owned());
        Ok(ToolOutput::text_with_meta(text, answers))
    }
}

/// Built-in `memory_list` tool: lists persisted global + project visual markdown memories.
pub struct MemoryListTool;

#[async_trait]
impl Tool for MemoryListTool {
    fn name(&self) -> &'static str {
        "memory_list"
    }

    fn description(&self) -> &'static str {
        "List persisted Pigu user preferences, project conventions, architecture notes, and references."
    }

    fn parameters_schema(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(&self, _input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let store = ctx.memory.clone();
        let loc_dir = ctx.cwd.display().to_string();
        let snapshot = tokio::task::spawn_blocking(move || {
            store.snapshot(&loc_dir, &MemorySnapshotInput::default())
        })
        .await
        .map_err(|e| ToolError::Execution(format!("memory snapshot failed: {e}")))?
        .map_err(|e| ToolError::Execution(e.to_string()))?;

        let text =
            serde_json::to_string_pretty(&snapshot.items).unwrap_or_else(|_| "[]".to_owned());
        Ok(ToolOutput::text_with_meta(
            text,
            json!({ "count": snapshot.items.len() }),
        ))
    }
}

/// Built-in `memory_save` tool: creates or updates a persistent markdown memory entry.
pub struct MemorySaveTool;

#[async_trait]
impl Tool for MemorySaveTool {
    fn name(&self) -> &'static str {
        "memory_save"
    }

    fn description(&self) -> &'static str {
        "Persist a concise long-term memory entry (global or project scope) into Pigu's markdown memory store."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "scope": { "type": "string", "enum": ["global", "project"] },
                "title": { "type": "string" },
                "content": { "type": "string" },
                "category": { "type": "string", "enum": ["preference", "architecture", "convention", "reference", "context"] },
                "tags": { "type": "array", "items": { "type": "string" } },
                "pinned": { "type": "boolean" }
            },
            "required": ["title", "content"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let scope = match opt_str(&input, "scope") {
            Some("global") => MemoryScope::Global,
            _ => MemoryScope::Project,
        };
        let category = match opt_str(&input, "category") {
            Some("preference") => Some(MemoryCategory::Preference),
            Some("architecture") => Some(MemoryCategory::Architecture),
            Some("convention") => Some(MemoryCategory::Convention),
            Some("reference") => Some(MemoryCategory::Reference),
            Some("context") => Some(MemoryCategory::Context),
            _ => None,
        };
        let tags = input.get("tags").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect()
        });
        let loc_dir = ctx.cwd.display().to_string();
        let req = MemoryUpsertInput {
            id: opt_str(&input, "id").map(ToOwned::to_owned),
            scope,
            directory: (scope == MemoryScope::Project).then(|| loc_dir.clone()),
            file_name: None,
            title: req_str(&input, "title")?.to_owned(),
            description: opt_str(&input, "description").map(ToOwned::to_owned),
            content: req_str(&input, "content")?.to_owned(),
            category,
            tags,
            enabled: Some(true),
            pinned: input.get("pinned").and_then(Value::as_bool),
            source: Some("ai".to_owned()),
            session_id: Some(ctx.session_id.clone()),
        };
        let store = ctx.memory.clone();
        let entry = tokio::task::spawn_blocking(move || store.upsert(&loc_dir, &req))
            .await
            .map_err(|e| ToolError::Execution(format!("memory save failed: {e}")))?
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        Ok(ToolOutput::text_with_meta(
            format!("Saved memory `{}` ({}).", entry.title, entry.id),
            serde_json::to_value(&entry).unwrap_or(Value::Null),
        ))
    }
}

/// Built-in `memory_delete` tool: removes a persisted memory entry by ID.
pub struct MemoryDeleteTool;

#[async_trait]
impl Tool for MemoryDeleteTool {
    fn name(&self) -> &'static str {
        "memory_delete"
    }

    fn description(&self) -> &'static str {
        "Delete a persisted memory entry by `id`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" }
            },
            "required": ["id"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let id = req_str(&input, "id")?.to_owned();
        let store = ctx.memory.clone();
        let deleted = tokio::task::spawn_blocking(move || store.remove(&id))
            .await
            .map_err(|e| ToolError::Execution(format!("memory delete failed: {e}")))?
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        Ok(ToolOutput::text_with_meta(
            if deleted {
                "Memory deleted."
            } else {
                "Memory entry not found."
            },
            json!({ "deleted": deleted }),
        ))
    }
}

/// Built-in `skill` tool: reads full instructions of a discovered `SKILL.md` by skill ID or name.
pub struct SkillTool;

#[async_trait]
impl Tool for SkillTool {
    fn name(&self) -> &'static str {
        "skill"
    }

    fn description(&self) -> &'static str {
        "Load the complete `SKILL.md` instructions for an installed Pigu skill by `id` (or list available skills if `id` is omitted)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Skill ID or name to activate" }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let cwd = ctx.cwd.clone();
        let cfg = ctx.skill_config.clone();
        let skills = tokio::task::spawn_blocking(move || discover_skills(&cwd, &cfg))
            .await
            .map_err(|e| ToolError::Execution(format!("skill discovery failed: {e}")))?
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let Some(target) = opt_str(&input, "id") else {
            let listing = skills
                .iter()
                .map(|s| format!("- `{}`: {}", s.id, s.description.as_deref().unwrap_or("")))
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(ToolOutput::text_with_meta(
                listing,
                json!({ "count": skills.len() }),
            ));
        };

        let found = skills
            .iter()
            .find(|s| s.id.eq_ignore_ascii_case(target) || s.name.eq_ignore_ascii_case(target))
            .ok_or_else(|| ToolError::NotFound(format!("skill `{target}`")))?;

        let content = if found.content.is_empty() {
            tokio::fs::read_to_string(&found.path).await.map_err(|e| {
                ToolError::Execution(format!("failed reading skill {}: {e}", found.path))
            })?
        } else {
            found.content.clone()
        };
        Ok(ToolOutput::text_with_meta(
            content,
            json!({ "id": found.id, "name": found.name, "path": found.path }),
        ))
    }
}
