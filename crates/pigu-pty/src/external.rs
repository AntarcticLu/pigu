//! High-speed native Rust external CLI session discovery (Antigravity, Codex, Claude Code, DSH, Pi).

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pigu_schema::session::{ExternalSessionSummary, ExternalSourceApp, ExternalSyncReport};
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::error::HostResult;

const MAX_HEADER_LINES: usize = 60;
const MAX_SESSIONS_PER_SOURCE: usize = 500;

/// Computes the exact deterministic external session ID (`ses_ext_<source>_<sha1>`).
#[must_use]
pub fn make_external_session_id(source: ExternalSourceApp, external_id: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{}:{external_id}", source.as_str()).as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("ses_ext_{}_{digest}", source.as_str())
}

/// Scans native CLI transcript directories under `home_dir` and returns discovered session summaries.
pub fn discover_external_sessions(home_dir: &Path) -> HostResult<Vec<ExternalSessionSummary>> {
    let mut sessions = Vec::new();
    discover_antigravity(home_dir, &mut sessions);
    discover_codex(home_dir, &mut sessions);
    discover_claude(home_dir, &mut sessions);
    discover_dsh(home_dir, &mut sessions);
    discover_pi(home_dir, &mut sessions);

    sessions.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
    Ok(sessions)
}

/// Callback-friendly sync helper returning a report without coupling `pigu-pty` directly to `pigu-db`.
pub fn sync_external_sessions_with<F>(
    home_dir: &Path,
    mut upsert_fn: F,
) -> HostResult<ExternalSyncReport>
where
    F: FnMut(&ExternalSessionSummary) -> Result<bool, String>,
{
    let started = Instant::now();
    let discovered = discover_external_sessions(home_dir)?;
    let mut upserted = 0_usize;
    let mut skipped = 0_usize;

    for session in &discovered {
        match upsert_fn(session) {
            Ok(true) => upserted += 1,
            Ok(false) | Err(_) => skipped += 1,
        }
    }

    Ok(ExternalSyncReport {
        discovered: discovered.len(),
        upserted,
        skipped,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

fn discover_antigravity(home_dir: &Path, out: &mut Vec<ExternalSessionSummary>) {
    let brain_root = home_dir.join(".gemini").join("antigravity").join("brain");
    let Ok(entries) = std::fs::read_dir(&brain_root) else {
        return;
    };
    let mut count = 0_usize;
    for entry in entries.flatten() {
        if count >= MAX_SESSIONS_PER_SOURCE {
            break;
        }
        let conv_dir = entry.path();
        if !conv_dir.is_dir() {
            continue;
        }
        let transcript = conv_dir
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if !transcript.is_file() {
            continue;
        }
        let external_id = entry.file_name().to_string_lossy().into_owned();
        if let Some(summary) = parse_jsonl_transcript(
            home_dir,
            ExternalSourceApp::Agy,
            &external_id,
            &transcript,
            None,
            None,
        ) {
            out.push(summary);
            count += 1;
        }
    }
}

fn discover_codex(home_dir: &Path, out: &mut Vec<ExternalSessionSummary>) {
    let codex_root = home_dir.join(".codex");
    let sessions_root = codex_root.join("sessions");
    if !sessions_root.is_dir() {
        return;
    }

    let mut titles_by_id: HashMap<String, String> = HashMap::new();
    if let Ok(file) = File::open(codex_root.join("session_index.jsonl")) {
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if let Ok(val) = serde_json::from_str::<Value>(&line)
                && let Some(id) = val.get("id").and_then(Value::as_str)
                && let Some(name) = val.get("thread_name").and_then(Value::as_str)
                && !name.trim().is_empty()
            {
                titles_by_id.insert(id.to_owned(), name.trim().to_owned());
            }
        }
    }

    let mut files = Vec::new();
    collect_jsonl_files(&sessions_root, 5, &mut files);
    for file_path in files.into_iter().take(MAX_SESSIONS_PER_SOURCE) {
        let stem = file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("codex");
        let external_id = extract_uuid_suffix(stem).unwrap_or_else(|| stem.to_owned());
        let title_hint = titles_by_id.get(&external_id).map(String::as_str);
        if let Some(summary) = parse_jsonl_transcript(
            home_dir,
            ExternalSourceApp::Codex,
            &external_id,
            &file_path,
            None,
            title_hint,
        ) {
            out.push(summary);
        }
    }
}

fn discover_claude(home_dir: &Path, out: &mut Vec<ExternalSessionSummary>) {
    let projects_root = home_dir.join(".claude").join("projects");
    let Ok(project_dirs) = std::fs::read_dir(&projects_root) else {
        return;
    };
    let mut count = 0_usize;
    for proj_entry in project_dirs.flatten() {
        if count >= MAX_SESSIONS_PER_SOURCE {
            break;
        }
        let proj_path = proj_entry.path();
        if !proj_path.is_dir() {
            continue;
        }
        let encoded_name = proj_entry.file_name().to_string_lossy().into_owned();
        let inferred_cwd = resolve_encoded_project_folder(&encoded_name);

        let Ok(files) = std::fs::read_dir(&proj_path) else {
            continue;
        };
        for file_entry in files.flatten() {
            if count >= MAX_SESSIONS_PER_SOURCE {
                break;
            }
            let file_path = file_entry.path();
            if file_path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.starts_with("agent-") {
                continue;
            }
            if let Some(summary) = parse_jsonl_transcript(
                home_dir,
                ExternalSourceApp::Claude,
                stem,
                &file_path,
                inferred_cwd.as_deref(),
                None,
            ) {
                out.push(summary);
                count += 1;
            }
        }
    }
}

fn discover_dsh(home_dir: &Path, out: &mut Vec<ExternalSessionSummary>) {
    let sessions_root = home_dir.join(".deepseek").join("sessions");
    if !sessions_root.is_dir() {
        return;
    }
    let mut files = Vec::new();
    collect_jsonl_files(&sessions_root, 4, &mut files);
    for file_path in files.into_iter().take(MAX_SESSIONS_PER_SOURCE) {
        let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let encoded_cwd = resolve_dsh_encoded_folder(&file_path);
        if let Some(summary) = parse_jsonl_transcript(
            home_dir,
            ExternalSourceApp::DeepSeekHarness,
            stem,
            &file_path,
            encoded_cwd.as_deref(),
            None,
        ) {
            out.push(summary);
        }
    }
}

fn discover_pi(home_dir: &Path, out: &mut Vec<ExternalSessionSummary>) {
    let sessions_root = home_dir.join(".pi").join("agent").join("sessions");
    if !sessions_root.is_dir() {
        return;
    }
    let mut files = Vec::new();
    collect_jsonl_files(&sessions_root, 4, &mut files);
    for file_path in files.into_iter().take(MAX_SESSIONS_PER_SOURCE) {
        let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(summary) = parse_jsonl_transcript(
            home_dir,
            ExternalSourceApp::Pi,
            stem,
            &file_path,
            None,
            None,
        ) {
            out.push(summary);
        }
    }
}

fn parse_jsonl_transcript(
    home_dir: &Path,
    source: ExternalSourceApp,
    external_id: &str,
    file_path: &Path,
    fallback_cwd: Option<&str>,
    title_hint: Option<&str>,
) -> Option<ExternalSessionSummary> {
    let meta = std::fs::metadata(file_path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mtime_ms = system_time_to_millis(meta.modified().ok());
    let ctime_ms = meta
        .created()
        .ok()
        .map_or(mtime_ms, |t| system_time_to_millis(Some(t)));

    let file = File::open(file_path).ok()?;
    let reader = BufReader::new(file);

    let mut discovered_cwd: Option<String> = None;
    let mut discovered_title: Option<String> =
        title_hint.map(clean_title).filter(|s| !s.is_empty());
    let mut discovered_model: Option<String> = None;

    for line in reader.lines().take(MAX_HEADER_LINES).map_while(Result::ok) {
        if discovered_cwd.is_none()
            && let Some(path) = extract_explicit_cwd_from_text(&line)
        {
            discovered_cwd = Some(path);
        }
        let Ok(val) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if discovered_cwd.is_none() {
            discovered_cwd = val
                .get("cwd")
                .and_then(Value::as_str)
                .or_else(|| val.pointer("/payload/cwd").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_container_root(s))
                .map(str::to_owned);
        }
        if discovered_model.is_none() {
            discovered_model = val
                .get("model")
                .and_then(Value::as_str)
                .or_else(|| val.pointer("/payload/model").and_then(Value::as_str))
                .or_else(|| val.pointer("/message/model").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if discovered_title.is_none()
            && let Some(candidate) = extract_user_prompt_title(&val)
        {
            let cleaned = clean_title(&candidate);
            if !cleaned.is_empty() {
                discovered_title = Some(cleaned);
            }
        }
    }

    let candidate_cwd = discovered_cwd.as_deref().or(fallback_cwd).unwrap_or("");
    let cwd = resolve_existing_or_fallback_cwd(home_dir, candidate_cwd);
    let title = discovered_title.unwrap_or_else(|| format!("{} Session", source.display_label()));

    Some(ExternalSessionSummary {
        id: make_external_session_id(source, external_id),
        source,
        source_label: source.display_label().to_owned(),
        external_id: external_id.to_owned(),
        file_path: file_path.display().to_string(),
        cwd,
        title,
        model: discovered_model,
        created_at: ctime_ms,
        updated_at: mtime_ms,
        file_size: meta.len(),
    })
}

fn extract_user_prompt_title(val: &Value) -> Option<String> {
    let role = val
        .get("role")
        .and_then(Value::as_str)
        .or_else(|| val.get("type").and_then(Value::as_str))
        .or_else(|| val.pointer("/message/role").and_then(Value::as_str))
        .or_else(|| val.pointer("/payload/role").and_then(Value::as_str));

    if !matches!(role, Some("user" | "user_message" | "human")) {
        return None;
    }

    let text_candidate = val
        .get("content")
        .or_else(|| val.pointer("/message/content"))
        .or_else(|| val.pointer("/payload/content"))
        .or_else(|| val.get("text"))
        .or_else(|| val.get("prompt"))?;

    if let Some(s) = text_candidate.as_str() {
        return Some(s.to_owned());
    }
    if let Some(arr) = text_candidate.as_array() {
        for item in arr {
            if let Some(t) = item.get("text").and_then(Value::as_str)
                && !t.trim().is_empty()
            {
                return Some(t.to_owned());
            }
        }
    }
    None
}

fn clean_title(raw: &str) -> String {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('<') && !line.starts_with("```"))
        .unwrap_or("");
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(120).collect()
}

fn extract_explicit_cwd_from_text(sample: &str) -> Option<String> {
    for marker in [
        "Command Working Directory:",
        "Current working directory:",
        "Active Workspaces:\\n- ",
        "<cwd>",
    ] {
        if let Some(pos) = sample.find(marker) {
            let tail = &sample[pos + marker.len()..];
            let candidate = tail
                .split(['\n', '\r', '"', '<'])
                .next()
                .unwrap_or("")
                .trim();
            if !candidate.is_empty()
                && Path::new(candidate).is_absolute()
                && !is_container_root(candidate)
            {
                return Some(candidate.to_owned());
            }
        }
    }
    None
}

fn resolve_dsh_encoded_folder(file_path: &Path) -> Option<String> {
    let parent_name = file_path.parent()?.parent()?.file_name()?.to_str()?;
    let inner = parent_name.strip_prefix("--")?.strip_suffix("--")?.trim();
    if inner.is_empty() {
        return None;
    }
    let encoded =
        if inner.len() >= 3 && inner.as_bytes()[0].is_ascii_alphabetic() && &inner[1..3] == "--" {
            inner.to_owned()
        } else {
            format!("-{inner}")
        };
    let resolved = resolve_encoded_project_folder(&encoded)?;
    Path::new(&resolved).is_absolute().then_some(resolved)
}

/// Resolves a hyphen-encoded Claude/DSH project directory name (e.g. `-Volumes-AntL-pigu-pigu`)
/// back to its real filesystem path by greedily matching existing path segments.
#[must_use]
pub fn resolve_encoded_project_folder(encoded: &str) -> Option<String> {
    let trimmed = encoded.trim();
    if trimmed.is_empty() || trimmed == "." {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        let parts: Vec<&str> = rest.split('-').filter(|s| !s.is_empty()).collect();
        return walk_encoded_segments(Path::new("/"), &parts);
    }
    if trimmed.len() >= 4 && trimmed.as_bytes()[0].is_ascii_alphabetic() && &trimmed[1..3] == "--" {
        let drive = format!("{}:\\", &trimmed[..1]);
        let parts: Vec<&str> = trimmed[3..].split('-').filter(|s| !s.is_empty()).collect();
        return walk_encoded_segments(Path::new(&drive), &parts);
    }
    None
}

fn walk_encoded_segments(root: &Path, parts: &[&str]) -> Option<String> {
    let mut current = root.to_path_buf();
    let mut idx = 0_usize;
    while idx < parts.len() {
        let mut matched: Option<(PathBuf, usize)> = None;
        for end in (idx + 1..=parts.len()).rev() {
            let segment = parts[idx..end].join("-");
            let candidate = current.join(&segment);
            if candidate.exists() {
                matched = Some((candidate, end));
                break;
            }
        }
        let (next_path, next_idx) = matched?;
        current = next_path;
        idx = next_idx;
    }
    Some(current.display().to_string())
}

fn resolve_existing_or_fallback_cwd(home_dir: &Path, candidate: &str) -> String {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !is_container_root(trimmed) {
        let p = Path::new(trimmed);
        if p.is_dir() {
            return std::fs::canonicalize(p)
                .unwrap_or_else(|_| p.to_path_buf())
                .display()
                .to_string();
        }
    }
    let folder = Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.trim_start_matches(['.', '_', '-']))
        .filter(|s| {
            !s.is_empty() && !s.eq_ignore_ascii_case("tmp") && !s.eq_ignore_ascii_case("temp")
        })
        .unwrap_or("历史会话");
    let fallback = home_dir.join(".pigu").join("projects").join(folder);
    let _ = std::fs::create_dir_all(&fallback);
    fallback.display().to_string()
}

fn is_container_root(dir: &str) -> bool {
    let norm = dir
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    norm.is_empty()
        || norm == "/"
        || norm == "/users"
        || norm == "/home"
        || norm == "/volumes"
        || (norm.len() == 2 && norm.ends_with(':'))
}

fn extract_uuid_suffix(stem: &str) -> Option<String> {
    if stem.len() >= 36 {
        let tail = &stem[stem.len() - 36..];
        let hyphen_positions = [8, 13, 18, 23];
        if hyphen_positions
            .iter()
            .all(|&p| tail.as_bytes().get(p) == Some(&b'-'))
        {
            return Some(tail.to_owned());
        }
    }
    None
}

fn collect_jsonl_files(dir: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_files(&path, max_depth - 1, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

fn system_time_to_millis(time: Option<SystemTime>) -> i64 {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn deterministic_session_id_matches_sha1_format() {
        let id = make_external_session_id(ExternalSourceApp::Codex, "thread-123");
        assert!(id.starts_with("ses_ext_codex_"));
        assert_eq!(id.len(), "ses_ext_codex_".len() + 40);
    }

    #[test]
    fn discovers_antigravity_and_codex_transcripts() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let workspace = home.join("my-repo");
        std::fs::create_dir_all(&workspace).unwrap();

        let agy_logs = home.join(".gemini/antigravity/brain/conv-1/.system_generated/logs");
        std::fs::create_dir_all(&agy_logs).unwrap();
        std::fs::write(
            agy_logs.join("transcript.jsonl"),
            format!(
                "{{\"role\":\"user\",\"cwd\":\"{}\",\"content\":\"Migrate backend to Rust\"}}\n",
                workspace.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let codex_dir = home.join(".codex/sessions/2026/12");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("rollout-2026-12-21-01234567-89ab-cdef-0123-456789abcdef.jsonl"),
            format!(
                "{{\"type\":\"user\",\"payload\":{{\"cwd\":\"{}\",\"content\":\"Fix clippy lints\"}}}}\n",
                workspace.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let found = discover_external_sessions(home).unwrap();
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|s| s.source == ExternalSourceApp::Agy));
        assert!(found.iter().any(|s| s.source == ExternalSourceApp::Codex));
    }
}
