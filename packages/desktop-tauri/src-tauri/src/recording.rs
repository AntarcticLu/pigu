//! Generic sandboxed local recording bundle writer for desktop plugins.
//!
//! Allows GUI plugins to stream audio/video chunks, save keyframe snapshots and segmented files,
//! write/edit structured manifests and notes, and list saved bundles under either a relative
//! subdirectory of the user's home directory (e.g. `~/PiguMeet/Recordings`) or a user-configured
//! local directory.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};

const DEFAULT_ROOT_DIR: &str = "PiguRecordings";
const MAX_SINGLE_WRITE_BYTES: usize = 32 * 1024 * 1024;
const MAX_TEXT_READ_BYTES: u64 = 4 * 1024 * 1024;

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BundleFileInput {
    root_dir: Option<String>,
    bundle_id: String,
    relative_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteBundleFileInput {
    root_dir: Option<String>,
    bundle_id: String,
    relative_path: String,
    data_base64: Option<String>,
    text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveRootDirInput {
    root_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteBundleInput {
    root_dir: Option<String>,
    bundle_id: String,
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
    pub fn handle_call(&self, app: &AppHandle, method: &str, input: Value) -> DesktopResult<Value> {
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
            "readBundleFile" => {
                let req: BundleFileInput = serde_json::from_value(input)?;
                Self::read_bundle_file(&req)
            }
            "writeBundleFile" => {
                let req: WriteBundleFileInput = serde_json::from_value(input)?;
                self.write_bundle_file(&req)
            }
            "openBundleFile" => {
                let req: BundleFileInput = serde_json::from_value(input)?;
                Self::open_bundle_file(app, &req)
            }
            "deleteBundle" => {
                let req: DeleteBundleInput = serde_json::from_value(input)?;
                self.delete_bundle(&req)
            }
            "resolveRootDir" => {
                let req: ResolveRootDirInput = if input.is_null() {
                    ResolveRootDirInput { root_dir: None }
                } else {
                    serde_json::from_value(input)?
                };
                Self::resolve_root_dir_info(&req)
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
        let bytes = decode_write_payload(req.data_base64.as_deref(), req.text.as_deref())?;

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
            let files = list_top_level_files(&dir);
            out.push(json!({
                "bundleId": bundle_id,
                "bundleDir": dir.to_string_lossy().into_owned(),
                "manifest": manifest,
                "files": files,
            }));
        }

        Ok(Value::Array(out))
    }

    fn read_bundle_file(req: &BundleFileInput) -> DesktopResult<Value> {
        let root_dir = resolve_safe_root_dir(req.root_dir.as_deref())?;
        read_bundle_file_under(&root_dir, &req.bundle_id, &req.relative_path)
    }

    fn write_bundle_file(&self, req: &WriteBundleFileInput) -> DesktopResult<Value> {
        let root_dir = resolve_safe_root_dir(req.root_dir.as_deref())?;
        let safe_id = validate_single_segment(&req.bundle_id)?;
        let bundle_dir = root_dir.join(&safe_id);

        let is_active = self
            .sessions
            .lock()
            .map_err(|_| DesktopError::Sidecar("recording host lock poisoned".into()))?
            .values()
            .any(|s| s.bundle_dir == bundle_dir && !s.finalized);
        if is_active {
            return Err(DesktopError::InvalidArgument(
                "cannot modify a recording bundle while recording is active".into(),
            ));
        }

        let bytes = decode_write_payload(req.data_base64.as_deref(), req.text.as_deref())?;
        write_bundle_file_under(&root_dir, &safe_id, &req.relative_path, &bytes)
    }

    fn resolve_root_dir_info(req: &ResolveRootDirInput) -> DesktopResult<Value> {
        let root_dir = resolve_safe_root_dir(req.root_dir.as_deref())?;
        Ok(json!({
            "rootDir": root_dir.to_string_lossy().into_owned(),
            "exists": root_dir.is_dir(),
        }))
    }

    fn open_bundle_file(app: &AppHandle, req: &BundleFileInput) -> DesktopResult<Value> {
        let root_dir = resolve_safe_root_dir(req.root_dir.as_deref())?;
        let target = resolve_existing_bundle_file(&root_dir, &req.bundle_id, &req.relative_path)?;
        let opened = app
            .opener()
            .open_path(target.to_string_lossy().into_owned(), None::<&str>)
            .is_ok();
        Ok(json!({ "opened": opened }))
    }

    fn delete_bundle(&self, req: &DeleteBundleInput) -> DesktopResult<Value> {
        let root_dir = resolve_safe_root_dir(req.root_dir.as_deref())?;
        let safe_id = validate_single_segment(&req.bundle_id)?;
        let bundle_dir = root_dir.join(&safe_id);

        let is_active = self
            .sessions
            .lock()
            .map_err(|_| DesktopError::Sidecar("recording host lock poisoned".into()))?
            .values()
            .any(|s| s.bundle_dir == bundle_dir && !s.finalized);
        if is_active {
            return Err(DesktopError::InvalidArgument(
                "cannot delete a recording bundle while recording is active".into(),
            ));
        }

        delete_bundle_under(&root_dir, &safe_id)
    }
}

impl Default for RecordingHost {
    fn default() -> Self {
        Self::new()
    }
}

fn list_top_level_files(bundle_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(bundle_dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            entry.file_name().to_str().map(str::to_owned)
        })
        .collect();
    files.sort();
    files
}

fn resolve_existing_bundle_file(
    root_dir: &Path,
    bundle_id: &str,
    relative_path: &str,
) -> DesktopResult<PathBuf> {
    let safe_id = validate_single_segment(bundle_id)?;
    let bundle_dir = root_dir.join(&safe_id);
    let dir_meta = fs::symlink_metadata(&bundle_dir).map_err(|_| {
        DesktopError::InvalidArgument(format!("recording bundle `{safe_id}` not found"))
    })?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(DesktopError::InvalidArgument(format!(
            "recording bundle `{safe_id}` is not a regular directory"
        )));
    }
    let target = resolve_bundle_relative_path(&bundle_dir, relative_path)?;
    let file_meta = fs::symlink_metadata(&target).map_err(|_| {
        DesktopError::InvalidArgument(format!("bundle file `{relative_path}` not found"))
    })?;
    if file_meta.file_type().is_symlink() || !file_meta.is_file() {
        return Err(DesktopError::InvalidArgument(format!(
            "bundle file `{relative_path}` is not a regular file"
        )));
    }
    Ok(target)
}

fn read_bundle_file_under(
    root_dir: &Path,
    bundle_id: &str,
    relative_path: &str,
) -> DesktopResult<Value> {
    let safe_id = validate_single_segment(bundle_id)?;
    let bundle_dir = root_dir.join(&safe_id);
    let target = resolve_bundle_relative_path(&bundle_dir, relative_path)?;
    let Ok(meta) = fs::symlink_metadata(&target) else {
        return Ok(json!({ "exists": false, "content": Value::Null, "bytes": 0 }));
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(DesktopError::InvalidArgument(format!(
            "bundle file `{relative_path}` is not a regular file"
        )));
    }
    if meta.len() > MAX_TEXT_READ_BYTES {
        return Err(DesktopError::InvalidArgument(format!(
            "bundle file `{relative_path}` exceeds text read limit"
        )));
    }
    let content = fs::read_to_string(&target).map_err(|err| {
        DesktopError::InvalidArgument(format!("failed reading UTF-8 bundle file: {err}"))
    })?;
    let bytes = u64::try_from(content.len()).unwrap_or(0);
    Ok(json!({
        "exists": true,
        "content": content,
        "bytes": bytes,
    }))
}

fn decode_write_payload(data_base64: Option<&str>, text: Option<&str>) -> DesktopResult<Vec<u8>> {
    if let Some(b64) = data_base64 {
        return decode_payload_base64(b64);
    }
    if let Some(text) = text {
        if text.len() > MAX_SINGLE_WRITE_BYTES {
            return Err(DesktopError::InvalidArgument(
                "recording text payload exceeds size limit".into(),
            ));
        }
        return Ok(text.as_bytes().to_vec());
    }
    Err(DesktopError::InvalidArgument(
        "writeFile requires `dataBase64` or `text`".into(),
    ))
}

fn write_bundle_file_under(
    root_dir: &Path,
    safe_bundle_id: &str,
    relative_path: &str,
    bytes: &[u8],
) -> DesktopResult<Value> {
    let bundle_dir = root_dir.join(safe_bundle_id);
    let dir_meta = fs::symlink_metadata(&bundle_dir).map_err(|_| {
        DesktopError::InvalidArgument(format!("recording bundle `{safe_bundle_id}` not found"))
    })?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(DesktopError::InvalidArgument(format!(
            "recording bundle `{safe_bundle_id}` is not a regular directory"
        )));
    }
    if !bundle_dir.join("manifest.json").is_file() {
        return Err(DesktopError::InvalidArgument(format!(
            "directory `{safe_bundle_id}` is not a valid bundle (missing manifest.json)"
        )));
    }
    let target = resolve_bundle_relative_path(&bundle_dir, relative_path)?;
    if let Ok(existing) = fs::symlink_metadata(&target)
        && (existing.file_type().is_symlink() || !existing.is_file())
    {
        return Err(DesktopError::InvalidArgument(format!(
            "bundle target `{relative_path}` is not a regular file"
        )));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&target, bytes)?;
    let written_len = u64::try_from(bytes.len()).unwrap_or(0);
    Ok(json!({
        "relativePath": normalize_relative_slash(relative_path),
        "bytes": written_len,
    }))
}

