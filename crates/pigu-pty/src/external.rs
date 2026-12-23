//! High-speed native Rust external CLI session discovery & transcript parsing
//! (Antigravity, Codex, Claude Code, DSH, Pi, Cursor, Grok, `WorkBuddy`).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pigu_schema::session::{
    ExternalSessionSummary, ExternalSourceApp, ExternalSyncReport, ExternalTranscriptEntry,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha1::{Digest, Sha1};
use uuid::Uuid;

use crate::error::HostResult;

const HEADER_PEEK_BYTES: usize = 64 * 1024;
const TAIL_WINDOW_BYTES: usize = 2 * 1024 * 1024;
const MAX_STORED_ENTRIES: usize = 200;
const REVIVAL_GRACE_MS: i64 = 5_000;

/// Computes the exact deterministic external session ID (`ses_ext_<source>_<sha1>`).
#[must_use]
pub fn make_external_session_id(source: ExternalSourceApp, external_id: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{}:{external_id}", source.as_str()).as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("ses_ext_{}_{digest}", source.as_str())
}

/// Records a deleted external session tombstone so future scans do not resurrect it
/// unless its transcript receives new activity after deletion.
pub fn mark_external_session_deleted(home_dir: &Path, session_id: &str) {
    if !session_id.starts_with("ses_ext_") {
        return;
    }
    let mut map = load_deleted_sessions_map(home_dir);
    map.insert(session_id.to_owned(), now_millis());
    let path = deleted_external_sessions_path(home_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(path, json);
    }
}

/// Scans native CLI transcript directories under `home_dir` and returns discovered session summaries.
pub fn discover_external_sessions(home_dir: &Path) -> HostResult<Vec<ExternalSessionSummary>> {
    let deleted_sessions = load_deleted_sessions_map(home_dir);
    let deleted_projects = load_deleted_project_dirs(home_dir);
    let ctx = ScanContext {
        home_dir,
        deleted_sessions,
        deleted_projects,
    };

    let mut sessions = Vec::new();
    let mut seen_ids = HashSet::new();

    discover_antigravity(&ctx, &mut seen_ids, &mut sessions);
    discover_codex(&ctx, &mut seen_ids, &mut sessions);
    discover_claude(&ctx, &mut seen_ids, &mut sessions);
    discover_pi(&ctx, &mut seen_ids, &mut sessions);
    discover_dsh(&ctx, &mut seen_ids, &mut sessions);
    discover_cursor(&ctx, &mut seen_ids, &mut sessions);
    discover_grok(&ctx, &mut seen_ids, &mut sessions);
    discover_workbuddy(&ctx, &mut seen_ids, &mut sessions);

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

struct ScanContext<'a> {
    home_dir: &'a Path,
    deleted_sessions: HashMap<String, i64>,
    deleted_projects: HashSet<String>,
}

impl ScanContext<'_> {
    fn is_session_blocked(&self, session_id: &str, activity_time_ms: i64) -> bool {
        let Some(&deleted_at) = self.deleted_sessions.get(session_id) else {
            return false;
        };
        activity_time_ms <= deleted_at.saturating_add(REVIVAL_GRACE_MS)
    }

    fn is_project_deleted(&self, dir: &str) -> bool {
        if dir.trim().is_empty() || self.deleted_projects.is_empty() {
            return false;
        }
        self.deleted_projects.contains(&normalize_dir_key(dir))
    }

    fn resolve_valid_cwd(&self, candidate: &str) -> Option<String> {
        let dir = resolve_existing_or_fallback_cwd(self.home_dir, candidate, |d| {
            self.is_project_deleted(d)
        });
        if self.is_project_deleted(&dir) {
            return None;
        }
        Some(dir)
    }
}

// ---------------------------------------------------------------------------
// 1. Antigravity Discovery
// ---------------------------------------------------------------------------

struct AgySummaryInfo {
    title: Option<String>,
    cwd: Option<String>,
    preview: Option<String>,
    updated_at: i64,
    db_path: String,
}

fn load_agy_summaries(home_dir: &Path) -> (HashMap<String, AgySummaryInfo>, HashSet<String>) {
    let mut summaries: HashMap<String, AgySummaryInfo> = HashMap::new();
    let mut subagent_ids = HashSet::new();

    for base in [
        home_dir.join(".gemini").join("antigravity"),
        home_dir.join(".gemini").join("antigravity-cli"),
    ] {
        let db_path = base.join("conversation_summaries.db");
        if !db_path.is_file() {
            continue;
        }
        let db_path_str = db_path.display().to_string();
        let rows = query_external_sqlite_copied(&db_path, |conn| {
            let has_parent =
                sqlite_table_has_column(conn, "conversation_summaries", "parent_conversation_id");
            let parent_expr = if has_parent {
                "parent_conversation_id"
            } else {
                "NULL AS parent_conversation_id"
            };
            let sql = format!(
                "SELECT conversation_id, title, workspace_uris, preview, last_modified_time, {parent_expr}
                 FROM conversation_summaries"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in mapped.flatten() {
                out.push(row);
            }
            Ok(out)
        });
        let Some(rows) = rows else {
            continue;
        };

        for (conv_id_opt, title_opt, uris_opt, preview_opt, modified_opt, parent_opt) in rows {
            let Some(conv_id) = conv_id_opt.filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            if parent_opt.as_deref().is_some_and(|p| !p.trim().is_empty()) {
                subagent_ids.insert(conv_id);
                continue;
            }
            let first_uri = uris_opt
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|v| {
                    v.as_array()
                        .and_then(|arr| arr.first())
                        .and_then(Value::as_str)
                        .map(normalize_candidate_path)
                })
                .filter(|s| !s.is_empty());
            let updated_at = modified_opt
                .as_deref()
                .and_then(parse_iso_timestamp_ms)
                .unwrap_or(0);
            let title = title_opt
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let preview = preview_opt
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());

            let prev = summaries.get(&conv_id);
            let merged_updated = updated_at.max(prev.map_or(0, |p| p.updated_at));
            let merged_title = title.or_else(|| prev.and_then(|p| p.title.clone()));
            let merged_cwd = first_uri.or_else(|| prev.and_then(|p| p.cwd.clone()));
            let merged_preview = preview.or_else(|| prev.and_then(|p| p.preview.clone()));
            summaries.insert(
                conv_id,
                AgySummaryInfo {
                    title: merged_title,
                    cwd: merged_cwd,
                    preview: merged_preview,
                    updated_at: merged_updated,
                    db_path: db_path_str.clone(),
                },
            );
        }
    }

    (summaries, subagent_ids)
}

fn discover_antigravity(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let (summaries, subagent_ids) = load_agy_summaries(ctx.home_dir);

    let mut candidates: Vec<(String, PathBuf, i64)> = Vec::new();
    for base in [
        ctx.home_dir.join(".gemini").join("antigravity"),
        ctx.home_dir.join(".gemini").join("antigravity-cli"),
    ] {
        let brain_root = base.join("brain");
        let Ok(entries) = std::fs::read_dir(&brain_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let conv_dir = entry.path();
            if !conv_dir.is_dir() {
                continue;
            }
            let conv_id = entry.file_name().to_string_lossy().into_owned();
            if subagent_ids.contains(&conv_id) {
                continue;
            }
            let logs = conv_dir.join(".system_generated").join("logs");
            let full_path = logs.join("transcript_full.jsonl");
            let compact_path = logs.join("transcript.jsonl");
            let transcript = if full_path.is_file() {
                full_path
            } else if compact_path.is_file() {
                compact_path
            } else {
                continue;
            };
            let mtime = file_mtime_ms(&transcript);
            if mtime > 0 {
                candidates.push((conv_id, transcript, mtime));
            }
        }
    }

    candidates.sort_by_key(|c| std::cmp::Reverse(c.2));
    for (conv_id, transcript, mtime) in candidates.into_iter().take(150) {
        let session_id = make_external_session_id(ExternalSourceApp::Agy, &conv_id);
        if seen_ids.contains(&session_id) {
            continue;
        }
        let Some(window) = read_jsonl_head_and_tail(&transcript) else {
            continue;
        };
        if window.tail_lines.is_empty() && window.header_lines.is_empty() {
            continue;
        }

        let summary = summaries.get(&conv_id);
        let initial_head = join_sample(&window.first_lines(8));
        if is_pigu_internal_cli_head(&initial_head)
            || summary
                .and_then(|s| s.title.as_deref())
                .is_some_and(is_pigu_internal_cli_head)
            || summary
                .and_then(|s| s.preview.as_deref())
                .is_some_and(is_pigu_internal_cli_head)
            || summary
                .and_then(|s| s.cwd.as_deref())
                .is_some_and(is_pigu_internal_cli_head)
        {
            continue;
        }

        let fallback_time = if mtime > 0 { mtime } else { now_millis() };
        let header_parsed = if window.header_lines.is_empty() {
            None
        } else {
            Some(parse_agy_lines(&window.header_lines, fallback_time))
        };
        let tail_parsed = parse_agy_lines(&window.tail_lines, fallback_time);

        let created_at = header_parsed
            .as_ref()
            .filter(|p| p.created_at > 0)
            .map_or_else(
                || {
                    if tail_parsed.created_at > 0 {
                        tail_parsed.created_at
                    } else {
                        fallback_time
                    }
                },
                |p| p.created_at,
            );
        let updated_at = created_at
            .max(summary.map_or(0, |s| s.updated_at))
            .max(tail_parsed.updated_at)
            .max(window.mtime_ms);

        if ctx.is_session_blocked(&session_id, updated_at) {
            continue;
        }

        let first_user = header_parsed
            .as_ref()
            .and_then(|p| first_user_text(&p.entries))
            .or_else(|| first_user_text(&tail_parsed.entries));

        let raw_title = summary
            .and_then(|s| s.title.as_deref())
            .filter(|t| !t.trim().is_empty())
            .or(first_user)
            .or_else(|| summary.and_then(|s| s.preview.as_deref()));

        let title = raw_title.map(clean_title).unwrap_or_default();
        if title.is_empty() && tail_parsed.entries.is_empty() {
            continue;
        }
        let final_title = if title.is_empty() {
            conv_id.clone()
        } else {
            title
        };

        let sample_head = join_sample(&window.first_lines(25));
        let sample_tail = join_sample(&window.last_lines(20));
        let raw_cwd = summary
            .and_then(|s| s.cwd.clone())
            .or_else(|| extract_path_from_text(&sample_head, ctx.home_dir))
            .or_else(|| extract_path_from_text(&sample_tail, ctx.home_dir))
            .unwrap_or_default();
        let Some(cwd) = ctx.resolve_valid_cwd(&raw_cwd) else {
            continue;
        };

        let mut entries = cap_tail_entries(tail_parsed.entries);
        if entries.is_empty()
            && let Some(preview_text) = summary
                .and_then(|s| s.preview.as_deref().or(s.title.as_deref()))
                .filter(|t| !t.trim().is_empty())
        {
            entries.push(ExternalTranscriptEntry::User {
                text: preview_text.to_owned(),
                time: created_at,
            });
        }

        seen_ids.insert(session_id.clone());
        out.push(ExternalSessionSummary {
            id: session_id,
            source: ExternalSourceApp::Agy,
            source_label: ExternalSourceApp::Agy.source_label().to_owned(),
            external_id: conv_id,
            file_path: transcript.display().to_string(),
            cwd,
            title: final_title,
            model: None,
            created_at,
            updated_at,
            file_size: window.file_size,
            entries,
        });
    }

    // Summary-only conversations whose transcript file is absent on disk.
    let mut summary_entries: Vec<(&String, &AgySummaryInfo)> = summaries.iter().collect();
    summary_entries.sort_by_key(|(_, info)| std::cmp::Reverse(info.updated_at));
    let mut added_summary_only = 0_usize;
    for (conv_id, summary) in summary_entries {
        if added_summary_only >= 60 {
            break;
        }
        let session_id = make_external_session_id(ExternalSourceApp::Agy, conv_id);
        let ts = if summary.updated_at > 0 {
            summary.updated_at
        } else {
            now_millis()
        };
        if seen_ids.contains(&session_id) || ctx.is_session_blocked(&session_id, ts) {
            continue;
        }
        let title_raw = summary
            .title
            .as_deref()
            .or(summary.preview.as_deref())
            .unwrap_or("");
        if title_raw.trim().is_empty()
            || is_pigu_internal_cli_head(title_raw)
            || summary
                .preview
                .as_deref()
                .is_some_and(is_pigu_internal_cli_head)
            || summary
                .cwd
                .as_deref()
                .is_some_and(is_pigu_internal_cli_head)
        {
            continue;
        }
        let title = clean_title(title_raw);
        if title.is_empty() {
            continue;
        }
        let Some(cwd) = ctx.resolve_valid_cwd(summary.cwd.as_deref().unwrap_or("")) else {
            continue;
        };
        seen_ids.insert(session_id.clone());
        added_summary_only += 1;
        out.push(ExternalSessionSummary {
            id: session_id,
            source: ExternalSourceApp::Agy,
            source_label: ExternalSourceApp::Agy.source_label().to_owned(),
            external_id: conv_id.clone(),
            file_path: summary.db_path.clone(),
            cwd,
            title,
            model: None,
            created_at: ts,
            updated_at: ts,
            file_size: 0,
            entries: vec![ExternalTranscriptEntry::User {
                text: summary
                    .preview
                    .clone()
                    .or_else(|| summary.title.clone())
                    .unwrap_or_else(|| conv_id.clone()),
                time: ts,
            }],
        });
    }
}

