//! Built-in `webfetch` and `websearch` tools.

use std::time::Duration;

use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use crate::error::{ToolError, ToolResult};
use crate::traits::{Tool, ToolContext, ToolOutput, req_str};

const MAX_FETCH_CHARS: usize = 48 * 1024;

/// Built-in `webfetch` tool: retrieves a web page over HTTP/HTTPS and strips HTML tags into readable text.
pub struct WebFetchTool;

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &'static str {
        "webfetch"
    }

    fn description(&self) -> &'static str {
        "Fetch content from an HTTP or HTTPS URL and return clean text or raw markup."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "description": "HTTP or HTTPS URL to fetch" },
                "raw": { "type": "boolean", "description": "Return raw body without HTML stripping" }
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let raw_url = req_str(&input, "url")?;
        let parsed = Url::parse(raw_url)
            .map_err(|e| ToolError::InvalidInput(format!("invalid URL `{raw_url}`: {e}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(ToolError::InvalidInput(
                "only http:// and https:// URLs are supported".to_owned(),
            ));
        }

        ctx.require_permission(
            "webfetch",
            vec![parsed.to_string()],
            vec![parsed.host_str().unwrap_or("*").to_owned()],
            Some(json!({ "url": parsed.as_str() })),
        )
        .await?;

        let raw_mode = input.get("raw").and_then(Value::as_bool).unwrap_or(false);
        let resp = tokio::select! {
            () = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
            r = ctx
                .http_client
                .get(parsed.as_str())
                .timeout(Duration::from_secs(30))
                .header("user-agent", "Pigu/1.2")
                .send() => {
                r.map_err(|e| ToolError::Execution(format!("webfetch request failed: {e}")))?
            }
        };

        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = resp
            .text()
            .await
            .map_err(|e| ToolError::Execution(format!("failed reading response body: {e}")))?;

        let mut text = if !raw_mode && content_type.to_ascii_lowercase().contains("html") {
            strip_html_tags(&body)
        } else {
            body
        };
        if text.len() > MAX_FETCH_CHARS {
            let mut end = MAX_FETCH_CHARS;
            while !text.is_char_boundary(end) && end > 0 {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("\n... [truncated]");
        }

        Ok(ToolOutput::text_with_meta(
            text,
            json!({
                "url": parsed.as_str(),
                "status": status.as_u16(),
                "contentType": content_type,
            }),
        ))
    }
}

/// Built-in `websearch` tool: performs a lightweight web search and returns top titles + URLs.
pub struct WebSearchTool;

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &'static str {
        "websearch"
    }

    fn description(&self) -> &'static str {
        "Search the web for documentation, error messages, or current references and return top matching titles and links."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Search query" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 15, "description": "Maximum number of results (default 8)" }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, input: Value, ctx: &ToolContext) -> ToolResult<ToolOutput> {
        let query = req_str(&input, "query")?;
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(8)
            .clamp(1, 15);

        ctx.require_permission(
            "webfetch",
            vec![format!("websearch:{query}")],
            vec!["websearch".to_owned()],
            Some(json!({ "query": query })),
        )
        .await?;

        let endpoint = Url::parse_with_params("https://html.duckduckgo.com/html/", &[("q", query)])
            .map_err(|e| ToolError::Execution(format!("failed building search URL: {e}")))?;

        let resp = tokio::select! {
            () = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
            r = ctx
                .http_client
                .get(endpoint)
                .timeout(Duration::from_secs(20))
                .header("user-agent", "Mozilla/5.0 Pigu/1.2")
                .send() => {
                r.map_err(|e| ToolError::Execution(format!("websearch failed: {e}")))?
            }
        };

        let html = resp
            .text()
            .await
            .map_err(|e| ToolError::Execution(format!("failed reading search response: {e}")))?;
        let results = parse_ddg_links(&html, limit);
        if results.is_empty() {
            return Ok(ToolOutput::text(format!(
                "No search results extracted for `{query}`."
            )));
        }
        let formatted = results
            .iter()
            .enumerate()
            .map(|(idx, (title, link))| format!("{}. {} — {}", idx + 1, title, link))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(ToolOutput::text_with_meta(
            formatted,
            json!({ "query": query, "count": results.len() }),
        ))
    }
}

fn strip_html_tags(html: &str) -> String {
    let mut cleaned = html.to_owned();
    for pattern in [
        r"(?is)<script[^>]*>.*?</script>",
        r"(?is)<style[^>]*>.*?</style>",
        r"(?is)<noscript[^>]*>.*?</noscript>",
    ] {
        if let Ok(re) = Regex::new(pattern) {
            cleaned = re.replace_all(&cleaned, " ").into_owned();
        }
    }
    if let Ok(re_tags) = Regex::new(r"(?s)<[^>]+>") {
        cleaned = re_tags.replace_all(&cleaned, " ").into_owned();
    }
    cleaned
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_ddg_links(html: &str, limit: usize) -> Vec<(String, String)> {
    let Ok(re) = Regex::new(r#"(?is)<a[^>]*class="result__a"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
    else {
        return Vec::new();
    };
    re.captures_iter(html)
        .take(limit)
        .filter_map(|cap| {
            let href = cap.get(1)?.as_str().to_owned();
            let title = strip_html_tags(cap.get(2)?.as_str());
            if title.is_empty() {
                None
            } else {
                Some((title, href))
            }
        })
        .collect()
}