fn delete_bundle_under(root_dir: &Path, safe_bundle_id: &str) -> DesktopResult<Value> {
    let bundle_dir = root_dir.join(safe_bundle_id);
    let Ok(meta) = fs::symlink_metadata(&bundle_dir) else {
        return Ok(json!({ "deleted": false }));
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(DesktopError::InvalidArgument(format!(
            "recording bundle `{safe_bundle_id}` is not a regular directory"
        )));
    }
    if !bundle_dir.join("manifest.json").is_file() {
        return Err(DesktopError::InvalidArgument(format!(
            "directory `{safe_bundle_id}` is not a valid bundle (missing manifest.json)"
        )));
    }
    fs::remove_dir_all(&bundle_dir)?;
    Ok(json!({ "deleted": true }))
}

fn flush_and_close_writers(session: &mut RecordingSession) {
    for mut writer in session.writers.drain().map(|(_, w)| w) {
        let _ = writer.flush();
    }
}

fn resolve_home_dir() -> DesktopResult<PathBuf> {
    crate::vscode_bridge::resolve_user_home_dir().ok_or_else(|| {
        DesktopError::Sidecar("could not resolve user home directory for recording storage".into())
    })
}

fn resolve_safe_root_dir(requested: Option<&str>) -> DesktopResult<PathBuf> {
    let home = resolve_home_dir()?;
    resolve_safe_root_under(&home, requested)
}