struct ParsedAgy {
    entries: Vec<ExternalTranscriptEntry>,
    created_at: i64,
    updated_at: i64,
}

fn parse_agy_lines(lines: &[String], fallback_time: i64) -> ParsedAgy {
    let mut step_rows: HashMap<i64, Value> = HashMap::new();
    let mut unindexed: Vec<Value> = Vec::new();
    for line in lines {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !val.is_object() {
            continue;
        }
        if let Some(step_idx) = val.get("step_index").and_then(Value::as_i64) {
            step_rows.insert(step_idx, val);
        } else {
            unindexed.push(val);
        }
    }

    let mut indexed: Vec<(i64, Value)> = step_rows.into_iter().collect();
    indexed.sort_by_key(|(idx, _)| *idx);
    let mut ordered: Vec<Value> = indexed.into_iter().map(|(_, v)| v).collect();
    ordered.extend(unindexed);

    let mut created_at = 0_i64;
    let mut updated_at = 0_i64;
    let mut entries = Vec::new();

    for (idx, row) in ordered.iter().enumerate() {
        let parsed_ts = row
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp_ms);
        let time = parsed_ts.unwrap_or(if updated_at > 0 {
            updated_at
        } else {
            fallback_time
        });
        if parsed_ts.is_some() {
            if created_at == 0 {
                created_at = time;
            }
            updated_at = updated_at.max(time);
        }

        let row_type = row.get("type").and_then(Value::as_str).unwrap_or("");
        let content = row.get("content").and_then(Value::as_str).unwrap_or("");

        if row_type == "USER_INPUT" {
            let (user_text, has_request_tag) = extract_agy_user_text(content);
            let next_non_aux_type = ordered
                .iter()
                .skip(idx + 1)
                .find(|r| {
                    !matches!(
                        r.get("type").and_then(Value::as_str),
                        Some("SYSTEM_MESSAGE" | "ERROR_MESSAGE")
                    )
                })
                .and_then(|r| r.get("type").and_then(Value::as_str));

            let is_bare_compact =
                user_text == "/compact" && next_non_aux_type == Some("CHECKPOINT");
            let is_system_resume =
                !has_request_tag && content.trim_start().starts_with("<CONTEXT_SUMMARY>");
            let is_interruption_noise = user_text.starts_with("Error: The stream was interrupted.")
                && content.contains("<SYSTEM_MESSAGE>");

            if !is_bare_compact
                && !is_system_resume
                && !is_interruption_noise
                && !user_text.is_empty()
                && !is_injected_prompt_boilerplate(&user_text)
            {
                entries.push(ExternalTranscriptEntry::User {
                    text: user_text,
                    time,
                });
            }
            continue;
        }

        if row_type == "PLANNER_RESPONSE" {
            let thinking = row
                .get("thinking")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let text = Some(content.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if text.is_some() || thinking.is_some() {
                entries.push(ExternalTranscriptEntry::Assistant {
                    text,
                    thinking,
                    model: None,
                    time,
                });
            }
        }
    }

    ParsedAgy {
        entries,
        created_at,
        updated_at,
    }
}

fn extract_agy_user_text(content: &str) -> (String, bool) {
    let without_summary = strip_tag_block(content, "<CONTEXT_SUMMARY>", "</CONTEXT_SUMMARY>");
    if let Some(inner) = extract_tag_inner(&without_summary, "<USER_REQUEST>", "</USER_REQUEST>") {
        return (strip_ide_metadata_tags(inner), true);
    }
    (strip_ide_metadata_tags(&without_summary), false)
}

// ---------------------------------------------------------------------------
// 2. Codex Discovery
// ---------------------------------------------------------------------------

struct CodexThreadRow {
    id: String,
    rollout_path: Option<String>,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    cwd: Option<String>,
    title: Option<String>,
    name: Option<String>,
    first_user_message: Option<String>,
    model: Option<String>,
}

fn discover_codex(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let codex_root = std::env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| ctx.home_dir.join(".codex"), PathBuf::from);
    if !codex_root.is_dir() {
        return;
    }

    let mut titles_by_id: HashMap<String, String> = HashMap::new();
    if let Ok(raw) = std::fs::read_to_string(codex_root.join("session_index.jsonl")) {
        for line in raw.lines() {
            if let Ok(val) = serde_json::from_str::<Value>(line)
                && let Some(id) = val.get("id").and_then(Value::as_str)
                && let Some(name) = val.get("thread_name").and_then(Value::as_str)
                && !name.trim().is_empty()
            {
                titles_by_id.insert(id.to_owned(), name.trim().to_owned());
            }
        }
    }

    // 1. Read Codex `state_*.sqlite` threads (newest sqlite file first).
    let sqlite_rows = load_codex_sqlite_threads(&codex_root);
    let mut by_cwd_count: HashMap<String, usize> = HashMap::new();
    let mut processed_sqlite = 0_usize;
    for row in sqlite_rows {
        if processed_sqlite >= 200 {
            break;
        }
        if row.id.trim().is_empty() {
            continue;
        }
        let cwd_key = row
            .cwd
            .as_deref()
            .unwrap_or("__history__")
            .to_ascii_lowercase();
        let cnt = by_cwd_count.entry(cwd_key).or_insert(0);
        if *cnt >= 40 {
            continue;
        }
        *cnt += 1;
        processed_sqlite += 1;

        let session_id = make_external_session_id(ExternalSourceApp::Codex, &row.id);
        if seen_ids.contains(&session_id) {
            continue;
        }

        let created_ms = row.created_at.map(normalize_unix_millis);
        let updated_ms = row.updated_at.map(normalize_unix_millis);
        let explicit_title = row
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                row.title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let rollout_path = row
            .rollout_path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_default();

        if let Some(summary) = parse_codex_rollout(
            ctx,
            &rollout_path,
            &row.id,
            &session_id,
            &titles_by_id,
            row.cwd.as_deref(),
            explicit_title,
            row.first_user_message.as_deref(),
            created_ms,
            updated_ms,
            row.model.as_deref(),
        ) {
            seen_ids.insert(session_id);
            out.push(summary);
        }
    }

    // 2. Scan `sessions/` and `archived_sessions/` newest-first for any remaining rollouts.
    let mut file_candidates: Vec<(PathBuf, i64)> = Vec::new();
    for dir in [
        codex_root.join("sessions"),
        codex_root.join("archived_sessions"),
    ] {
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_jsonl_files(&dir, 5, &mut files);
        for f in files {
            let mtime = file_mtime_ms(&f);
            file_candidates.push((f, mtime));
        }
    }
    file_candidates.sort_by_key(|c| std::cmp::Reverse(c.1));

    for (file_path, _) in file_candidates.into_iter().take(150) {
        let stem = file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("codex");
        let external_id = extract_uuid_suffix(stem).unwrap_or_else(|| stem.to_owned());
        let session_id = make_external_session_id(ExternalSourceApp::Codex, &external_id);
        if seen_ids.contains(&session_id) {
            continue;
        }
        if let Some(summary) = parse_codex_rollout(
            ctx,
            &file_path,
            &external_id,
            &session_id,
            &titles_by_id,
            None,
            None,
            None,
            None,
            None,
            None,
        ) {
            seen_ids.insert(session_id);
            out.push(summary);
        }
    }
}

