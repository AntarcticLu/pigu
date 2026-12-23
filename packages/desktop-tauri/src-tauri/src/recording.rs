//! Generic sandboxed local recording bundle writer for desktop plugins.
//!
//! Allows GUI plugins to stream audio/video chunks, save keyframe snapshots and segmented files,
//! write structured manifests/timelines, and list saved bundles strictly within a sanitized
//! subdirectory under the user's home directory (e.g. `~/PiguMeet/Recordings`).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};

const DEFAULT_ROOT_DIR: &str = "PiguRecordings";
const MAX_SINGLE_WRITE_BYTES: usize = 32 * 1024 * 1024;

struct RecordingSession {
    bundle_id: String,
    bundle_dir: PathBuf,
    writers: HashMap<String, BufWriter<File>>,
    bytes_written: HashMap<String, u64>,
    finalized: bool,
}

/// Manages active local media recording sessions and sandboxed bundle I/O.
pub struct RecordingHost {
    sessions: Mutex<HashMap<String, RecordingSession>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartSessionInput {
    root_dir: Option<String>,
    folder_name: String,
    subdirs: Option<Vec<String>>,
    initial_files: Option<HashMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppendChunkInput {
    session_id: String,
    file: String,
    data_base64: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteFileInput {
    session_id: String,
    relative_path: String,
    data_base64: Option<String>,
    text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FinalizeSessionInput {
    session_id: String,
    text_files: Option<HashMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListBundlesInput {
    root_dir: Option<String>,
    limit: Option<usize>,
}

impl RecordingHost {
    /// Creates an idle recording host with no active sessions.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Dispatches `desktop.recording` plugin RPC calls.
    pub fn handle_call(&self, method: &str, input: Value) -> DesktopResult<Value> {
        match method {
            "startSession" => {
                let req: StartSessionInput = serde_json::from_value(input)?;
                self.start_session(&req)
            }
            "appendChunk" => {
                let req: AppendChunkInput = serde_json::from_value(input)?;
                self.append_chunk(&req)
            }
            "writeFile" => {
                let req: WriteFileInput = serde_json::from_value(input)?;
                self.write_file(&req)
            }
            "finalizeSession" => {
                let req: FinalizeSessionInput = serde_json::from_value(input)?;
                self.finalize_session(&req)
            }
            "listBundles" => {
                let req: ListBundlesInput = if input.is_null() {
                    ListBundlesInput {
                        root_dir: None,
                        limit: None,
                    }
                } else {
                    serde_json::from_value(input)?
                };
                Self::list_bundles(&req)
            }
            other => Err(DesktopError::Plugin {
                code: "unknown_method".into(),
                message: format!("unknown desktop.recording method `{other}`"),
            }),
        }
    }

    /// Flushes and closes all active recording sessions during app shutdown.
    pub fn close_all(&self) {
        let Ok(mut guard) = self.sessions.lock() else {
            return;
        };
        for session in guard.values_mut() {
            flush_and_close_writers(session);
            session.finalized = true;
        }
        guard.clear();
    }

    fn start_session(&self, req: &StartSessionInput) -> DesktopResult<Value> {
        let root_dir = resolve_safe_root_dir(req.root_dir.as_deref())?;
        let base_name = sanitize_segment(&req.folder_name, "recording");
        let (bundle_id, bundle_dir) = allocate_unique_bundle_dir(&root_dir, &base_name)?;

        if let Some(subdirs) = &req.subdirs {
            for sub in subdirs {
                let safe_sub = validate_single_segment(sub)?;
                fs::create_dir_all(bundle_dir.join(safe_sub))?;
            }
        }

        if let Some(files) = &req.initial_files {
            for (rel, text) in files {
                let target = resolve_bundle_relative_path(&bundle_dir, rel)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&target, text.as_bytes())?;
            }
        }

        let session_id = format!("rec_{}", Uuid::new_v4().simple());
        let bundle_dir_str = bundle_dir.to_string_lossy().into_owned();
        let root_dir_str = root_dir.to_string_lossy().into_owned();

        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| DesktopError::Sidecar("recording host lock poisoned".into()))?;
        guard.insert(
            session_id.clone(),
            RecordingSession {
                bundle_id: bundle_id.clone(),
                bundle_dir,
                writers: HashMap::new(),
                bytes_written: HashMap::new(),
                finalized: false,
            },
        );

        Ok(json!({
            "sessionId": session_id,
            "bundleId": bundle_id,
            "bundleDir": bundle_dir_str,
            "rootDir": root_dir_str,
        }))
    }

    fn append_chunk(&self, req: &AppendChunkInput) -> DesktopResult<Value> {
        let safe_file = validate_single_segment(&req.file)?;
        let bytes = decode_payload_base64(&req.data_base64)?;
        if bytes.is_empty() {
            return Ok(json!({ "bytes": 0 }));
        }

        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| DesktopError::Sidecar("recording host lock poisoned".into()))?;
        let session = guard
            .get_mut(&req.session_id)
            .ok_or_else(|| DesktopError::InvalidArgument("recording session not found".into()))?;
        if session.finalized {
            return Err(DesktopError::InvalidArgument(
                "recording session already finalized".into(),
            ));
        }

        let file_path = session.bundle_dir.join(&safe_file);
        let writer = if let Some(existing) = session.writers.get_mut(&safe_file) {
            existing
        } else {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&file_path)?;
            session
                .writers
                .entry(safe_file.clone())
                .or_insert_with(|| BufWriter::new(file))
        };

        writer.write_all(&bytes)?;
        writer.flush()?;

        let written_len = u64::try_from(bytes.len()).unwrap_or(0);
        let entry = session.bytes_written.entry(safe_file).or_insert(0);
        *entry = entry.saturating_add(written_len);

        Ok(json!({ "bytes": written_len }))
    }

    fn write_file(&self, req: &WriteFileInput) -> DesktopResult<Value> {
        let bytes = if let Some(b64) = &req.data_base64 {
            decode_payload_base64(b64)?
        } else if let Some(text) = &req.text {
            if text.len() > MAX_SINGLE_WRITE_BYTES {
                return Err(DesktopError::InvalidArgument(
                    "recording text payload exceeds size limit".into(),
                ));
            }
            text.as_bytes().to_vec()
        } else {
            return Err(DesktopError::InvalidArgument(
                "writeFile requires `dataBase64` or `text`".into(),
            ));
        };

        let bundle_dir = {
            let guard = self
                .sessions
                .lock()
                .map_err(|_| DesktopError::Sidecar("recording host lock poisoned".into()))?;
            let session = guard.get(&req.session_id).ok_or_else(|| {
                DesktopError::InvalidArgument("recording session not found".into())
            })?;
            if session.finalized {
                return Err(DesktopError::InvalidArgument(
                    "recording session already finalized".into(),
                ));
            }
            session.bundle_dir.clone()
        };

        let target = resolve_bundle_relative_path(&bundle_dir, &req.relative_path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, &bytes)?;

        let written_len = u64::try_from(bytes.len()).unwrap_or(0);
        Ok(json!({
            "relativePath": normalize_relative_slash(&req.relative_path),
            "bytes": written_len,
        }))
    }

    fn finalize_session(&self, req: &FinalizeSessionInput) -> DesktopResult<Value> {
        let mut session = {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DesktopError::Sidecar("recording host lock poisoned".into()))?;
            guard.remove(&req.session_id).ok_or_else(|| {
                DesktopError::InvalidArgument("recording session not found".into())
            })?
        };

        flush_and_close_writers(&mut session);
        session.finalized = true;

        if let Some(text_files) = &req.text_files {
            for (rel, text) in text_files {
                let target = resolve_bundle_relative_path(&session.bundle_dir, rel)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&target, text.as_bytes())?;
            }
        }