fn resolve_safe_root_under(home: &Path, requested: Option<&str>) -> DesktopResult<PathBuf> {
    let raw = requested.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return Ok(home.join(DEFAULT_ROOT_DIR));
    };
    if raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(DesktopError::InvalidArgument(
            "rootDir must not contain control characters".into(),
        ));
    }

    if raw == "~" || raw == "~/" || raw == "~\\" {
        return Err(DesktopError::InvalidArgument(
            "rootDir must be a subdirectory, not the bare home directory".into(),
        ));
    }

    if let Some(after_tilde) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return resolve_relative_root_under(home, after_tilde);
    }

    let path = Path::new(raw);
    if path.is_absolute() {
        return resolve_absolute_root(home, path);
    }

    resolve_relative_root_under(home, raw)
}

fn resolve_relative_root_under(home: &Path, rel: &str) -> DesktopResult<PathBuf> {
    let segments: Vec<&str> = rel.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    if segments.is_empty() || segments.len() > 12 {
        return Err(DesktopError::InvalidArgument(
            "rootDir must contain 1 to 12 path segments".into(),
        ));
    }
    let mut out = home.to_path_buf();
    for seg in segments {
        let safe = validate_root_segment(seg)?;
        out.push(safe);
    }
    if out == home {
        return Err(DesktopError::InvalidArgument(
            "rootDir must be a subdirectory, not the bare home directory".into(),
        ));
    }
    Ok(out)
}