fn load_codex_sqlite_threads(codex_root: &Path) -> Vec<CodexThreadRow> {
    let Ok(entries) = std::fs::read_dir(codex_root) else {
        return Vec::new();
    };
    let mut sqlite_files: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if let Some(num_str) = lower
            .strip_prefix("state_")
            .and_then(|s| s.strip_suffix(".sqlite"))
            && let Ok(num) = num_str.parse::<u64>()
        {
            sqlite_files.push((num, entry.path()));
        }
    }
    sqlite_files.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
    let Some((_, latest_db)) = sqlite_files.first() else {
        return Vec::new();
    };

    query_external_sqlite_readonly_or_copy(latest_db, |conn| {
        let has_model = sqlite_table_has_column(conn, "threads", "model");
        let has_name = sqlite_table_has_column(conn, "threads", "name");
        let model_expr = if has_model { "model" } else { "NULL AS model" };
        let name_expr = if has_name { "name" } else { "NULL AS name" };
        let sql = format!(
            "SELECT id, rollout_path, created_at, updated_at, cwd, title, {name_expr}, first_user_message, {model_expr}
             FROM threads
             WHERE archived = 0
             ORDER BY updated_at DESC
             LIMIT 300"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok(CodexThreadRow {
                id: r.get(0)?,
                rollout_path: r.get(1)?,
                created_at: r.get(2)?,
                updated_at: r.get(3)?,
                cwd: r.get(4)?,
                title: r.get(5)?,
                name: r.get(6)?,
                first_user_message: r.get(7)?,
                model: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows.flatten() {
            out.push(row);
        }
        Ok(out)
    })
    .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn parse_codex_rollout(
    ctx: &ScanContext<'_>,
    file_path: &Path,
    external_id: &str,
    session_id: &str,
    titles_by_id: &HashMap<String, String>,
    fallback_cwd: Option<&str>,
    fallback_title: Option<&str>,
    fallback_first_user: Option<&str>,
    fallback_created_at: Option<i64>,
    fallback_updated_at: Option<i64>,
    fallback_model: Option<&str>,
) -> Option<ExternalSessionSummary> {
    if fallback_cwd.is_some_and(is_pigu_internal_cli_head)
        || fallback_title.is_some_and(is_pigu_internal_cli_head)
        || fallback_first_user.is_some_and(is_pigu_internal_cli_head)
    {
        return None;
    }

    let window = if file_path.is_file() {
        read_jsonl_head_and_tail(file_path)
    } else {
        None
    };

    let (file_mtime, file_size) = window
        .as_ref()
        .map_or((0_i64, 0_u64), |w| (w.mtime_ms, w.file_size));

    if let Some(ref w) = window {
        let head_sample = join_sample(&w.first_lines(8));
        if is_pigu_internal_cli_head(&head_sample) {
            return None;
        }
    }

    let fallback_time = fallback_updated_at
        .filter(|&t| t > 0)
        .or_else(|| (file_mtime > 0).then_some(file_mtime))
        .unwrap_or_else(now_millis);

    let header_parsed = window
        .as_ref()
        .filter(|w| !w.header_lines.is_empty())
        .map(|w| {
            parse_codex_lines(
                &w.header_lines,
                fallback_created_at.unwrap_or(fallback_time),
            )
        });
    if header_parsed.as_ref().is_some_and(|p| p.is_subagent) {
        return None;
    }

    let tail_parsed = window
        .as_ref()
        .map(|w| parse_codex_lines(&w.tail_lines, fallback_time));
    if tail_parsed.as_ref().is_some_and(|p| p.is_subagent) {
        return None;
    }

    let raw_cwd = fallback_cwd
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            tail_parsed
                .as_ref()
                .and_then(|p| (!p.cwd.is_empty()).then(|| p.cwd.clone()))
        })
        .or_else(|| {
            header_parsed
                .as_ref()
                .and_then(|p| (!p.cwd.is_empty()).then(|| p.cwd.clone()))
        })
        .unwrap_or_default();
    if is_pigu_internal_cli_head(&raw_cwd) {
        return None;
    }

    let model = tail_parsed
        .as_ref()
        .and_then(|p| (!p.model.is_empty()).then_some(p.model.clone()))
        .or_else(|| {
            header_parsed
                .as_ref()
                .and_then(|p| (!p.model.is_empty()).then_some(p.model.clone()))
        })
        .or_else(|| {
            fallback_model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    let created_at = fallback_created_at
        .filter(|&t| t > 0)
        .or_else(|| {
            header_parsed
                .as_ref()
                .filter(|p| p.created_at > 0)
                .map(|p| p.created_at)
        })
        .or_else(|| {
            tail_parsed
                .as_ref()
                .filter(|p| p.created_at > 0)
                .map(|p| p.created_at)
        })
        .unwrap_or(fallback_time);
    let updated_at = created_at
        .max(fallback_updated_at.unwrap_or(0))
        .max(tail_parsed.as_ref().map_or(0, |p| p.updated_at))
        .max(file_mtime);

    if ctx.is_session_blocked(session_id, updated_at) {
        return None;
    }

    let cleaned_fallback_user = fallback_first_user
        .map(strip_ide_metadata_tags)
        .filter(|s| !s.is_empty() && !is_injected_prompt_boilerplate(s));

    let mut entries = tail_parsed
        .map(|p| cap_tail_entries(p.entries))
        .unwrap_or_default();
    if entries.is_empty()
        && let Some(ref fu) = cleaned_fallback_user
    {
        entries.push(ExternalTranscriptEntry::User {
            text: fu.clone(),
            time: created_at,
        });
    }

    let first_user = header_parsed
        .as_ref()
        .and_then(|p| first_user_text(&p.entries))
        .or_else(|| first_user_text(&entries));

    let cleaned_fallback_title = fallback_title
        .map(clean_title)
        .filter(|s| !s.is_empty() && !is_injected_prompt_boilerplate(s));

    if entries.is_empty()
        && cleaned_fallback_title.is_none()
        && !titles_by_id.contains_key(external_id)
    {
        return None;
    }

    let chosen_title = titles_by_id
        .get(external_id)
        .map(|t| clean_title(t))
        .filter(|t| !t.is_empty())
        .or(cleaned_fallback_title)
        .or_else(|| first_user.map(clean_title).filter(|t| !t.is_empty()))
        .or_else(|| {
            cleaned_fallback_user
                .as_deref()
                .map(clean_title)
                .filter(|t| !t.is_empty())
        })?;

    if entries.is_empty() {
        entries.push(ExternalTranscriptEntry::User {
            text: chosen_title.clone(),
            time: created_at,
        });
    }

    let cwd = ctx.resolve_valid_cwd(&raw_cwd)?;

    Some(ExternalSessionSummary {
        id: session_id.to_owned(),
        source: ExternalSourceApp::Codex,
        source_label: ExternalSourceApp::Codex.source_label().to_owned(),
        external_id: external_id.to_owned(),
        file_path: file_path.display().to_string(),
        cwd,
        title: chosen_title,
        model,
        created_at,
        updated_at,
        file_size,
        entries,
    })
}

struct ParsedCodex {
    cwd: String,
    model: String,
    created_at: i64,
    updated_at: i64,
    is_subagent: bool,
    entries: Vec<ExternalTranscriptEntry>,
}

fn parse_codex_lines(lines: &[String], fallback_time: i64) -> ParsedCodex {
    let mut cwd = String::new();
    let mut model = String::new();
    let mut created_at = 0_i64;
    let mut updated_at = 0_i64;
    let mut is_subagent = false;
    let mut entries: Vec<ExternalTranscriptEntry> = Vec::new();
    let mut pending_thinking: Vec<String> = Vec::new();

    for line in lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = row.get("payload");
        let parsed_ts = row
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp_ms);
        let time = parsed_ts.unwrap_or(if updated_at > 0 {
            updated_at
        } else {
            fallback_time
        });
        if parsed_ts.is_some() {
            if created_at == 0 {
                created_at = time;
            }
            updated_at = updated_at.max(time);
        }

        let row_type = row.get("type").and_then(Value::as_str).unwrap_or("");
        if row_type == "session_meta" || row_type == "turn_context" {
            if row_type == "session_meta"
                && payload
                    .and_then(|p| p.get("source"))
                    .and_then(Value::as_object)
                    .is_some_and(|obj| obj.contains_key("subagent"))
            {
                is_subagent = true;
            }
            if cwd.is_empty()
                && let Some(c) = payload
                    .and_then(|p| p.get("cwd"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                c.clone_into(&mut cwd);
            }
            if let Some(m) = payload
                .and_then(|p| p.get("model"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                m.clone_into(&mut model);
            }
            if row_type == "session_meta" && parsed_ts.is_some() {
                created_at = time;
            }
            continue;
        }

        if row_type == "event_msg"
            && let Some(p) = payload
        {
            let ptype = p.get("type").and_then(Value::as_str).unwrap_or("");
            if let Some(msg) = p.get("message").and_then(Value::as_str) {
                let cleaned = strip_ide_metadata_tags(msg);
                if ptype == "user_message"
                    && !cleaned.is_empty()
                    && !is_injected_prompt_boilerplate(&cleaned)
                {
                    pending_thinking.clear();
                    push_codex_user_deduped(&mut entries, cleaned, time);
                } else if ptype == "agent_message" && !cleaned.is_empty() {
                    let thinking = take_thinking(&mut pending_thinking);
                    push_codex_assistant_deduped(&mut entries, cleaned, thinking, &model, time);
                } else if ptype == "agent_reasoning"
                    && !cleaned.is_empty()
                    && pending_thinking.last().map(String::as_str) != Some(cleaned.as_str())
                {
                    pending_thinking.push(cleaned);
                }
            }
            if ptype == "item_completed"
                && let Some(item) = p.get("item")
            {
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                let raw_text = item
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|arr| extract_text_from_content_array(arr))
                    .or_else(|| {
                        item.get("summary_text")
                            .and_then(Value::as_array)
                            .map(|arr| extract_text_from_content_array(arr))
                    })
                    .unwrap_or_default();
                let cleaned = strip_ide_metadata_tags(&raw_text);
                if item_type == "UserMessage"
                    && !cleaned.is_empty()
                    && !is_injected_prompt_boilerplate(&cleaned)
                {
                    pending_thinking.clear();
                    push_codex_user_deduped(&mut entries, cleaned, time);
                } else if item_type == "AgentMessage" && !cleaned.is_empty() {
                    let thinking = take_thinking(&mut pending_thinking);
                    push_codex_assistant_deduped(&mut entries, cleaned, thinking, &model, time);
                } else if item_type == "Reasoning"
                    && !cleaned.is_empty()
                    && pending_thinking.last().map(String::as_str) != Some(cleaned.as_str())
                {
                    pending_thinking.push(cleaned);
                }
            }
            continue;
        }

        if row_type == "response_item"
            && let Some(p) = payload
        {
            let sub = p.get("type").and_then(Value::as_str).unwrap_or("");
            if sub == "reasoning" {
                let summary_text = p
                    .get("summary")
                    .and_then(Value::as_array)
                    .map(|arr| extract_text_from_content_array(arr))
                    .or_else(|| {
                        p.get("content")
                            .and_then(Value::as_array)
                            .map(|arr| extract_text_from_content_array(arr))
                    })
                    .unwrap_or_default();
                if !summary_text.is_empty()
                    && pending_thinking.last().map(String::as_str) != Some(summary_text.as_str())
                {
                    pending_thinking.push(summary_text);
                }
            } else if sub == "message" {
                let role = p.get("role").and_then(Value::as_str).unwrap_or("");
                let raw_text = p
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|arr| extract_text_from_content_array(arr))
                    .or_else(|| p.get("content").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                let cleaned = strip_ide_metadata_tags(&raw_text);
                if role == "user"
                    && !cleaned.is_empty()
                    && !is_injected_prompt_boilerplate(&cleaned)
                {
                    pending_thinking.clear();
                    push_codex_user_deduped(&mut entries, cleaned, time);
                } else if role == "assistant" && !cleaned.is_empty() {
                    let thinking = take_thinking(&mut pending_thinking);
                    push_codex_assistant_deduped(&mut entries, cleaned, thinking, &model, time);
                }
            }
            continue;
        }

        // Legacy/compact Codex format fallback (e.g. unit tests or simple user lines).
        if row_type == "user" {
            if cwd.is_empty()
                && let Some(c) = payload
                    .and_then(|p| p.get("cwd"))
                    .and_then(Value::as_str)
                    .or_else(|| row.get("cwd").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                c.clone_into(&mut cwd);
            }
            let raw_text = payload
                .and_then(|p| p.get("content"))
                .or_else(|| row.get("content"))
                .map(extract_text_from_json_value)
                .unwrap_or_default();
            let cleaned = strip_ide_metadata_tags(&raw_text);
            if !cleaned.is_empty() && !is_injected_prompt_boilerplate(&cleaned) {
                push_codex_user_deduped(&mut entries, cleaned, time);
            }
        }
    }

    ParsedCodex {
        cwd,
        model,
        created_at,
        updated_at,
        is_subagent,
        entries,
    }
}

fn take_thinking(pending: &mut Vec<String>) -> Option<String> {
    if pending.is_empty() {
        return None;
    }
    let joined = pending.join("\n\n");
    pending.clear();
    (!joined.trim().is_empty()).then_some(joined)
}

fn push_codex_user_deduped(entries: &mut Vec<ExternalTranscriptEntry>, text: String, time: i64) {
    if let Some(ExternalTranscriptEntry::User {
        text: prev_text,
        time: prev_time,
    }) = entries.last()
        && *prev_text == text
        && prev_time.abs_diff(time) <= 10_000
    {
        return;
    }
    entries.push(ExternalTranscriptEntry::User { text, time });
}

