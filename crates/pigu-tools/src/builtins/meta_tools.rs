//! Built-in meta tools: `todo`, `question`, `memory_list`, `memory_save`, `memory_delete`, and `skill`.

use async_trait::async_trait;
use pigu_pty::skill::discover_skills;
use pigu_schema::form::{FormField, FormFieldOption};
use pigu_schema::memory::{MemoryCategory, MemoryScope, MemorySnapshotInput, MemoryUpsertInput};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::traits::{TodoItem, Tool, ToolContext, ToolOutput, opt_str, req_str};

/// Built-in `todowrite` tool (with `"todo"` alias): reads or updates the current session's structured task list.
pub struct TodoTool;

#[async_trait]
impl Tool for TodoTool {
    fn name(&self) -> &'static str {
        "todowrite"
    }

    fn description(&self) -> &'static str {
        "Create or update the structured todo checklist for the current session. Pass `todos` (or `items`) to replace the list; omit to read current items."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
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
                        "required": ["content", "status"]
                    }
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        if let Some(items_val) = input.get("todos").or_else(|| input.get("items")) {
            let raw_arr = items_val
                .as_array()
                .ok_or_else(|| ToolError::InvalidInput("`todos` must be an array".to_owned()))?;
            let mut items = Vec::with_capacity(raw_arr.len());
            for (idx, entry) in raw_arr.iter().enumerate() {
                let content = entry
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let status = entry
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("pending")
                    .to_owned();
                let id = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(|| format!("todo_{}", idx + 1), ToOwned::to_owned);
                let priority = entry
                    .get("priority")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                items.push(TodoItem {
                    id,
                    content,
                    status,
                    priority,
                });
            }
            ctx.todos.replace(&ctx.session_id, items.clone());
            let summary = serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".to_owned());
            return Ok(ToolOutput::text_with_meta(
                summary,
                json!({ "todos": items, "count": items.len() }),
            ));
        }

        let current = ctx.todos.list(&ctx.session_id);
        let summary = serde_json::to_string_pretty(&current).unwrap_or_else(|_| "[]".to_owned());
        Ok(ToolOutput::text_with_meta(
            summary,
            json!({ "todos": current, "count": current.len() }),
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
                            "header": { "type": "string", "description": "Short tab/field title" },
                            "question": { "type": "string", "description": "Complete question text" },
                            "name": { "type": "string" },
                            "label": { "type": "string" },
                            "multiple": { "type": "boolean" },
                            "custom": { "type": "boolean" },
                            "type": { "type": "string", "enum": ["string", "multiselect", "boolean", "text", "select", "confirm"] },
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
                                    "required": ["label"]
                                }
                            }
                        }
                    }
                }
            },
            "required": ["questions"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        ctx.require_permission("question", vec!["*".to_owned()], vec!["*".to_owned()], None)
            .await?;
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
        for (idx, q) in raw_questions.iter().enumerate() {
            let name = opt_str(q, "key")
                .or_else(|| opt_str(q, "name"))
                .or_else(|| opt_str(q, "header"))
                .map_or_else(|| format!("q_{idx}"), ToOwned::to_owned);
            let label = opt_str(q, "header")
                .or_else(|| opt_str(q, "title"))
                .or_else(|| opt_str(q, "label"))
                .or_else(|| opt_str(q, "question"))
                .ok_or_else(|| {
                    ToolError::InvalidInput("question item missing `question`/`label`".to_owned())
                })?
                .to_owned();
            let description = opt_str(q, "question")
                .or_else(|| opt_str(q, "description"))
                .filter(|d| *d != label.as_str())
                .map(ToOwned::to_owned);
            let multiple = q.get("multiple").and_then(Value::as_bool).unwrap_or(false);
            let field_type = if multiple {
                "multiselect".to_owned()
            } else {
                match opt_str(q, "type").unwrap_or("string") {
                    "multiselect" => "multiselect".to_owned(),
                    "boolean" | "confirm" => "boolean".to_owned(),
                    "number" => "number".to_owned(),
                    "integer" => "integer".to_owned(),
                    _ => "string".to_owned(),
                }
            };
            let required = q.get("required").and_then(Value::as_bool).unwrap_or(true);
            let options: Vec<FormFieldOption> = q
                .get("options")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|o| {
                            let opt_label = o
                                .get("label")
                                .and_then(Value::as_str)
                                .or_else(|| o.get("value").and_then(Value::as_str))?
                                .to_owned();
                            let opt_value = o
                                .get("value")
                                .and_then(Value::as_str)
                                .map_or_else(|| opt_label.clone(), ToOwned::to_owned);
                            Some(FormFieldOption {
                                value: opt_value,
                                label: opt_label,
                                description: o
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let custom = q
                .get("custom")
                .and_then(Value::as_bool)
                .or_else(|| (!options.is_empty()).then_some(true));
            fields.push(FormField {
                name,
                label,
                field_type,
                description,
                required,
                options,
                default: q.get("default").cloned(),
                custom,
                placeholder: opt_str(q, "placeholder").map(ToOwned::to_owned),
            });
        }

        let field_names: Vec<String> = fields.iter().map(|f| f.name.clone()).collect();
        let answers = prompter
            .prompt(
                &ctx.session_id,
                opt_str(&input, "title").map(ToOwned::to_owned),
                opt_str(&input, "description").map(ToOwned::to_owned),
                fields,
                ctx.cancel.clone(),
            )
            .await?;
        let ordered_answers: Vec<Vec<String>> = field_names
            .iter()
            .map(|name| match answers.get(name) {
                Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter_map(|v| match v {
                        Value::String(s) if !s.is_empty() => Some(s.clone()),
                        Value::Bool(b) => Some(b.to_string()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .collect(),
                Some(Value::Bool(b)) => vec![b.to_string()],
                Some(Value::Number(n)) => vec![n.to_string()],
                _ => Vec::new(),
            })
            .collect();
        let text = serde_json::to_string_pretty(&answers).unwrap_or_else(|_| "{}".to_owned());
        Ok(ToolOutput::text_with_meta(
            text,
            json!({
                "answers": ordered_answers,
                "values": answers,
            }),
        ))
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
            namespace: ctx.memory.namespace().map(ToOwned::to_owned),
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
        let target_opt = opt_str(&input, "id").or_else(|| opt_str(&input, "name"));
        let resource = target_opt.unwrap_or("*").to_owned();
        ctx.require_permission("skill", vec![resource.clone()], vec![resource], None)
            .await?;

        let cwd = ctx.cwd.clone();
        let cfg = ctx.skill_config.clone();
        let skills = tokio::task::spawn_blocking(move || discover_skills(&cwd, &cfg))
            .await
            .map_err(|e| ToolError::Execution(format!("skill discovery failed: {e}")))?
            .map_err(|e| ToolError::Execution(e.to_string()))?;

        let Some(target) = target_opt else {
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

        let mut content = if found.content.is_empty() {
            tokio::fs::read_to_string(&found.path).await.map_err(|e| {
                ToolError::Execution(format!("failed reading skill {}: {e}", found.path))
            })?
        } else {
            found.content.clone()
        };
        let mut sibling_files = Vec::new();
        if let Some(parent) = std::path::Path::new(&found.path).parent()
            && let Ok(mut entries) = tokio::fs::read_dir(parent).await
        {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let p = entry.path();
                if p.display().to_string() != found.path {
                    sibling_files.push(p.display().to_string());
                }
            }
            sibling_files.sort();
            if !sibling_files.is_empty() {
                content.push_str("\n\n<skill_files>\n");
                for f in sibling_files.iter().take(20) {
                    content.push_str("<file>");
                    content.push_str(f);
                    content.push_str("</file>\n");
                }
                content.push_str("</skill_files>");
            }
        }
        Ok(ToolOutput::text_with_meta(
            content,
            json!({ "id": found.id, "name": found.name, "path": found.path, "files": sibling_files }),
        ))
    }
}