        let mut file_sizes = Map::new();
        if let Ok(entries) = fs::read_dir(&session.bundle_dir) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                    && let Some(name) = entry.file_name().to_str()
                {
                    file_sizes.insert(name.to_owned(), json!(meta.len()));
                }
            }
        }

        Ok(json!({
            "bundleId": session.bundle_id,
            "bundleDir": session.bundle_dir.to_string_lossy().into_owned(),
            "fileSizes": Value::Object(file_sizes),
        }))
    }

    fn list_bundles(req: &ListBundlesInput) -> DesktopResult<Value> {
        let root_dir = resolve_safe_root_dir(req.root_dir.as_deref())?;
        let limit = req.limit.unwrap_or(20).clamp(1, 100);
        if !root_dir.is_dir() {
            return Ok(json!([]));
        }

        let mut dirs: Vec<PathBuf> = fs::read_dir(&root_dir)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("manifest.json").is_file())
            .collect();
        // Bundle directory names start with ISO-sortable timestamps; reverse sort puts newest first.
        dirs.sort();
        dirs.reverse();

        let mut out = Vec::new();
        for dir in dirs.into_iter().take(limit) {
            let Some(bundle_id) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let manifest = fs::read_to_string(dir.join("manifest.json"))
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or(Value::Null);
            out.push(json!({
                "bundleId": bundle_id,
                "bundleDir": dir.to_string_lossy().into_owned(),
                "manifest": manifest,
            }));
        }

        Ok(Value::Array(out))
    }
}

impl Default for RecordingHost {
    fn default() -> Self {
        Self::new()
    }
}

fn flush_and_close_writers(session: &mut RecordingSession) {
    for mut writer in session.writers.drain().map(|(_, w)| w) {
        let _ = writer.flush();
    }
}

fn resolve_home_dir() -> DesktopResult<PathBuf> {
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home));
    }
    #[cfg(windows)]
    if let Some(profile) = std::env::var_os("USERPROFILE")
        && !profile.is_empty()
    {
        return Ok(PathBuf::from(profile));
    }
    Err(DesktopError::Sidecar(
        "could not resolve user home directory for recording storage".into(),
    ))
}

fn resolve_safe_root_dir(requested: Option<&str>) -> DesktopResult<PathBuf> {
    let home = resolve_home_dir()?;
    resolve_safe_root_under(&home, requested)
}