fn push_codex_assistant_deduped(
    entries: &mut Vec<ExternalTranscriptEntry>,
    text: String,
    thinking: Option<String>,
    model: &str,
    time: i64,
) {
    if let Some(ExternalTranscriptEntry::Assistant {
        text: Some(prev_text),
        thinking: prev_thinking,
        time: prev_time,
        ..
    }) = entries.last_mut()
        && *prev_text == text
        && prev_time.abs_diff(time) <= 10_000
    {
        if prev_thinking.is_none() && thinking.is_some() {
            *prev_thinking = thinking;
        }
        return;
    }
    entries.push(ExternalTranscriptEntry::Assistant {
        text: Some(text),
        thinking,
        model: (!model.is_empty()).then(|| model.to_owned()),
        time,
    });
}

// ---------------------------------------------------------------------------
// 3. Claude Code Discovery
// ---------------------------------------------------------------------------

fn discover_claude(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let claude_root = std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| ctx.home_dir.join(".claude"), PathBuf::from);
    let projects_root = claude_root.join("projects");

    if projects_root.is_dir() {
        let mut all_files = Vec::new();
        collect_jsonl_files(&projects_root, 3, &mut all_files);
        let primary: Vec<PathBuf> = all_files
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with("agent-"))
            })
            .collect();
        let picked = select_recent_files_by_parent(primary, 30, 180);

        for file_path in picked {
            let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let session_id = make_external_session_id(ExternalSourceApp::Claude, stem);
            if seen_ids.contains(&session_id) {
                continue;
            }
            let Some(window) = read_jsonl_head_and_tail(&file_path) else {
                continue;
            };
            if window.tail_lines.is_empty() && window.header_lines.is_empty() {
                continue;
            }
            let head_sample = join_sample(&window.first_lines(8));
            if is_pigu_internal_cli_head(&head_sample) {
                continue;
            }

            let fallback_time = if window.mtime_ms > 0 {
                window.mtime_ms
            } else {
                now_millis()
            };
            let header_parsed = if window.header_lines.is_empty() {
                None
            } else {
                Some(parse_claude_lines(&window.header_lines, fallback_time))
            };
            let tail_parsed = parse_claude_lines(&window.tail_lines, fallback_time);

            let parent_encoded = file_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("");
            let inferred_folder =
                resolve_encoded_project_folder(parent_encoded).unwrap_or_default();
            let raw_cwd = if !tail_parsed.cwd.is_empty() {
                tail_parsed.cwd.clone()
            } else if let Some(hc) = header_parsed.as_ref().filter(|p| !p.cwd.is_empty()) {
                hc.cwd.clone()
            } else {
                inferred_folder
            };
            if is_pigu_internal_cli_head(&raw_cwd) {
                continue;
            }

            let created_at = header_parsed
                .as_ref()
                .filter(|p| p.created_at > 0)
                .map_or_else(
                    || {
                        if tail_parsed.created_at > 0 {
                            tail_parsed.created_at
                        } else {
                            fallback_time
                        }
                    },
                    |p| p.created_at,
                );
            let updated_at = created_at.max(tail_parsed.updated_at).max(window.mtime_ms);
            if ctx.is_session_blocked(&session_id, updated_at) {
                continue;
            }

            let explicit_title = if tail_parsed.title.is_empty() {
                header_parsed
                    .as_ref()
                    .and_then(|p| (!p.title.is_empty()).then_some(p.title.as_str()))
            } else {
                Some(tail_parsed.title.as_str())
            };
            let first_user = header_parsed
                .as_ref()
                .and_then(|p| first_user_text(&p.entries))
                .or_else(|| first_user_text(&tail_parsed.entries));

            if tail_parsed.entries.is_empty() && explicit_title.is_none() {
                continue;
            }

            let title = explicit_title
                .map(clean_title)
                .filter(|t| !t.is_empty())
                .or_else(|| first_user.map(clean_title).filter(|t| !t.is_empty()))
                .unwrap_or_else(|| stem.to_owned());

            let model = if tail_parsed.model.is_empty() {
                header_parsed
                    .as_ref()
                    .and_then(|p| (!p.model.is_empty()).then_some(p.model.clone()))
            } else {
                Some(tail_parsed.model.clone())
            };

            let Some(cwd) = ctx.resolve_valid_cwd(&raw_cwd) else {
                continue;
            };

            seen_ids.insert(session_id.clone());
            out.push(ExternalSessionSummary {
                id: session_id,
                source: ExternalSourceApp::Claude,
                source_label: ExternalSourceApp::Claude.source_label().to_owned(),
                external_id: stem.to_owned(),
                file_path: file_path.display().to_string(),
                cwd,
                title,
                model,
                created_at,
                updated_at,
                file_size: window.file_size,
                entries: cap_tail_entries(tail_parsed.entries),
            });
        }
    }

    // Fallback scan of `~/.claude/history.jsonl` for sessions not found in `projects/`.
    let history_path = claude_root.join("history.jsonl");
    if let Some(window) = read_jsonl_head_and_tail(&history_path) {
        let mut by_sid: HashMap<String, (String, i64, i64, Vec<ExternalTranscriptEntry>)> =
            HashMap::new();
        for line in &window.tail_lines {
            let Ok(val) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let Some(sid) = val
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(proj) = val
                .get("project")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let raw_display = val.get("display").and_then(Value::as_str).unwrap_or("");
            let text = strip_ide_metadata_tags(raw_display);
            if text.is_empty() || text.starts_with('/') || is_pigu_internal_cli_head(&text) {
                continue;
            }
            let ts = val
                .get("timestamp")
                .and_then(Value::as_i64)
                .unwrap_or_else(now_millis);
            let entry = by_sid
                .entry(sid.to_owned())
                .or_insert_with(|| (proj.to_owned(), ts, ts, Vec::new()));
            entry.2 = entry.2.max(ts);
            entry
                .3
                .push(ExternalTranscriptEntry::User { text, time: ts });
        }

        let mut sorted: Vec<_> = by_sid.into_iter().collect();
        sorted.sort_by_key(|(_, item)| std::cmp::Reverse(item.2));
        let mut added = 0_usize;
        let mut by_proj: HashMap<String, usize> = HashMap::new();
        for (sid, (proj, created_at, updated_at, prompts)) in sorted {
            if added >= 80 {
                break;
            }
            let session_id = make_external_session_id(ExternalSourceApp::Claude, &sid);
            if seen_ids.contains(&session_id) || ctx.is_session_blocked(&session_id, updated_at) {
                continue;
            }
            let cnt = by_proj.entry(proj.to_ascii_lowercase()).or_insert(0);
            if *cnt >= 15 {
                continue;
            }
            let Some(first_text) = first_user_text(&prompts) else {
                continue;
            };
            let title = clean_title(first_text);
            if title.is_empty() {
                continue;
            }
            let Some(cwd) = ctx.resolve_valid_cwd(&proj) else {
                continue;
            };
            *cnt += 1;
            added += 1;
            seen_ids.insert(session_id.clone());
            out.push(ExternalSessionSummary {
                id: session_id,
                source: ExternalSourceApp::Claude,
                source_label: ExternalSourceApp::Claude.source_label().to_owned(),
                external_id: sid,
                file_path: history_path.display().to_string(),
                cwd,
                title,
                model: None,
                created_at,
                updated_at,
                file_size: window.file_size,
                entries: cap_tail_entries(prompts),
            });
        }
    }
}

struct ParsedClaude {
    cwd: String,
    title: String,
    model: String,
    created_at: i64,
    updated_at: i64,
    entries: Vec<ExternalTranscriptEntry>,
}

fn parse_claude_lines(lines: &[String], fallback_time: i64) -> ParsedClaude {
    let mut cwd = String::new();
    let mut relocated_cwd = String::new();
    let mut custom_title = String::new();
    let mut ai_title = String::new();
    let mut model = String::new();
    let mut created_at = 0_i64;
    let mut updated_at = 0_i64;
    let mut entries = Vec::new();

    for line in lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if cwd.is_empty()
            && let Some(c) = row
                .get("cwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            c.clone_into(&mut cwd);
        }

        let row_type = row.get("type").and_then(Value::as_str).unwrap_or("");
        if row_type == "relocated"
            && let Some(rc) = row
                .get("relocatedCwd")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            rc.clone_into(&mut relocated_cwd);
        }
        if row_type == "custom-title"
            && let Some(ct) = row
                .get("customTitle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            ct.clone_into(&mut custom_title);
        }
        if row_type == "ai-title"
            && let Some(at) = row
                .get("aiTitle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            at.clone_into(&mut ai_title);
        }

        let parsed_ts = row
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp_ms);
        let time = parsed_ts.unwrap_or(if updated_at > 0 {
            updated_at
        } else {
            fallback_time
        });
        if parsed_ts.is_some() {
            if created_at == 0 {
                created_at = time;
            }
            updated_at = updated_at.max(time);
        }

        if row.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
            || row.get("isMeta").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }

        if row_type == "user" {
            let raw_content = row
                .pointer("/message/content")
                .or_else(|| row.get("content"));
            let raw_text = raw_content
                .map(extract_text_from_json_value)
                .unwrap_or_default();
            let cleaned = strip_ide_metadata_tags(&raw_text);
            if !cleaned.is_empty() && !is_injected_prompt_boilerplate(&cleaned) {
                entries.push(ExternalTranscriptEntry::User {
                    text: cleaned,
                    time,
                });
            }
            continue;
        }

        if row_type == "assistant" {
            if let Some(raw_m) = row
                .pointer("/message/model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "<synthetic>" && !s.starts_with('<'))
            {
                strip_claude_date_suffix(raw_m).clone_into(&mut model);
            }
            let raw_content = row.pointer("/message/content");
            let (text, thinking) = extract_assistant_text_and_thinking(raw_content);
            if text.is_some() || thinking.is_some() {
                entries.push(ExternalTranscriptEntry::Assistant {
                    text,
                    thinking,
                    model: (!model.is_empty()).then(|| model.clone()),
                    time,
                });
            }
        }
    }

    ParsedClaude {
        cwd: if relocated_cwd.is_empty() {
            cwd
        } else {
            relocated_cwd
        },
        title: if custom_title.is_empty() {
            ai_title
        } else {
            custom_title
        },
        model,
        created_at,
        updated_at,
        entries,
    }
}

fn strip_claude_date_suffix(model: &str) -> &str {
    if model.len() > 9 {
        let (head, tail) = model.split_at(model.len() - 9);
        if tail.starts_with('-') && tail[1..].bytes().all(|b| b.is_ascii_digit()) {
            return head;
        }
    }
    model
}

// ---------------------------------------------------------------------------
// 4. Pi Discovery (`~/.pi/agent/sessions/**/*.jsonl`)
// ---------------------------------------------------------------------------

