//! Connected SSH remote server registry and cross-device HTTP API client.
//!
//! Enables `SubAgent` and Team/Swarm workers to run seamlessly on remote SSH servers
//! synced from Pigu Desktop's SSH tunnel manager.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::Engine as _;
use pigu_schema::mobile::RemoteServerEntry;
use pigu_schema::permission::{PermissionDecision, PermissionRule};
use serde_json::Value;

use crate::error::{SwarmError, SwarmResult};

/// Thread-safe registry of connected remote SSH tunnel endpoints.
#[derive(Clone)]
pub struct RemoteServerRegistry {
    targets: Arc<RwLock<BTreeMap<String, RemoteServerEntry>>>,
    client: reqwest::Client,
}

impl Default for RemoteServerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteServerRegistry {
    /// Creates an empty remote server registry with a direct (no-proxy) loopback-friendly HTTP client.
    #[must_use]
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            targets: Arc::new(RwLock::new(BTreeMap::new())),
            client,
        }
    }

    /// Replaces the complete set of active SSH remote endpoints (called by `POST /api/experimental/mobile/remotes`).
    pub fn replace_all(&self, remotes: Vec<RemoteServerEntry>) {
        if let Ok(mut guard) = self.targets.write() {
            guard.clear();
            for entry in remotes {
                if !entry.key.trim().is_empty() && !entry.url.trim().is_empty() {
                    guard.insert(entry.key.clone(), entry);
                }
            }
        }
    }

    /// Registers or updates one remote server entry.
    pub fn register(&self, entry: RemoteServerEntry) {
        if entry.key.trim().is_empty() || entry.url.trim().is_empty() {
            return;
        }
        if let Ok(mut guard) = self.targets.write() {
            guard.insert(entry.key.clone(), entry);
        }
    }

    /// Removes one remote server entry by key.
    pub fn remove(&self, key: &str) {
        if let Ok(mut guard) = self.targets.write() {
            guard.remove(key);
        }
    }

    /// Looks up a connected remote server by exact key OR case-insensitive display name.
    #[must_use]
    pub fn resolve(&self, key_or_name: &str) -> Option<RemoteServerEntry> {
        let trimmed = key_or_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let guard = self.targets.read().ok()?;
        if let Some(exact) = guard.get(trimmed) {
            return Some(exact.clone());
        }
        guard
            .values()
            .find(|r| r.name.eq_ignore_ascii_case(trimmed))
            .cloned()
    }

    /// Lists all connected remote SSH servers.
    #[must_use]
    pub fn list(&self) -> Vec<RemoteServerEntry> {
        self.targets
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Executes an authenticated JSON HTTP request against a remote Pigu server over its SSH tunnel.
    pub async fn fetch_json(
        &self,
        remote: &RemoteServerEntry,
        method: reqwest::Method,
        url_path: &str,
        body: Option<&Value>,
        timeout_ms: u64,
    ) -> SwarmResult<Value> {
        let base = remote.url.trim_end_matches('/');
        let url = format!("{base}{url_path}");
        let mut req = self
            .client
            .request(method, &url)
            .timeout(Duration::from_millis(timeout_ms));

        if let Some(pw) = remote.password.as_deref().filter(|p| !p.is_empty()) {
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("opencode:{pw}"));
            req = req.header("authorization", format!("Basic {encoded}"));
        }
        if let Some(payload) = body {
            req = req.json(payload);
        }

        let resp = req.send().await.map_err(|e| SwarmError::Remote {
            server: remote.name.clone(),
            message: e.to_string(),
        })?;
        let status = resp.status();
        if !status.is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            let snippet: String = err_text.chars().take(240).collect();
            return Err(SwarmError::Remote {
                server: remote.name.clone(),
                message: format!("HTTP {}: {snippet}", status.as_u16()),
            });
        }
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        resp.json::<Value>().await.map_err(|e| SwarmError::Remote {
            server: remote.name.clone(),
            message: format!("invalid JSON response: {e}"),
        })
    }

    /// Expands `~` or `~/...` against the remote server's `/api/location` and `/api/project` paths.
    pub async fn resolve_remote_directory(
        &self,
        remote: &RemoteServerEntry,
        raw_dir: Option<&str>,
    ) -> Option<String> {
        let trimmed = raw_dir?.trim().replace('\\', "/");
        if trimmed.is_empty() {
            return None;
        }
        if trimmed != "~" && !trimmed.starts_with("~/") {
            return Some(trimmed);
        }

        let mut candidates = Vec::new();
        if let Ok(loc) = self
            .fetch_json(remote, reqwest::Method::GET, "/api/location", None, 5_000)
            .await
            && let Some(dir) = loc.get("directory").and_then(Value::as_str)
        {
            candidates.push(dir.to_owned());
        }
        if let Ok(proj) = self
            .fetch_json(remote, reqwest::Method::GET, "/api/project", None, 5_000)
            .await
        {
            let arr = proj
                .as_array()
                .or_else(|| proj.get("data").and_then(Value::as_array));
            if let Some(list) = arr {
                for item in list {
                    if let Some(dir) = item
                        .get("canonical")
                        .or_else(|| item.get("worktree"))
                        .and_then(Value::as_str)
                    {
                        candidates.push(dir.to_owned());
                    }
                }
            }
        }
        expand_remote_directory(&trimmed, &candidates)
    }
}