fn resolve_absolute_root(home: &Path, path: &Path) -> DesktopResult<PathBuf> {
    let mut out = PathBuf::new();
    let mut normal_segments: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(DesktopError::InvalidArgument(
                    "rootDir must not contain `..` path traversal".into(),
                ));
            }
            Component::Normal(os) => {
                let s = os.to_str().ok_or_else(|| {
                    DesktopError::InvalidArgument("non-UTF8 rootDir path segment".into())
                })?;
                let safe = validate_root_segment(s)?;
                normal_segments.push(safe.clone());
                out.push(safe);
            }
        }
    }

    if normal_segments.is_empty() || normal_segments.len() > 16 {
        return Err(DesktopError::InvalidArgument(
            "rootDir must target a valid local directory (not a filesystem root)".into(),
        ));
    }
    if out == home {
        return Err(DesktopError::InvalidArgument(
            "rootDir must be a subdirectory, not the bare home directory".into(),
        ));
    }

    let first_lower = normal_segments[0].to_ascii_lowercase();
    let second_lower = normal_segments
        .get(1)
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        first_lower.as_str(),
        "etc"
            | "system"
            | "usr"
            | "bin"
            | "sbin"
            | "dev"
            | "proc"
            | "sys"
            | "library"
            | "boot"
            | "root"
            | "windows"
            | "program files"
            | "program files (x86)"
            | "programdata"
            | "system volume information"
            | "$recycle.bin"
    ) || (first_lower == "private" && second_lower == "etc")
    {
        return Err(DesktopError::InvalidArgument(
            "rootDir cannot point inside a protected system directory".into(),
        ));
    }

    Ok(out)
}

fn validate_root_segment(raw: &str) -> DesktopResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 160
        || trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(DesktopError::InvalidArgument(format!(
            "invalid directory segment `{raw}`"
        )));
    }
    Ok(trimmed.to_owned())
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
        assert!(resolve_safe_root_under(&fake_home, Some("~/.hidden")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some(".hidden")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some("~")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some("/")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some("/etc/pigu")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some("/tmp/pigu-rec-home")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some("/tmp/../etc")).is_err());
        assert!(resolve_safe_root_under(&fake_home, Some("a/b/c/d/e/f/g/h/i/j/k/l/m")).is_err());

        let ok = resolve_safe_root_under(&fake_home, Some("PiguMeet/Recordings")).unwrap();
        assert_eq!(ok, fake_home.join("PiguMeet").join("Recordings"));

        let tilde_cn = resolve_safe_root_under(&fake_home, Some("~/Documents/会议纪要")).unwrap();
        assert_eq!(tilde_cn, fake_home.join("Documents").join("会议纪要"));

        let abs_ok =
            resolve_safe_root_under(&fake_home, Some("/Volumes/Work/Meeting Notes/2026")).unwrap();
        assert_eq!(abs_ok, PathBuf::from("/Volumes/Work/Meeting Notes/2026"));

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

        fs::write(dir1.join("manifest.json"), "{}").unwrap();
        let written =
            write_bundle_file_under(&temp, &id1, "minutes.md", b"# Meeting Minutes\nDone").unwrap();
        assert_eq!(written["relativePath"], "minutes.md");
        assert_eq!(
            list_top_level_files(&dir1),
            vec!["manifest.json".to_owned(), "minutes.md".to_owned()]
        );

        let read_ok = read_bundle_file_under(&temp, &id1, "minutes.md").unwrap();
        assert_eq!(read_ok["exists"], true);
        assert_eq!(read_ok["content"], "# Meeting Minutes\nDone");

        // Reject writing or deleting directories without manifest.json.
        assert!(write_bundle_file_under(&temp, &id2, "minutes.md", b"nope").is_err());
        assert!(delete_bundle_under(&temp, &id2).is_err());

        let read_missing = read_bundle_file_under(&temp, &id1, "actions.json").unwrap();
        assert_eq!(read_missing["exists"], false);
        assert!(read_bundle_file_under(&temp, &id1, "../escape.txt").is_err());

        let del = delete_bundle_under(&temp, &id1).unwrap();
        assert_eq!(del["deleted"], true);
        assert!(!dir1.exists());
        assert_eq!(delete_bundle_under(&temp, &id1).unwrap()["deleted"], false);

        let _ = fs::remove_dir_all(&temp);
    }
}