fn discover_pi(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let sessions_root = ctx.home_dir.join(".pi").join("agent").join("sessions");
    if !sessions_root.is_dir() {
        return;
    }

    let mut all_files = Vec::new();
    collect_jsonl_files(&sessions_root, 4, &mut all_files);
    let picked = select_recent_files_by_parent(all_files, 30, 120);

    for file_path in picked {
        // CRITICAL: Match TS `scanPi`: external_id is the forward-slash relative path under
        // `~/.pi/agent/sessions` (e.g. `--Users-foo-pipe-net--/2026-12-20_abc.jsonl`).
        let Some(rel) = relative_posix_path(&sessions_root, &file_path) else {
            continue;
        };
        let session_id = make_external_session_id(ExternalSourceApp::Pi, &rel);
        if seen_ids.contains(&session_id) {
            continue;
        }

        let Some(window) = read_jsonl_head_and_tail(&file_path) else {
            continue;
        };
        if window.tail_lines.is_empty() && window.header_lines.is_empty() {
            continue;
        }

        let fallback_time = if window.mtime_ms > 0 {
            window.mtime_ms
        } else {
            now_millis()
        };

        let mut cwd = String::new();
        let mut model: Option<String> = None;
        let mut created_at = 0_i64;
        let mut updated_at = 0_i64;
        let mut header_first_user: Option<String> = None;

        for line in &window.header_lines {
            let Ok(val) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if cwd.is_empty()
                && val.get("type").and_then(Value::as_str) == Some("session")
                && let Some(c) = val
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                c.clone_into(&mut cwd);
            }
            if created_at == 0
                && let Some(ts) = val
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(parse_iso_timestamp_ms)
            {
                created_at = ts;
            }
            if header_first_user.is_none()
                && let Some(ExternalTranscriptEntry::User { text, .. }) =
                    parse_pi_message_line(&val, fallback_time)
            {
                header_first_user = Some(text);
            }
        }

        let mut entries = Vec::new();
        for line in &window.tail_lines {
            let Ok(val) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let parsed_ts = val
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_iso_timestamp_ms);
            let time = parsed_ts.unwrap_or(if updated_at > 0 {
                updated_at
            } else {
                fallback_time
            });
            if parsed_ts.is_some() {
                if created_at == 0 {
                    created_at = time;
                }
                updated_at = updated_at.max(time);
            }

            let row_type = val.get("type").and_then(Value::as_str).unwrap_or("");
            if row_type == "session" && cwd.is_empty() {
                if let Some(c) = val
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    c.clone_into(&mut cwd);
                }
                continue;
            }
            if row_type == "model_change" {
                if let Some(m) = val
                    .get("modelId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    model = Some(m.to_owned());
                }
                continue;
            }
            if let Some(entry) = parse_pi_message_line(&val, time) {
                if let ExternalTranscriptEntry::Assistant {
                    model: Some(ref m), ..
                } = entry
                {
                    model = Some(m.clone());
                }
                entries.push(entry);
            }
        }

        if cwd.is_empty()
            && let Some(decoded) = resolve_dsh_encoded_folder(&file_path)
        {
            cwd = decoded;
        }

        let final_created = if created_at > 0 {
            created_at
        } else {
            fallback_time
        };
        let final_updated = final_created.max(updated_at).max(window.mtime_ms);
        if ctx.is_session_blocked(&session_id, final_updated) {
            continue;
        }

        let first_user = header_first_user
            .as_deref()
            .or_else(|| first_user_text(&entries));
        let Some(first_user_raw) = first_user else {
            // Skip empty Pi session files that contain no human prompt (never invent "Pi Session").
            continue;
        };
        if is_pigu_internal_cli_head(first_user_raw) || is_pigu_internal_cli_head(&cwd) {
            continue;
        }
        let title = clean_title(first_user_raw);
        if title.is_empty() {
            continue;
        }

        let Some(valid_cwd) = ctx.resolve_valid_cwd(&cwd) else {
            continue;
        };

        seen_ids.insert(session_id.clone());
        out.push(ExternalSessionSummary {
            id: session_id,
            source: ExternalSourceApp::Pi,
            source_label: ExternalSourceApp::Pi.source_label().to_owned(),
            external_id: rel,
            file_path: file_path.display().to_string(),
            cwd: valid_cwd,
            title,
            model,
            created_at: final_created,
            updated_at: final_updated,
            file_size: window.file_size,
            entries: cap_tail_entries(entries),
        });
    }
}

fn parse_pi_message_line(val: &Value, time: i64) -> Option<ExternalTranscriptEntry> {
    let row_type = val.get("type").and_then(Value::as_str);
    // Pi wraps messages as `{"type":"message","message":{"role":"user"|"assistant","content":...}}`.
    let (role, content_val, msg_model) = if row_type == Some("message") {
        let msg = val.get("message")?;
        (
            msg.get("role").and_then(Value::as_str)?,
            msg.get("content")?,
            msg.get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        )
    } else {
        let role = val.get("role").and_then(Value::as_str)?;
        (
            role,
            val.get("content")?,
            val.get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        )
    };

    if matches!(role, "user" | "human") {
        let raw_text = extract_text_from_json_value(content_val);
        let cleaned = strip_ide_metadata_tags(&raw_text);
        if cleaned.is_empty() || is_injected_prompt_boilerplate(&cleaned) {
            return None;
        }
        return Some(ExternalTranscriptEntry::User {
            text: cleaned,
            time,
        });
    }

    if role == "assistant" {
        let (text, thinking) = extract_assistant_text_and_thinking(Some(content_val));
        if text.is_some() || thinking.is_some() {
            return Some(ExternalTranscriptEntry::Assistant {
                text,
                thinking,
                model: msg_model,
                time,
            });
        }
    }

    None
}

// ---------------------------------------------------------------------------
// 5. DeepSeek Harness (DSH) Discovery
// ---------------------------------------------------------------------------

fn discover_dsh(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let dsh_root = std::env::var("DSH_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| ctx.home_dir.join(".dsh"), PathBuf::from);
    if !dsh_root.is_dir() {
        return;
    }

    // 1. Scan `storages/session_projcache/sessions/*.json` (matches TS `fromProjCache`).
    let proj_cache = dsh_root
        .join("storages")
        .join("session_projcache")
        .join("sessions");
    if let Ok(entries) = std::fs::read_dir(&proj_cache) {
        let mut cache_files: Vec<(PathBuf, i64)> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .map(|p| {
                let m = file_mtime_ms(&p);
                (p, m)
            })
            .collect();
        cache_files.sort_by_key(|c| std::cmp::Reverse(c.1));

        for (full_path, mtime) in cache_files.into_iter().take(80) {
            let Some(external_id) = full_path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let session_id =
                make_external_session_id(ExternalSourceApp::DeepSeekHarness, external_id);
            if seen_ids.contains(&session_id) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&full_path) else {
                continue;
            };
            let Ok(decoded) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(record) = decoded.get("record") else {
                continue;
            };
            let cwd_raw = record
                .pointer("/rows/workingDirectory/val")
                .and_then(Value::as_str)
                .or_else(|| record.pointer("/identity/cwd").and_then(Value::as_str))
                .unwrap_or("");
            let first_raw = record
                .pointer("/rows/titleInput/val/first/text")
                .and_then(Value::as_str)
                .unwrap_or("");
            if is_pigu_internal_cli_head(first_raw) || is_pigu_internal_cli_head(cwd_raw) {
                continue;
            }
            let first_text = strip_ide_metadata_tags(first_raw);
            let title_candidate = record
                .pointer("/rows/title/val")
                .and_then(Value::as_str)
                .map_or("", str::trim);
            let chosen_raw =
                if !title_candidate.is_empty() && !is_dsh_broken_fallback_title(title_candidate) {
                    title_candidate
                } else {
                    first_text.as_str()
                };
            let cleaned_title = clean_title(chosen_raw);
            if first_text.is_empty()
                || cleaned_title.is_empty()
                || is_dsh_broken_fallback_title(&cleaned_title)
            {
                continue;
            }
            let created_at = record
                .pointer("/identity/createdAt")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| if mtime > 0 { mtime } else { now_millis() });
            let updated_at = created_at.max(mtime);
            if ctx.is_session_blocked(&session_id, updated_at) {
                continue;
            }
            let Some(cwd) = ctx.resolve_valid_cwd(cwd_raw) else {
                continue;
            };

            seen_ids.insert(session_id.clone());
            out.push(ExternalSessionSummary {
                id: session_id,
                source: ExternalSourceApp::DeepSeekHarness,
                source_label: ExternalSourceApp::DeepSeekHarness.source_label().to_owned(),
                external_id: external_id.to_owned(),
                file_path: full_path.display().to_string(),
                cwd,
                title: cleaned_title,
                model: None,
                created_at,
                updated_at,
                file_size: 0,
                entries: vec![ExternalTranscriptEntry::User {
                    text: first_text,
                    time: created_at,
                }],
            });
        }
    }

    // 2. Scan plain `.jsonl` files under `~/.dsh/sessions`.
    let sessions_dir = dsh_root.join("sessions");
    if sessions_dir.is_dir() {
        discover_generic_jsonl_source(
            ctx,
            &sessions_dir,
            ExternalSourceApp::DeepSeekHarness,
            None,
            seen_ids,
            out,
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Cursor, Grok, WorkBuddy Discovery
// ---------------------------------------------------------------------------

fn discover_cursor(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let root = ctx.home_dir.join(".cursor").join("projects");
    if root.is_dir() {
        discover_generic_jsonl_source(
            ctx,
            &root,
            ExternalSourceApp::Cursor,
            Some("agent-transcripts"),
            seen_ids,
            out,
        );
    }
}

fn discover_grok(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let grok_root = ctx.home_dir.join(".grok");
    if !grok_root.is_dir() {
        return;
    }

    let mut summary_files: Vec<(PathBuf, i64)> = Vec::new();
    for root in [
        grok_root.join("sessions"),
        grok_root.join("archived_sessions"),
    ] {
        if !root.is_dir() {
            continue;
        }
        let mut found = Vec::new();
        collect_named_files(&root, "summary.json", 4, &mut found);
        for f in found {
            let m = file_mtime_ms(&f);
            summary_files.push((f, m));
        }
    }
    summary_files.sort_by_key(|c| std::cmp::Reverse(c.1));

    for (summary_path, mtime) in summary_files.into_iter().take(60) {
        let Ok(raw) = std::fs::read_to_string(&summary_path) else {
            continue;
        };
        let Ok(decoded) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(external_id) = decoded
            .pointer("/info/id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let session_id = make_external_session_id(ExternalSourceApp::Grok, external_id);
        if seen_ids.contains(&session_id) {
            continue;
        }

        let chat_path = summary_path
            .parent()
            .map(|p| p.join("chat_history.jsonl"))
            .unwrap_or_default();
        let window = if chat_path.is_file() {
            read_jsonl_head_and_tail(&chat_path)
        } else {
            None
        };
        let fallback_time = if mtime > 0 { mtime } else { now_millis() };
        let parsed = window
            .as_ref()
            .map(|w| parse_generic_lines(&w.tail_lines, fallback_time));

        let created_at = decoded
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp_ms)
            .or_else(|| {
                parsed
                    .as_ref()
                    .filter(|p| p.created_at > 0)
                    .map(|p| p.created_at)
            })
            .unwrap_or(fallback_time);
        let meta_updated = decoded
            .get("last_active_at")
            .or_else(|| decoded.get("updated_at"))
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp_ms)
            .unwrap_or(created_at);
        let updated_at = created_at
            .max(meta_updated)
            .max(parsed.as_ref().map_or(0, |p| p.updated_at))
            .max(window.as_ref().map_or(0, |w| w.mtime_ms));

        if ctx.is_session_blocked(&session_id, updated_at) {
            continue;
        }

        let gen_title = decoded
            .get("generated_title")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        let sum_text = decoded
            .get("session_summary")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        let mut entries = parsed
            .map(|p| cap_tail_entries(p.entries))
            .unwrap_or_default();
        let first_user = first_user_text(&entries);
        let raw_title = if !gen_title.is_empty() {
            gen_title
        } else if let Some(fu) = first_user {
            fu
        } else {
            sum_text
        };
        let title = clean_title(raw_title);
        if title.is_empty() {
            continue;
        }
        if entries.is_empty() {
            entries.push(ExternalTranscriptEntry::User {
                text: if sum_text.is_empty() {
                    title.clone()
                } else {
                    sum_text.to_owned()
                },
                time: created_at,
            });
        }
        let cwd_raw = decoded
            .pointer("/info/cwd")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(cwd) = ctx.resolve_valid_cwd(cwd_raw) else {
            continue;
        };

        seen_ids.insert(session_id.clone());
        out.push(ExternalSessionSummary {
            id: session_id,
            source: ExternalSourceApp::Grok,
            source_label: ExternalSourceApp::Grok.source_label().to_owned(),
            external_id: external_id.to_owned(),
            file_path: if chat_path.is_file() {
                chat_path.display().to_string()
            } else {
                summary_path.display().to_string()
            },
            cwd,
            title,
            model: None,
            created_at,
            updated_at,
            file_size: window.as_ref().map_or(0, |w| w.file_size),
            entries,
        });
    }
}

fn discover_workbuddy(
    ctx: &ScanContext<'_>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let root = ctx.home_dir.join(".workbuddy").join("sessions");
    if root.is_dir() {
        discover_generic_jsonl_source(
            ctx,
            &root,
            ExternalSourceApp::WorkBuddy,
            None,
            seen_ids,
            out,
        );
    }
}

fn discover_generic_jsonl_source(
    ctx: &ScanContext<'_>,
    root_dir: &Path,
    source: ExternalSourceApp,
    required_parent_name: Option<&str>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<ExternalSessionSummary>,
) {
    let mut all_files = Vec::new();
    collect_jsonl_files(root_dir, 5, &mut all_files);
    if let Some(req_parent) = required_parent_name {
        all_files.retain(|p| {
            p.parent()
                .and_then(|d| d.file_name())
                .and_then(|n| n.to_str())
                == Some(req_parent)
        });
    }
    let picked = select_recent_files_by_parent(all_files, 20, 80);

    for file_path in picked {
        let Some(rel) = relative_posix_path(root_dir, &file_path) else {
            continue;
        };
        let session_id = make_external_session_id(source, &rel);
        if seen_ids.contains(&session_id) {
            continue;
        }
        let Some(window) = read_jsonl_head_and_tail(&file_path) else {
            continue;
        };
        if window.tail_lines.is_empty() && window.header_lines.is_empty() {
            continue;
        }
        let head_sample = join_sample(&window.first_lines(8));
        if is_pigu_internal_cli_head(&head_sample) {
            continue;
        }

        let fallback_time = if window.mtime_ms > 0 {
            window.mtime_ms
        } else {
            now_millis()
        };
        let header_parsed = if window.header_lines.is_empty() {
            None
        } else {
            Some(parse_generic_lines(&window.header_lines, fallback_time))
        };
        let tail_parsed = parse_generic_lines(&window.tail_lines, fallback_time);

        let created_at = header_parsed
            .as_ref()
            .filter(|p| p.created_at > 0)
            .map_or_else(
                || {
                    if tail_parsed.created_at > 0 {
                        tail_parsed.created_at
                    } else {
                        fallback_time
                    }
                },
                |p| p.created_at,
            );
        let updated_at = created_at.max(tail_parsed.updated_at).max(window.mtime_ms);
        if ctx.is_session_blocked(&session_id, updated_at) {
            continue;
        }

        let first_user = header_parsed
            .as_ref()
            .and_then(|p| first_user_text(&p.entries))
            .or_else(|| first_user_text(&tail_parsed.entries));
        let Some(first_user_raw) = first_user else {
            continue;
        };
        let title = clean_title(first_user_raw);
        if title.is_empty() {
            continue;
        }

        let sample_head = join_sample(&window.first_lines(25));
        let raw_cwd = if !tail_parsed.cwd.is_empty() {
            tail_parsed.cwd.clone()
        } else if let Some(hc) = header_parsed.as_ref().filter(|p| !p.cwd.is_empty()) {
            hc.cwd.clone()
        } else if let Some(dsh_dir) = resolve_dsh_encoded_folder(&file_path) {
            dsh_dir
        } else {
            extract_path_from_text(&sample_head, ctx.home_dir).unwrap_or_default()
        };
        let Some(cwd) = ctx.resolve_valid_cwd(&raw_cwd) else {
            continue;
        };

        let external_id = file_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&rel)
            .to_owned();

        seen_ids.insert(session_id.clone());
        out.push(ExternalSessionSummary {
            id: session_id,
            source,
            source_label: source.source_label().to_owned(),
            external_id,
            file_path: file_path.display().to_string(),
            cwd,
            title,
            model: None,
            created_at,
            updated_at,
            file_size: window.file_size,
            entries: cap_tail_entries(tail_parsed.entries),
        });
    }
}