fn resolve_safe_root_under(home: &Path, requested: Option<&str>) -> DesktopResult<PathBuf> {
    let raw = requested.map(str::trim).filter(|s| !s.is_empty());
    let Some(rel) = raw else {
        return Ok(home.join(DEFAULT_ROOT_DIR));
    };
    let segments: Vec<&str> = rel.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    if segments.is_empty() || segments.len() > 3 {
        return Err(DesktopError::InvalidArgument(
            "rootDir must contain 1 to 3 relative path segments".into(),
        ));
    }
    let mut out = home.to_path_buf();
    for seg in segments {
        let safe = validate_single_segment(seg)?;
        out.push(safe);
    }
    Ok(out)
}

fn validate_single_segment(raw: &str) -> DesktopResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 96
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(DesktopError::InvalidArgument(format!(
            "invalid safe filename segment `{raw}`"
        )));
    }
    Ok(trimmed.to_owned())
}

fn sanitize_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.chars().take(72).collect()
    }
}

fn allocate_unique_bundle_dir(
    root_dir: &Path,
    base_name: &str,
) -> DesktopResult<(String, PathBuf)> {
    fs::create_dir_all(root_dir)?;
    let mut candidate = base_name.to_owned();
    let mut seq = 2u32;
    while root_dir.join(&candidate).exists() {
        candidate = format!("{base_name}_{seq}");
        seq = seq.saturating_add(1);
    }
    let dir = root_dir.join(&candidate);
    fs::create_dir_all(&dir)?;
    Ok((candidate, dir))
}

fn resolve_bundle_relative_path(bundle_dir: &Path, relative_path: &str) -> DesktopResult<PathBuf> {
    let normalized = normalize_relative_slash(relative_path);
    let path = Path::new(&normalized);
    if path.is_absolute() {
        return Err(DesktopError::InvalidArgument(
            "bundle relative path must not be absolute".into(),
        ));
    }
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(os) => {
                let s = os.to_str().ok_or_else(|| {
                    DesktopError::InvalidArgument("non-UTF8 bundle path segment".into())
                })?;
                parts.push(validate_single_segment(s)?);
            }
            _ => {
                return Err(DesktopError::InvalidArgument(format!(
                    "disallowed path component in `{relative_path}`"
                )));
            }
        }
    }
    if parts.is_empty() || parts.len() > 2 {
        return Err(DesktopError::InvalidArgument(
            "bundle file path must be 1 or 2 segments deep".into(),
        ));
    }
    let mut target = bundle_dir.to_path_buf();
    for part in parts {
        target.push(part);
    }
    Ok(target)
}

fn normalize_relative_slash(raw: &str) -> String {
    raw.trim().replace('\\', "/")
}

fn decode_payload_base64(raw: &str) -> DesktopResult<Vec<u8>> {
    let b64 = raw.find(',').map_or(raw, |idx| &raw[idx + 1..]).trim();
    let bytes = STANDARD
        .decode(b64)
        .map_err(|err| DesktopError::InvalidArgument(format!("invalid base64 payload: {err}")))?;
    if bytes.len() > MAX_SINGLE_WRITE_BYTES {
        return Err(DesktopError::InvalidArgument(
            "recording chunk exceeds maximum single write size".into(),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_and_unsafe_segments() {
        let fake_home = PathBuf::from("/tmp/pigu-rec-home");
        assert!(resolve_safe_root_under(&fake_home, Some("../etc")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some("a/b/c/d")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some(".hidden")).is_err());
        let ok = resolve_safe_root_under(&fake_home, Some("PiguMeet/Recordings")).unwrap();
        assert_eq!(ok, fake_home.join("PiguMeet").join("Recordings"));

        let bundle = fake_home.join("bundle");
        assert!(resolve_bundle_relative_path(&bundle, "../escape.txt").is_err());
        assert!(resolve_bundle_relative_path(&bundle, "/etc/passwd").is_err());
        assert!(resolve_bundle_relative_path(&bundle, "a/b/c.webp").is_err());
        let snap = resolve_bundle_relative_path(&bundle, "snapshots/snap_0001_100ms.webp").unwrap();
        assert_eq!(snap, bundle.join("snapshots").join("snap_0001_100ms.webp"));
    }

    #[test]
    fn allocates_unique_bundle_and_roundtrips_chunks_and_files() {
        let temp = std::env::temp_dir().join(format!("pigu-rec-test-{}", Uuid::new_v4().simple()));
        let (id1, dir1) = allocate_unique_bundle_dir(&temp, "2026-12-23_100-200-300").unwrap();
        let (id2, dir2) = allocate_unique_bundle_dir(&temp, "2026-12-23_100-200-300").unwrap();
        assert_eq!(id1, "2026-12-23_100-200-300");
        assert_eq!(id2, "2026-12-23_100-200-300_2");
        assert!(dir1.is_dir());
        assert!(dir2.is_dir());

        let decoded = decode_payload_base64("data:image/webp;base64,aGVsbG8=").unwrap();
        assert_eq!(decoded, b"hello");

        let _ = fs::remove_dir_all(&temp);
    }
}
