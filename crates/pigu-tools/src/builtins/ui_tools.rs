//! Built-in UI presentation tools: `render_html` for inline sandboxed interactive HTML/SVG widgets.

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput, opt_str, req_str};

/// Maximum UTF-8 byte length accepted for one inline HTML/SVG widget payload (512 KiB).
const MAX_HTML_WIDGET_BYTES: usize = 512 * 1024;
/// Minimum clamped preferred initial height in pixels.
const MIN_WIDGET_HEIGHT_PX: u64 = 120;
/// Maximum clamped preferred initial height in pixels.
const MAX_WIDGET_HEIGHT_PX: u64 = 900;

/// Built-in `render_html` tool: displays a self-contained interactive HTML/SVG/CSS/JS widget
/// inline inside the conversation within a strict sandboxed iframe while returning only a short
/// summary to the model context to save tokens on follow-up turns.
pub struct RenderHtmlTool;

#[async_trait]
impl Tool for RenderHtmlTool {
    fn name(&self) -> &'static str {
        "render_html"
    }

    fn description(&self) -> &'static str {
        "Render an interactive HTML/SVG/CSS/JS visual widget (charts, diagrams, calculators, interactive explanations, dashboards, UI prototypes) inline directly in the chat inside a secure sandboxed frame. Only a brief summary enters future conversation context to save tokens. CSS variables `--pigu-bg`, `--pigu-surface`, `--pigu-text`, `--pigu-muted`, `--pigu-border`, and `--pigu-accent` automatically match the user's theme, and `window.pigu.sendPrompt(text)` sends a follow-up prompt back to chat."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Short human-readable title shown in the widget header"
                },
                "html": {
                    "type": "string",
                    "description": "Self-contained HTML fragment, full HTML document, or SVG markup with inline CSS/JS"
                },
                "description": {
                    "type": "string",
                    "description": "Optional brief caption or subtitle"
                },
                "height": {
                    "type": "integer",
                    "minimum": 120,
                    "maximum": 900,
                    "description": "Optional preferred initial height in pixels (auto-resizes to fit content)"
                },
                "allow_network": {
                    "type": "boolean",
                    "description": "Set true only if the widget requires loading external HTTPS scripts, fonts, or images (default false)"
                }
            },
            "required": ["title", "html"]
        })
    }

    async fn execute(&self, input: Value, _ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let title = req_str(&input, "title")?.trim().to_owned();
        if title.is_empty() {
            return Err(ToolError::InvalidInput(
                "`title` must not be empty".to_owned(),
            ));
        }
        let html = req_str(&input, "html")?.trim().to_owned();
        if html.is_empty() {
            return Err(ToolError::InvalidInput(
                "`html` must not be empty".to_owned(),
            ));
        }
        if html.len() > MAX_HTML_WIDGET_BYTES {
            return Err(ToolError::InvalidInput(format!(
                "`html` exceeds maximum size of {MAX_HTML_WIDGET_BYTES} bytes (got {} bytes)",
                html.len()
            )));
        }

        let description = opt_str(&input, "description")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let height = input
            .get("height")
            .and_then(Value::as_u64)
            .map(|h| h.clamp(MIN_WIDGET_HEIGHT_PX, MAX_WIDGET_HEIGHT_PX));
        let allow_network = input
            .get("allow_network")
            .or_else(|| input.get("allowNetwork"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let format = if html
            .trim_start()
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<svg"))
        {
            "svg"
        } else {
            "html"
        };

        let summary = format!(
            "Rendered interactive {format} widget \"{title}\" ({} bytes) inline for the user.",
            html.len()
        );
        let mut metadata = json!({
            "kind": "pigu-html-widget",
            "format": format,
            "title": title,
            "html": html,
            "allowNetwork": allow_network,
        });
        if let Some(obj) = metadata.as_object_mut() {
            if let Some(desc) = description {
                obj.insert("description".to_owned(), Value::String(desc));
            }
            if let Some(h) = height {
                obj.insert("height".to_owned(), Value::from(h));
            }
        }

        Ok(ToolOutput::text_with_meta(summary, metadata))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pigu_pty::memory::{MemoryStore, MemoryStoreConfig};
    use pigu_pty::skill::SkillDiscoveryConfig;
    use pigu_schema::session::ToolOutputContent;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::traits::TodoStore;

    fn test_ctx(dir: &TempDir) -> ToolContext {
        ToolContext {
            session_id: "ses_ui_test".into(),
            project_id: "proj_ui_test".into(),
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
            extensions: std::sync::Arc::new(crate::traits::ToolExtensions::new()),
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn render_html_returns_compact_summary_and_full_widget_metadata() {
        let dir = TempDir::new().unwrap();
        let ctx = test_ctx(&dir);
        let html = "<div><button id=\"b\">Click</button></div>";
        let out = RenderHtmlTool
            .execute(
                json!({
                    "title": "Demo Counter",
                    "description": "Simple counter widget",
                    "html": html,
                    "height": 42,
                    "allow_network": true,
                }),
                &ctx,
            )
            .await
            .unwrap();

        let meta = out.metadata.unwrap();
        assert_eq!(meta["kind"], "pigu-html-widget");
        assert_eq!(meta["format"], "html");
        assert_eq!(meta["title"], "Demo Counter");
        assert_eq!(meta["description"], "Simple counter widget");
        assert_eq!(meta["html"], html);
        assert_eq!(meta["height"], 120);
        assert_eq!(meta["allowNetwork"], true);

        let text = match out.content.first() {
            Some(ToolOutputContent::Text { text }) => text.as_str(),
            _ => "",
        };
        assert!(text.contains("Demo Counter"));
        assert!(!text.contains("<button"));
    }

    #[tokio::test]
    async fn render_html_detects_svg_and_rejects_empty_or_oversized_payloads() {
        let dir = TempDir::new().unwrap();
        let ctx = test_ctx(&dir);
        let svg_out = RenderHtmlTool
            .execute(
                json!({
                    "title": "Vector Badge",
                    "html": "<svg viewBox=\"0 0 10 10\"><circle cx=\"5\" cy=\"5\" r=\"4\"/></svg>",
                    "height": 2000,
                }),
                &ctx,
            )
            .await
            .unwrap();
        let svg_meta = svg_out.metadata.unwrap();
        assert_eq!(svg_meta["format"], "svg");
        assert_eq!(svg_meta["height"], 900);
        assert_eq!(svg_meta["allowNetwork"], false);

        assert!(
            RenderHtmlTool
                .execute(json!({ "title": "  ", "html": "<p>x</p>" }), &ctx)
                .await
                .is_err()
        );
        assert!(
            RenderHtmlTool
                .execute(json!({ "title": "Empty", "html": "   " }), &ctx)
                .await
                .is_err()
        );
        let huge = "a".repeat(MAX_HTML_WIDGET_BYTES + 1);
        assert!(
            RenderHtmlTool
                .execute(json!({ "title": "Huge", "html": huge }), &ctx)
                .await
                .is_err()
        );
    }
}