struct ParsedGeneric {
    cwd: String,
    created_at: i64,
    updated_at: i64,
    entries: Vec<ExternalTranscriptEntry>,
}

fn parse_generic_lines(lines: &[String], fallback_time: i64) -> ParsedGeneric {
    let mut cwd = String::new();
    let mut created_at = 0_i64;
    let mut updated_at = 0_i64;
    let mut entries = Vec::new();

    for line in lines {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if cwd.is_empty()
            && let Some(c) = val
                .get("cwd")
                .and_then(Value::as_str)
                .or_else(|| val.pointer("/payload/cwd").and_then(Value::as_str))
                .or_else(|| val.pointer("/data/cwd").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_container_root(s))
        {
            c.clone_into(&mut cwd);
        }
        let parsed_ts = val
            .get("timestamp")
            .or_else(|| val.get("created_at"))
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp_ms)
            .or_else(|| {
                val.get("time")
                    .or_else(|| val.get("createdAt"))
                    .and_then(Value::as_i64)
            });
        let time = parsed_ts.unwrap_or(if updated_at > 0 {
            updated_at
        } else {
            fallback_time
        });
        if parsed_ts.is_some() {
            if created_at == 0 {
                created_at = time;
            }
            updated_at = updated_at.max(time);
        }

        // Check nested message.role / payload.role BEFORE top-level `type` (since `type` is often "message").
        let role = val
            .pointer("/message/role")
            .and_then(Value::as_str)
            .or_else(|| val.pointer("/payload/role").and_then(Value::as_str))
            .or_else(|| val.get("role").and_then(Value::as_str))
            .or_else(|| val.get("type").and_then(Value::as_str))
            .unwrap_or("");

        if matches!(role, "user" | "user_message" | "human" | "user/message") {
            let content = val
                .pointer("/message/content")
                .or_else(|| val.pointer("/payload/content"))
                .or_else(|| val.pointer("/data/content"))
                .or_else(|| val.get("content"))
                .or_else(|| val.get("text"))
                .or_else(|| val.get("prompt"));
            let raw_text = content
                .map(extract_text_from_json_value)
                .unwrap_or_default();
            let cleaned = strip_ide_metadata_tags(&raw_text);
            if !cleaned.is_empty() && !is_injected_prompt_boilerplate(&cleaned) {
                entries.push(ExternalTranscriptEntry::User {
                    text: cleaned,
                    time,
                });
            }
        } else if matches!(role, "assistant" | "model" | "assistant/message") {
            let content = val
                .pointer("/message/content")
                .or_else(|| val.pointer("/payload/content"))
                .or_else(|| val.pointer("/data/message/content"))
                .or_else(|| val.get("content"))
                .or_else(|| val.get("text"));
            let (text, thinking) = extract_assistant_text_and_thinking(content);
            if text.is_some() || thinking.is_some() {
                entries.push(ExternalTranscriptEntry::Assistant {
                    text,
                    thinking,
                    model: None,
                    time,
                });
            }
        }
    }

    ParsedGeneric {
        cwd,
        created_at,
        updated_at,
        entries,
    }
}

// ---------------------------------------------------------------------------
// 7. Shared JSON / Text / Path / SQLite / Time Helpers
// ---------------------------------------------------------------------------

struct JsonlHeadTail {
    header_lines: Vec<String>,
    tail_lines: Vec<String>,
    file_size: u64,
    mtime_ms: i64,
}

impl JsonlHeadTail {
    fn first_lines(&self, limit: usize) -> Vec<&str> {
        let src = if self.header_lines.is_empty() {
            &self.tail_lines
        } else {
            &self.header_lines
        };
        src.iter().take(limit).map(String::as_str).collect()
    }

    fn last_lines(&self, limit: usize) -> Vec<&str> {
        let len = self.tail_lines.len();
        let skip = len.saturating_sub(limit);
        self.tail_lines
            .iter()
            .skip(skip)
            .map(String::as_str)
            .collect()
    }
}

fn read_jsonl_head_and_tail(path: &Path) -> Option<JsonlHeadTail> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let file_size = meta.len();
    let mtime_ms = system_time_to_millis(meta.modified().ok());
    let mut file = File::open(path).ok()?;

    if file_size <= TAIL_WINDOW_BYTES as u64 {
        let mut buf = Vec::with_capacity(usize::try_from(file_size).unwrap_or(0));
        file.read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        let lines: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        return Some(JsonlHeadTail {
            header_lines: Vec::new(),
            tail_lines: lines,
            file_size,
            mtime_ms,
        });
    }

    // Read header peek (64 KiB) for cwd / first user prompt / created_at.
    let mut head_buf = vec![0_u8; HEADER_PEEK_BYTES];
    let head_read = file.read(&mut head_buf).ok()?;
    head_buf.truncate(head_read);
    let head_text = String::from_utf8_lossy(&head_buf);
    let mut header_lines: Vec<String> = head_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if head_read == HEADER_PEEK_BYTES {
        header_lines.pop();
    }

    // Read tail window (last 2 MiB) aligned after the first newline.
    let tail_start = file_size.saturating_sub(TAIL_WINDOW_BYTES as u64);
    file.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail_buf = Vec::with_capacity(TAIL_WINDOW_BYTES);
    file.read_to_end(&mut tail_buf).ok()?;
    let start_idx = tail_buf
        .iter()
        .position(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    let tail_text = String::from_utf8_lossy(&tail_buf[start_idx..]);
    let tail_lines: Vec<String> = tail_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();

    Some(JsonlHeadTail {
        header_lines,
        tail_lines,
        file_size,
        mtime_ms,
    })
}

fn join_sample(lines: &[&str]) -> String {
    lines.join("\n")
}

fn first_user_text(entries: &[ExternalTranscriptEntry]) -> Option<&str> {
    entries.iter().find_map(|entry| match entry {
        ExternalTranscriptEntry::User { text, .. } if !text.trim().is_empty() => {
            Some(text.as_str())
        }
        _ => None,
    })
}

fn cap_tail_entries(mut entries: Vec<ExternalTranscriptEntry>) -> Vec<ExternalTranscriptEntry> {
    if entries.len() > MAX_STORED_ENTRIES {
        let drain_count = entries.len() - MAX_STORED_ENTRIES;
        entries.drain(0..drain_count);
    }
    entries
}

fn extract_text_from_json_value(val: &Value) -> String {
    if let Some(s) = val.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = val.as_array() {
        return extract_text_from_content_array(arr);
    }
    String::new()
}

fn extract_text_from_content_array(parts: &[Value]) -> String {
    let mut out = Vec::new();
    for part in parts {
        if let Some(s) = part.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
            continue;
        }
        let Some(obj) = part.as_object() else {
            continue;
        };
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        if matches!(
            kind.as_deref(),
            None | Some("text" | "input_text" | "output_text")
        ) && let Some(text) = obj.get("text").and_then(Value::as_str)
        {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    }
    out.join("\n\n")
}