/// Translates a role's permission ruleset for unattended cross-device execution:
/// starts with wildcard `allow` and replays explicit rules converting `ask` into `deny`
/// so restricted paths never hang awaiting interactive approval on a remote host.
#[must_use]
pub fn build_remote_permissions(permissions: &[PermissionRule]) -> Vec<PermissionRule> {
    let mut rules = Vec::with_capacity(permissions.len() + 1);
    rules.push(PermissionRule {
        action: "*".to_owned(),
        pattern: "*".to_owned(),
        decision: PermissionDecision::Allow,
    });
    for rule in permissions {
        rules.push(PermissionRule {
            action: rule.action.clone(),
            pattern: rule.pattern.clone(),
            decision: if rule.decision == PermissionDecision::Ask {
                PermissionDecision::Deny
            } else {
                rule.decision
            },
        });
    }
    rules
}

/// Infers a remote user's home directory from observed Unix/Windows paths on that host.
#[must_use]
pub fn infer_remote_home_dir(candidates: &[String]) -> Option<String> {
    for raw in candidates {
        let clean = raw.trim().replace('\\', "/");
        if clean.is_empty() {
            continue;
        }
        if clean == "/root" || clean.starts_with("/root/") {
            return Some("/root".to_owned());
        }
        for prefix in ["/home/", "/Users/"] {
            if let Some(rest) = clean.strip_prefix(prefix)
                && let Some(user) = rest.split('/').next()
                && !user.is_empty()
            {
                return Some(format!("{prefix}{user}"));
            }
        }
    }
    None
}

/// Expands `~` or `~/subdir` using inferred remote home directory (defaults to `/root`).
#[must_use]
pub fn expand_remote_directory(raw_dir: &str, candidates: &[String]) -> Option<String> {
    let trimmed = raw_dir.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" || trimmed.starts_with("~/") {
        let home = infer_remote_home_dir(candidates).unwrap_or_else(|| "/root".to_owned());
        if trimmed == "~" {
            return Some(home);
        }
        let sub = trimmed.trim_start_matches("~/").trim_start_matches('/');
        return Some(format!("{home}/{sub}"));
    }
    Some(trimmed)
}

/// Extracts the latest assistant text or error from a remote `/api/session/{id}/message` response.
pub fn extract_remote_assistant_result(messages_json: &Value) -> Result<String, String> {
    let arr = messages_json
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| messages_json.as_array());
    let Some(list) = arr else {
        return Ok("(no response)".to_owned());
    };

    // Order-agnostic newest-first selection: `/api/session/{id}/message` returns newest-first
    // (`desc`) by default, while older/custom endpoints may return oldest-first (`asc`).
    let mut indexed: Vec<(i64, usize, &Value)> = list
        .iter()
        .enumerate()
        .filter(|(_, msg)| msg.get("type").and_then(Value::as_str) == Some("assistant"))
        .map(|(idx, msg)| {
            let ts = msg
                .get("time")
                .and_then(|t| t.get("created"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            (ts, idx, msg)
        })
        .collect();
    // Sort by newest timestamp first; when timestamps are equal or absent (0), keep original order
    // (descending endpoints place the newest message at index 0).
    indexed.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    for (_, _, msg) in indexed {
        if let Some(err) = msg.get("error").filter(|v| !v.is_null()) {
            let text = err
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| err.as_str())
                .unwrap_or("Remote agent execution failed");
            return Err(text.to_owned());
        }
        let mut texts = Vec::new();
        if let Some(parts) = msg.get("content").and_then(Value::as_array) {
            for part in parts {
                if part.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(t) = part.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    texts.push(t);
                }
            }
        }
        if !texts.is_empty() {
            return Ok(texts.join("\n\n"));
        }
    }
    Ok("(completed with no text output)".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_remote_tilde_and_translates_ask_to_deny() {
        let candidates = vec!["/home/lsy/projects/app".to_owned()];
        assert_eq!(
            expand_remote_directory("~/work", &candidates).as_deref(),
            Some("/home/lsy/work")
        );
        let rules = build_remote_permissions(&[PermissionRule {
            action: "shell".into(),
            pattern: "rm *".into(),
            decision: PermissionDecision::Ask,
        }]);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].decision, PermissionDecision::Allow);
        assert_eq!(rules[1].decision, PermissionDecision::Deny);

        // Verify newest-first extraction works for both `desc` (newest at index 0) and `asc` arrays.
        let desc_payload = serde_json::json!({
            "data": [
                { "type": "assistant", "time": { "created": 200 }, "content": [{ "type": "text", "text": "turn-2" }] },
                { "type": "assistant", "time": { "created": 100 }, "content": [{ "type": "text", "text": "turn-1" }] }
            ]
        });
        assert_eq!(
            extract_remote_assistant_result(&desc_payload).as_deref(),
            Ok("turn-2")
        );

        let asc_payload = serde_json::json!({
            "data": [
                { "type": "assistant", "time": { "created": 100 }, "content": [{ "type": "text", "text": "turn-1" }] },
                { "type": "assistant", "time": { "created": 200 }, "content": [{ "type": "text", "text": "turn-2" }] }
            ]
        });
        assert_eq!(
            extract_remote_assistant_result(&asc_payload).as_deref(),
            Ok("turn-2")
        );
    }
}