fn extract_assistant_text_and_thinking(raw: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(val) = raw else {
        return (None, None);
    };
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return ((!trimmed.is_empty()).then(|| trimmed.to_owned()), None);
    }
    let Some(arr) = val.as_array() else {
        return (None, None);
    };
    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();
    for part in arr {
        if let Some(s) = part.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                text_parts.push(trimmed.to_owned());
            }
            continue;
        }
        let Some(obj) = part.as_object() else {
            continue;
        };
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        if matches!(kind.as_deref(), Some("thinking" | "reasoning")) {
            let t = obj
                .get("thinking")
                .or_else(|| obj.get("text"))
                .and_then(Value::as_str)
                .map_or("", str::trim);
            if !t.is_empty() {
                thinking_parts.push(t.to_owned());
            }
        } else if matches!(kind.as_deref(), None | Some("text" | "output_text")) {
            let t = obj
                .get("text")
                .and_then(Value::as_str)
                .map_or("", str::trim);
            if !t.is_empty() {
                text_parts.push(t.to_owned());
            }
        }
    }
    let text = (!text_parts.is_empty()).then(|| text_parts.join("\n\n"));
    let thinking = (!thinking_parts.is_empty()).then(|| thinking_parts.join("\n\n"));
    (text, thinking)
}

fn strip_tag_block(input: &str, open_tag: &str, close_tag: &str) -> String {
    let mut current = input.to_owned();
    let open_lower = open_tag.to_ascii_lowercase();
    let close_lower = close_tag.to_ascii_lowercase();
    loop {
        let lower = current.to_ascii_lowercase();
        let Some(start) = lower.find(&open_lower) else {
            break;
        };
        let search_from = start + open_lower.len();
        let Some(rel_end) = lower[search_from..].find(&close_lower) else {
            break;
        };
        let end = search_from + rel_end + close_lower.len();
        current.replace_range(start..end, "");
    }
    current
}

fn extract_tag_inner<'a>(input: &'a str, open_tag: &str, close_tag: &str) -> Option<&'a str> {
    let start = input.find(open_tag)? + open_tag.len();
    let rel_end = input[start..].find(close_tag)?;
    Some(input[start..start + rel_end].trim())
}

/// Strips IDE-injected context blocks (`<ide_opened_file>`, `<environment_context>`, Codex IDE header, etc.).
#[must_use]
pub fn strip_ide_metadata_tags(text: &str) -> String {
    let mut s = text.to_owned();
    for (open, close) in [
        ("<conversation_context>", "</conversation_context>"),
        ("<attached_files>", "</attached_files>"),
        ("<ide_opened_file>", "</ide_opened_file>"),
        ("<ide_selection>", "</ide_selection>"),
        ("<system-reminder>", "</system-reminder>"),
        ("<environment_context>", "</environment_context>"),
        ("<permissions instructions>", "</permissions instructions>"),
        ("<user_instructions>", "</user_instructions>"),
        ("<skills_instructions>", "</skills_instructions>"),
        ("<collaboration_mode>", "</collaboration_mode>"),
        ("<multi_agent_mode>", "</multi_agent_mode>"),
    ] {
        s = strip_tag_block(&s, open, close);
    }
    let trimmed = s.trim();
    if trimmed.starts_with("# Context from my IDE setup:") {
        return extract_codex_prompt_from_ide_context(trimmed).unwrap_or_default();
    }
    trimmed.to_owned()
}

fn extract_codex_prompt_from_ide_context(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut prompt: Option<String> = None;
    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        if !trimmed.starts_with('#') {
            continue;
        }
        let heading = trimmed.trim_start_matches('#').trim_start();
        if heading.len() >= "my request for codex".len()
            && heading[.."my request for codex".len()].eq_ignore_ascii_case("my request for codex")
        {
            let suffix = heading["my request for codex".len()..]
                .trim_start_matches([':', '：', '-', '—', ' ', '\t'])
                .trim();
            if !suffix.is_empty() {
                prompt = Some(suffix.to_owned());
                continue;
            }
            let following = lines[idx + 1..].join("\n").trim().to_owned();
            if !following.is_empty() {
                prompt = Some(following);
            }
        }
    }
    prompt
}

fn is_wrapped_in_xml_tag(text: &str) -> bool {
    if !text.starts_with('<') {
        return false;
    }
    let rest = &text[1..];
    let tag_end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '>')
        .unwrap_or(0);
    if tag_end == 0 {
        return false;
    }
    let tag = &rest[..tag_end];
    if !tag
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return false;
    }
    text.ends_with(&format!("</{tag}>"))
}

/// Returns `true` when `text` is injected system/IDE/harness boilerplate rather than a human prompt.
#[must_use]
pub fn is_injected_prompt_boilerplate(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || is_wrapped_in_xml_tag(trimmed) {
        return true;
    }
    trimmed.starts_with("<environment_context>")
        || trimmed.starts_with("<permissions instructions>")
        || trimmed.starts_with("<user_instructions>")
        || trimmed.starts_with("<skills_instructions>")
        || trimmed.starts_with("<collaboration_mode>")
        || trimmed.starts_with("<multi_agent_mode>")
        || trimmed.starts_with("<local-command")
        || trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<turn_aborted>")
        || trimmed.starts_with("<pigu_swarm_role>")
        || trimmed.starts_with("# Context from my IDE setup:")
        || trimmed.starts_with("Current runtime context.")
        || trimmed
            .trim_start_matches('#')
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("agents.md")
}

/// Returns `true` for Pigu internal stateless/summary/swarm helper prompts that must not be imported.
#[must_use]
pub fn is_pigu_internal_cli_head(sample: &str) -> bool {
    if sample.is_empty() {
        return false;
    }
    sample.contains("以下是此前由其他模型或会话产生的对话上下文")
        || sample.contains("<conversation_to_summarize>")
        || sample.contains("pigu-local-stateless")
        || sample.contains("<pigu_swarm_role>")
        || sample.contains("swarm-worktrees")
        || (sample.contains("Here is the first message of the conversation:")
            && sample.contains("<message>"))
        || (sample.contains("Here is the conversation so far:")
            && sample.contains("<conversation>"))
}

fn is_dsh_broken_fallback_title(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed.starts_with("<conversation_context")
        || trimmed.starts_with("<attached_files")
        || trimmed.starts_with("<compacted-summary")
        || trimmed.starts_with("Current runtime context")
        || trimmed.starts_with("The messages above have been compacted")
}

/// Cleans a raw user prompt or title into a concise single-line sidebar title (up to 64 chars).
#[must_use]
pub fn clean_title(raw: &str) -> String {
    let cleaned = strip_ide_metadata_tags(raw);
    let first_line = cleaned
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("```"))
        .unwrap_or_else(|| cleaned.trim());
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(64).collect()
}

/// Normalizes a raw file URI (`file:///...`) or path string into a clean OS path.
#[must_use]
pub fn normalize_candidate_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(['"', '\'']);
    if trimmed.is_empty() {
        return String::new();
    }
    let without_uri = if let Some(rest) = trimmed.strip_prefix("file://") {
        let decoded = percent_decode(rest);
        if cfg!(windows) {
            decoded.trim_start_matches('/').to_owned()
        } else if let Some(after_host) = decoded.strip_prefix("localhost/") {
            format!("/{after_host}")
        } else if decoded.starts_with('/') {
            decoded
        } else {
            format!("/{decoded}")
        }
    } else {
        trimmed.to_owned()
    };

    without_uri
        .trim_start_matches("\\\\?\\")
        .trim_start_matches("//?/")
        .to_owned()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn extract_path_from_text(sample: &str, home_dir: &Path) -> Option<String> {
    let unescaped = sample.replace("\\\\", "\\");
    for marker in [
        "Command Working Directory:",
        "Current working directory:",
        "Active Workspaces:\\n- ",
        "Active Workspaces:\n- ",
        "<cwd>",
    ] {
        if let Some(pos) = unescaped.find(marker) {
            let tail = &unescaped[pos + marker.len()..];
            let candidate = tail
                .split(['\n', '\r', '"', '<'])
                .next()
                .unwrap_or("")
                .trim();
            let normalized = normalize_candidate_path(candidate);
            if !normalized.is_empty()
                && Path::new(&normalized).is_absolute()
                && !is_container_root(&normalized)
            {
                return Some(normalized);
            }
        }
    }

    // Fallback scan for workspace paths under `/Volumes/`, `/Users/`, `/home/`.
    for prefix in ["/Volumes/", "/Users/", "/home/"] {
        let mut search_start = 0_usize;
        while let Some(rel_pos) = unescaped[search_start..].find(prefix) {
            let abs_pos = search_start + rel_pos;
            let tail = &unescaped[abs_pos..];
            let end = tail
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '`' | '<' | '>' | ',')
                })
                .unwrap_or(tail.len());
            let raw_path = tail[..end].trim_end_matches(['/', '\\', '.', ':']);
            search_start = abs_pos + end.max(prefix.len());
            if raw_path.len() <= prefix.len() {
                continue;
            }
            let lower = raw_path.to_ascii_lowercase();
            if is_generic_fallback_root(raw_path, home_dir)
                || lower.contains(".gemini")
                || lower.contains(".cursor")
                || lower.contains(".claude")
                || lower.contains(".codex")
                || lower.contains(".dsh")
                || lower.contains(".pi/")
                || lower.contains("appdata")
            {
                continue;
            }
            let p = Path::new(raw_path);
            if p.is_dir() {
                return Some(raw_path.to_owned());
            }
            if let Some(parent) = p.parent()
                && parent.is_dir()
                && !is_generic_fallback_root(&parent.display().to_string(), home_dir)
            {
                return Some(parent.display().to_string());
            }
        }
    }
    None
}

fn resolve_dsh_encoded_folder(file_path: &Path) -> Option<String> {
    let parent = file_path.parent()?;
    let candidates = [
        parent.file_name().and_then(|s| s.to_str()),
        parent
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str()),
    ];
    for name in candidates.into_iter().flatten() {
        let Some(inner) = name.strip_prefix("--").and_then(|s| s.strip_suffix("--")) else {
            continue;
        };
        let inner = inner.trim();
        if inner.is_empty() {
            continue;
        }
        let encoded = if inner.len() >= 3
            && inner.as_bytes()[0].is_ascii_alphabetic()
            && &inner[1..3] == "--"
        {
            inner.to_owned()
        } else {
            format!("-{inner}")
        };
        if let Some(resolved) = resolve_encoded_project_folder(&encoded)
            && Path::new(&resolved).is_absolute()
        {
            return Some(resolved);
        }
    }
    None
}

/// Resolves a hyphen-encoded Claude/DSH/Pi project directory name (e.g. `-Volumes-AntL-pigu-pigu`)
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

fn resolve_existing_or_fallback_cwd(
    home_dir: &Path,
    candidate: &str,
    is_deleted: impl Fn(&str) -> bool,
) -> String {
    let normalized = normalize_candidate_path(candidate);
    if !normalized.is_empty() && !is_container_root(&normalized) {
        let p = Path::new(&normalized);
        if p.is_dir() {
            return std::fs::canonicalize(p)
                .unwrap_or_else(|_| p.to_path_buf())
                .display()
                .to_string();
        }
        // Walk up at most 2 ancestors looking for a Git/Hg repo root (matching TS `resolveExistingDir`).
        let mut parent_opt = p.parent();
        let mut depth = 0_usize;
        while let Some(parent) = parent_opt {
            depth += 1;
            if depth > 2 {
                break;
            }
            let parent_str = parent.display().to_string();
            if is_generic_fallback_root(&parent_str, home_dir) {
                break;
            }
            if parent.is_dir() && (parent.join(".git").exists() || parent.join(".hg").exists()) {
                return std::fs::canonicalize(parent)
                    .unwrap_or_else(|_| parent.to_path_buf())
                    .display()
                    .to_string();
            }
            parent_opt = parent.parent();
        }
    }

    let folder = Path::new(&normalized)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.trim_start_matches(['.', '_', '-']))
        .filter(|s| {
            !s.is_empty()
                && !s.eq_ignore_ascii_case("tmp")
                && !s.eq_ignore_ascii_case("temp")
                && !s.eq_ignore_ascii_case("t")
        })
        .unwrap_or("历史会话");
    let fallback = home_dir.join(".pigu").join("projects").join(folder);
    let fallback_str = fallback.display().to_string();
    if !is_deleted(&fallback_str) {
        let _ = std::fs::create_dir_all(&fallback);
    }
    fallback_str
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
        || (norm.len() == 8 && norm.ends_with(":/users"))
}

fn is_generic_fallback_root(dir: &str, home_dir: &Path) -> bool {
    if is_container_root(dir) {
        return true;
    }
    let norm = dir
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let norm_home = home_dir
        .display()
        .to_string()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    norm == norm_home
        || norm == format!("{norm_home}/desktop")
        || norm == format!("{norm_home}/documents")
        || norm == format!("{norm_home}/downloads")
}

fn normalize_dir_key(dir: &str) -> String {
    let cleaned = dir.replace('\\', "/").trim_end_matches('/').to_owned();
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        cleaned.to_ascii_lowercase()
    } else {
        cleaned
    }
}

fn relative_posix_path(root: &Path, full_path: &Path) -> Option<String> {
    let rel = full_path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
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

fn collect_named_files(dir: &Path, file_name: &str, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_named_files(&path, file_name, max_depth - 1, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some(file_name) {
            out.push(path);
        }
    }
}

fn select_recent_files_by_parent(
    files: Vec<PathBuf>,
    per_parent_limit: usize,
    total_limit: usize,
) -> Vec<PathBuf> {
    let mut with_mtime: Vec<(PathBuf, i64)> = files
        .into_iter()
        .map(|p| {
            let m = file_mtime_ms(&p);
            (p, m)
        })
        .collect();
    with_mtime.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    let mut by_parent: HashMap<PathBuf, usize> = HashMap::new();
    let mut picked = Vec::new();
    for (path, _) in with_mtime {
        if picked.len() >= total_limit {
            break;
        }
        let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
        let cnt = by_parent.entry(parent).or_insert(0);
        if *cnt >= per_parent_limit {
            continue;
        }
        *cnt += 1;
        picked.push(path);
    }
    picked
}

fn deleted_external_sessions_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join(".config")
        .join("opencode")
        .join("deleted-external-sessions.json")
}

fn load_deleted_sessions_map(home_dir: &Path) -> HashMap<String, i64> {
    let mut map = HashMap::new();
    for path in [
        deleted_external_sessions_path(home_dir),
        home_dir
            .join(".config")
            .join("pigu")
            .join("deleted-external-sessions.json"),
    ] {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let fallback_ts = file_mtime_ms(&path).max(now_millis());
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(arr) = val.as_array() {
            for item in arr {
                if let Some(id) = item.as_str()
                    && id.starts_with("ses_ext_")
                {
                    map.insert(id.to_owned(), fallback_ts);
                }
            }
        } else if let Some(obj) = val.as_object() {
            for (id, ts_val) in obj {
                if id.starts_with("ses_ext_")
                    && let Some(ts) = ts_val.as_i64()
                {
                    map.entry(id.clone())
                        .and_modify(|prev| *prev = (*prev).max(ts))
                        .or_insert(ts);
                }
            }
        }
    }
    map
}

fn load_deleted_project_dirs(home_dir: &Path) -> HashSet<String> {
    let mut set = HashSet::new();
    for path in [
        home_dir
            .join(".config")
            .join("opencode")
            .join("deleted-external-projects.json"),
        home_dir
            .join(".config")
            .join("pigu")
            .join("deleted-external-projects.json"),
    ] {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(arr) = val.as_array() {
            for item in arr {
                if let Some(dir) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    set.insert(normalize_dir_key(dir));
                }
            }
        }
    }
    set
}

fn sqlite_table_has_column(conn: &Connection, table: &str, col: &str) -> bool {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    rows.flatten().any(|name| name == col)
}

fn query_external_sqlite_readonly_or_copy<T>(
    db_path: &Path,
    run_query: impl Fn(&Connection) -> rusqlite::Result<T>,
) -> Option<T> {
    if !db_path.is_file() {
        return None;
    }
    if let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) && let Ok(out) = run_query(&conn)
    {
        return Some(out);
    }
    query_external_sqlite_copied(db_path, run_query)
}

fn query_external_sqlite_copied<T>(
    db_path: &Path,
    run_query: impl Fn(&Connection) -> rusqlite::Result<T>,
) -> Option<T> {
    if !db_path.is_file() {
        return None;
    }
    let tmp_dir = std::env::temp_dir().join(format!("pigu-ext-sqlite-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp_dir).ok()?;
    let file_name = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ext.db");
    let tmp_db = tmp_dir.join(file_name);

    let result = (|| -> Option<T> {
        std::fs::copy(db_path, &tmp_db).ok()?;
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", db_path.display()));
            if sidecar.is_file() {
                let dst = PathBuf::from(format!("{}{suffix}", tmp_db.display()));
                let _ = std::fs::copy(&sidecar, &dst);
            }
        }
        let conn = Connection::open(&tmp_db).ok()?;
        run_query(&conn).ok()
    })();

    let _ = std::fs::remove_dir_all(&tmp_dir);
    result
}

fn file_mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map_or(0, |t| system_time_to_millis(Some(t)))
}

fn system_time_to_millis(time: Option<SystemTime>) -> i64 {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn now_millis() -> i64 {
    system_time_to_millis(Some(SystemTime::now()))
}

const fn normalize_unix_millis(ts: i64) -> i64 {
    if ts > 0 && ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

/// Parses an ISO-8601 / RFC-3339 timestamp string (`2026-12-20T14:24:07.123Z` or `+08:00`) into Unix ms.
fn parse_iso_timestamp_ms(iso: &str) -> Option<i64> {
    let s = iso.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || !(bytes[10] == b'T' || bytes[10] == b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let mut rest = &s[19..];
    let mut millis = 0_i64;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        let frac = &after_dot[..digits_len];
        millis = match frac.len() {
            0 => 0,
            1 => frac.parse::<i64>().ok()? * 100,
            2 => frac.parse::<i64>().ok()? * 10,
            _ => frac[..3].parse::<i64>().ok()?,
        };
        rest = &after_dot[digits_len..];
    }

    let tz_offset_secs = if rest.is_empty() || rest == "Z" || rest == "z" {
        0_i64
    } else if (rest.starts_with('+') || rest.starts_with('-')) && rest.len() >= 6 {
        let sign = if rest.starts_with('+') { 1_i64 } else { -1_i64 };
        let tz_h: i64 = rest[1..3].parse().ok()?;
        let tz_m: i64 = if rest.as_bytes()[3] == b':' {
            rest[4..6].parse().ok()?
        } else {
            rest[3..5].parse().ok()?
        };
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        0_i64
    };

    let days = days_from_civil(year, month, day);
    let total_secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    Some(total_secs * 1000 + millis)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
const fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let m_i64 = m as i64;
    let d_i64 = d as i64;
    let doy = (153 * (m_i64 + if m_i64 > 2 { -3 } else { 9 }) + 2) / 5 + d_i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
    fn discovers_pi_sessions_with_real_title_relative_id_and_messages() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let workspace = home.join("pipe-net");
        std::fs::create_dir_all(&workspace).unwrap();

        let pi_dir = home.join(".pi/agent/sessions/--Users-test-pipe-net--");
        std::fs::create_dir_all(&pi_dir).unwrap();
        let rel = "--Users-test-pipe-net--/2026-12-20_abc.jsonl";
        std::fs::write(
            pi_dir.join("2026-12-20_abc.jsonl"),
            format!(
                concat!(
                    "{{\"type\":\"session\",\"id\":\"abc\",\"cwd\":\"{}\",\"timestamp\":\"2026-12-20T10:00:00.000Z\"}}\n",
                    "{{\"type\":\"message\",\"timestamp\":\"2026-12-20T10:00:05.000Z\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"分析一下管网水力计算模块\"}}]}}}}\n",
                    "{{\"type\":\"message\",\"timestamp\":\"2026-12-20T10:00:12.000Z\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-sonnet-4\",\"content\":[{{\"type\":\"text\",\"text\":\"好的，我来查看核心计算代码。\"}}]}}}}\n"
                ),
                workspace.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        // Empty Pi file without user prompt must be skipped instead of producing "Pi Session".
        std::fs::write(
            pi_dir.join("2026-12-20_empty.jsonl"),
            format!(
                "{{\"type\":\"session\",\"id\":\"empty\",\"cwd\":\"{}\",\"timestamp\":\"2026-12-20T10:00:00.000Z\"}}\n",
                workspace.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let found = discover_external_sessions(home).unwrap();
        assert_eq!(found.len(), 1);
        let pi = &found[0];
        assert_eq!(pi.source, ExternalSourceApp::Pi);
        assert_eq!(pi.source_label, "Pi");
        assert_eq!(pi.external_id, rel);
        assert_eq!(pi.id, make_external_session_id(ExternalSourceApp::Pi, rel));
        assert_eq!(pi.title, "分析一下管网水力计算模块");
        assert_eq!(pi.model.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(pi.entries.len(), 2);
    }

    #[test]
    fn discovers_antigravity_and_codex_real_formats() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let workspace = home.join("my-repo");
        std::fs::create_dir_all(&workspace).unwrap();

        let agy_logs = home.join(".gemini/antigravity/brain/conv-1/.system_generated/logs");
        std::fs::create_dir_all(&agy_logs).unwrap();
        std::fs::write(
            agy_logs.join("transcript.jsonl"),
            format!(
                concat!(
                    "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"created_at\":\"2026-12-20T08:00:00Z\",\"content\":\"<USER_REQUEST>\\nMigrate backend to Rust\\n</USER_REQUEST>\\nCommand Working Directory: {}\"}}\n",
                    "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-12-20T08:00:05Z\",\"content\":\"Done migrating!\"}}\n"
                ),
                workspace.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let codex_dir = home.join(".codex/sessions/2026/12");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("rollout-2026-12-21-01234567-89ab-cdef-0123-456789abcdef.jsonl"),
            format!(
                concat!(
                    "{{\"timestamp\":\"2026-12-21T08:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"01234567-89ab-cdef-0123-456789abcdef\",\"cwd\":\"{}\"}}}}\n",
                    "{{\"timestamp\":\"2026-12-21T08:00:01Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"<environment_context>skip me</environment_context>\"}}]}}}}\n",
                    "{{\"timestamp\":\"2026-12-21T08:00:02Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"Fix clippy lints\"}}]}}}}\n"
                ),
                workspace.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let found = discover_external_sessions(home).unwrap();
        assert_eq!(found.len(), 2);
        let agy = found
            .iter()
            .find(|s| s.source == ExternalSourceApp::Agy)
            .unwrap();
        assert_eq!(agy.title, "Migrate backend to Rust");
        assert_eq!(agy.source_label, "AGY");
        assert_eq!(agy.entries.len(), 2);

        let codex = found
            .iter()
            .find(|s| s.source == ExternalSourceApp::Codex)
            .unwrap();
        assert_eq!(codex.title, "Fix clippy lints");
        assert_eq!(codex.source_label, "Codex");
        assert_eq!(codex.entries.len(), 1);
    }

    #[test]
    fn parse_iso_timestamp_matches_expected_unix_ms() {
        assert_eq!(parse_iso_timestamp_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(
            parse_iso_timestamp_ms("2026-12-20T10:00:05.250Z"),
            Some(1_797_760_805_250)
        );
        assert_eq!(
            parse_iso_timestamp_ms("2026-12-20T18:00:05.250+08:00"),
            Some(1_797_760_805_250)
        );
    }
}
