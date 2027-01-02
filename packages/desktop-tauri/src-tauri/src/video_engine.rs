//! Generic native video/audio processing host (`desktop.video`) powered by `ffmpeg`/`ffprobe`.
//!
//! Provides five focused capabilities for lightweight NLE plugins such as `Pigu Cut`:
//! 1. **Authenticated HTTP Range Media Server** (`127.0.0.1`) for zero-copy, instant-seek `<video>`
//!    and `<audio>` playback of arbitrarily large local files inside `WKWebView` / `WebView2`.
//! 2. **Media inspection & timeline assets**: `ffprobe` metadata, keyframe thumbnail strips, and
//!    normalized PCM peak waveforms.
//! 3. **Silence detection**: `ffmpeg -af silencedetect` interval extraction for one-click pause
//!    removal ("一键去气口").
//! 4. **Hardware-accelerated multi-track & lossless export**: builds deterministic `filter_complex`
//!    graphs (with WYSIWYG transparent PNG overlays for CJK/styled text & subtitles) and streams
//!    live progress events back to the renderer.
//! 5. **Project persistence & Pigu Work recording discovery**: stores human-readable JSON projects
//!    under `~/PiguCut/Projects/` so both the UI and Pigu AI skills can inspect and edit timelines.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};
use tauri_plugin_dialog::DialogExt;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, oneshot};
use tracing::{info, warn};
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};
use crate::storage::DesktopStorage;
use crate::tts_engine;

const VIDEO_STORAGE_NAMESPACE: &str = "pigu.video.v1";
const ASR_CONFIG_KEY: &str = "asrConfig";
const MAX_PROJECT_BYTES: usize = 8 * 1024 * 1024;
const MAX_OVERLAY_PNG_BYTES: usize = 16 * 1024 * 1024;
const RANGE_CHUNK_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AsrStoredConfig {
    #[serde(default)]
    models_dir: Option<String>,
    #[serde(default)]
    custom_whisper_bin: Option<String>,
}

struct AsrModelSpec {
    id: &'static str,
    name: &'static str,
    file_name: &'static str,
    size_label: &'static str,
    approx_bytes: u64,
}

const ASR_MODELS: &[AsrModelSpec] = &[
    AsrModelSpec {
        id: "small-q5_1",
        name: "Whisper Small 量化版（轻量快速）",
        file_name: "ggml-small-q5_1.bin",
        size_label: "约 190 MB",
        approx_bytes: 190 * 1024 * 1024,
    },
    AsrModelSpec {
        id: "large-v3-turbo-q5_0",
        name: "Whisper Large-v3-Turbo 量化版（高精度中英）",
        file_name: "ggml-large-v3-turbo-q5_0.bin",
        size_label: "约 574 MB",
        approx_bytes: 574 * 1024 * 1024,
    },
];

struct MediaServerHandle {
    origin: String,
    token: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for MediaServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

#[derive(Clone)]
struct MediaServerState {
    token: String,
    files: Arc<StdMutex<HashMap<String, PathBuf>>>,
}

#[derive(Deserialize)]
struct MediaTokenQuery {
    token: Option<String>,
}

struct ActiveExportJob {
    cancel_tx: Option<oneshot::Sender<()>>,
}

/// Manages local HTTP Range media streaming, `ffmpeg`/`ffprobe` analysis, export jobs,
/// on-demand ASR model management, and project storage for `desktop.video`.
pub struct VideoEngineHost {
    storage: Arc<DesktopStorage>,
    server: Mutex<Option<MediaServerHandle>>,
    media_files: Arc<StdMutex<HashMap<String, PathBuf>>>,
    path_to_id: StdMutex<HashMap<PathBuf, String>>,
    active_jobs: Arc<Mutex<HashMap<String, ActiveExportJob>>>,
    active_downloads: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
    active_tts_downloads: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl VideoEngineHost {
    /// Creates a new lazily-initialized `VideoEngineHost`.
    #[must_use]
    pub fn new(storage: Arc<DesktopStorage>) -> Self {
        Self {
            storage,
            server: Mutex::new(None),
            media_files: Arc::new(StdMutex::new(HashMap::new())),
            path_to_id: StdMutex::new(HashMap::new()),
            active_jobs: Arc::new(Mutex::new(HashMap::new())),
            active_downloads: Arc::new(Mutex::new(HashMap::new())),
            active_tts_downloads: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Cancels any active export/download jobs and shuts down the loopback Range server on exit.
    pub async fn shutdown(&self) {
        {
            let mut jobs = self.active_jobs.lock().await;
            for (_, mut job) in jobs.drain() {
                if let Some(tx) = job.cancel_tx.take() {
                    let _ = tx.send(());
                }
            }
        }
        {
            let mut dls = self.active_downloads.lock().await;
            for (_, tx) in dls.drain() {
                let _ = tx.send(());
            }
        }
        {
            let mut tdls = self.active_tts_downloads.lock().await;
            for (_, tx) in tdls.drain() {
                let _ = tx.send(());
            }
        }
        let mut srv = self.server.lock().await;
        *srv = None;
    }

    /// Dispatches `desktop.video.*` RPC calls from renderer plugins.
    pub async fn handle_call(
        &self,
        app: &AppHandle,
        method: &str,
        input: Value,
    ) -> DesktopResult<Value> {
        match method {
            "capabilities" => cmd_capabilities().await,
            "probe" => self.cmd_probe(input).await,
            "thumbnails" => cmd_thumbnails(input).await,
            "waveform" => cmd_waveform(input).await,
            "detectSilences" => cmd_detect_silences(input).await,
            "export" => self.cmd_export(app, input).await,
            "cancelExport" => self.cmd_cancel_export(input).await,
            "pickSavePath" => cmd_pick_save_path(app, input).await,
            "saveProject" => cmd_save_project(input).await,
            "loadProject" => cmd_load_project(input).await,
            "listProjects" => cmd_list_projects().await,
            "deleteProject" => cmd_delete_project(input).await,
            "listWorkRecordings" => cmd_list_work_recordings().await,
            "asrStatus" => Ok(self.build_asr_status().await),
            "setAsrConfig" => self.cmd_set_asr_config(input).await,
            "downloadAsrModel" => self.cmd_download_asr_model(app, input).await,
            "cancelAsrDownload" => self.cmd_cancel_asr_download(input).await,
            "deleteAsrModel" => self.cmd_delete_asr_model(input).await,
            "transcribe" => self.cmd_transcribe(input).await,
            "ttsStatus" => Ok(self.build_tts_status().await),
            "setTtsConfig" => self.cmd_set_tts_config(input).await,
            "downloadTtsModel" => self.cmd_download_tts_model(app, input).await,
            "cancelTtsDownload" => self.cmd_cancel_tts_download(input).await,
            "deleteTtsModel" => self.cmd_delete_tts_model(input).await,
            "synthesizeSpeech" => self.cmd_synthesize_speech(input).await,
            other => Err(DesktopError::Plugin {
                code: "unsupported_method".into(),
                message: format!("unknown desktop.video method: {other}"),
            }),
        }
    }

    async fn ensure_media_server(&self) -> DesktopResult<(String, String)> {
        let mut guard = self.server.lock().await;
        if let Some(existing) = guard.as_ref() {
            return Ok((existing.origin.clone(), existing.token.clone()));
        }

        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let origin = format!("http://127.0.0.1:{port}");
        let mut token_bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut token_bytes);
        let token = URL_SAFE_NO_PAD.encode(token_bytes);

        let router_state = MediaServerState {
            token: token.clone(),
            files: Arc::clone(&self.media_files),
        };
        let router = Router::new()
            .route("/media/{id}", get(serve_media_range))
            .with_state(router_state);

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let srv = axum::serve(listener, router).with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            });
            if let Err(err) = srv.await {
                warn!("video range media server exited: {err}");
            }
        });

        *guard = Some(MediaServerHandle {
            origin: origin.clone(),
            token: token.clone(),
            shutdown_tx: Some(shutdown_tx),
        });
        Ok((origin, token))
    }

    async fn register_media_url(&self, path: &Path) -> DesktopResult<(String, String)> {
        let canonical = tokio::fs::canonicalize(path)
            .await
            .unwrap_or_else(|_| path.to_path_buf());
        let (origin, token) = self.ensure_media_server().await?;
        let media_id = {
            let mut reverse = self.path_to_id.lock().map_err(|_| DesktopError::Plugin {
                code: "lock_poisoned".into(),
                message: "media registry lock poisoned".into(),
            })?;
            if let Some(existing) = reverse.get(&canonical) {
                existing.clone()
            } else {
                let id = format!("m_{}", Uuid::new_v4().simple());
                if let Ok(mut files) = self.media_files.lock() {
                    files.insert(id.clone(), canonical.clone());
                }
                reverse.insert(canonical, id.clone());
                id
            }
        };
        let url = format!("{origin}/media/{media_id}?token={token}");
        Ok((media_id, url))
    }

    async fn cmd_probe(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        struct Req {
            path: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let path = PathBuf::from(req.path.trim());
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|_| DesktopError::Plugin {
                code: "not_found".into(),
                message: format!("未找到媒体文件：{}", path.display()),
            })?;
        if !meta.is_file() {
            return Err(DesktopError::Plugin {
                code: "invalid_file".into(),
                message: "所选路径不是有效文件".into(),
            });
        }

        let (media_id, media_url) = self.register_media_url(&path).await?;
        let name = path.file_name().map_or_else(
            || "未命名素材".to_owned(),
            |s| s.to_string_lossy().into_owned(),
        );
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();

        if is_image_ext(&ext) {
            let (width, height) = probe_image_dimensions(&path).await.unwrap_or((1920, 1080));
            return Ok(json!({
                "mediaId": media_id,
                "mediaUrl": media_url,
                "path": path.to_string_lossy(),
                "name": name,
                "kind": "image",
                "durationSec": 5.0,
                "width": width,
                "height": height,
                "fps": 30.0,
                "hasVideo": true,
                "hasAudio": false,
                "codec": ext,
                "sizeBytes": meta.len(),
            }));
        }

        let ffprobe = resolve_media_binary("ffprobe").ok_or_else(|| DesktopError::Plugin {
            code: "ffprobe_missing".into(),
            message: "未检测到 ffprobe，请安装 ffmpeg（macOS 可执行 brew install ffmpeg）".into(),
        })?;

        let mut cmd = Command::new(&ffprobe);
        cmd.args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(&path)
        .stdin(Stdio::null());
        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x0800_0000);

        let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
            .await
            .map_err(|_| DesktopError::Plugin {
                code: "probe_timeout".into(),
                message: "解析媒体文件超时".into(),
            })?
            .map_err(|e| DesktopError::Plugin {
                code: "probe_failed".into(),
                message: format!("调用 ffprobe 失败：{e}"),
            })?;

        if !output.status.success() {
            return Err(DesktopError::Plugin {
                code: "probe_failed".into(),
                message: "无法解析该媒体文件，请确认格式是否受支持".into(),
            });
        }

        let raw: Value =
            serde_json::from_slice(&output.stdout).map_err(|e| DesktopError::Plugin {
                code: "probe_parse".into(),
                message: format!("解析媒体元数据失败：{e}"),
            })?;
        let parsed = parse_ffprobe_metadata(&raw, &ext);

        Ok(json!({
            "mediaId": media_id,
            "mediaUrl": media_url,
            "path": path.to_string_lossy(),
            "name": name,
            "kind": parsed.kind,
            "durationSec": parsed.duration_sec,
            "width": parsed.width,
            "height": parsed.height,
            "fps": parsed.fps,
            "hasVideo": parsed.has_video,
            "hasAudio": parsed.has_audio,
            "codec": parsed.codec,
            "sizeBytes": meta.len(),
        }))
    }

    async fn cmd_export(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        let plan: ExportPlan = serde_json::from_value(input)?;
        if plan.duration_sec <= 0.05 {
            return Err(DesktopError::Plugin {
                code: "empty_timeline".into(),
                message: "时间轴为空，无法导出".into(),
            });
        }
        let ffmpeg = resolve_media_binary("ffmpeg").ok_or_else(|| DesktopError::Plugin {
            code: "ffmpeg_missing".into(),
            message: "未检测到 ffmpeg，请先安装 ffmpeg（macOS 可运行 brew install ffmpeg）".into(),
        })?;
        let hw_encoder = detect_hw_encoder(&ffmpeg).await;

        let output_path = resolve_export_output_path(&plan);
        if let Some(parent) = output_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let job_id = format!("exp_{}", Uuid::new_v4().simple());
        let tmp_dir = std::env::temp_dir().join(format!("pigu_export_{job_id}"));
        tokio::fs::create_dir_all(&tmp_dir).await?;

        let overlay_files = materialize_overlay_pngs(&plan.overlays, &tmp_dir).await?;
        let args =
            build_ffmpeg_export_args(&plan, &overlay_files, &output_path, hw_encoder.as_deref())?;

        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        {
            let mut jobs = self.active_jobs.lock().await;
            jobs.insert(
                job_id.clone(),
                ActiveExportJob {
                    cancel_tx: Some(cancel_tx),
                },
            );
        }

        info!(
            job_id = %job_id,
            format = %plan.format,
            output = %output_path.display(),
            hw = ?hw_encoder,
            "starting Pigu Cut ffmpeg export"
        );

        let app_handle = app.clone();
        let jobs_map = Arc::clone(&self.active_jobs);
        let job_id_bg = job_id.clone();
        let out_path_str = output_path.to_string_lossy().into_owned();
        let total_dur = plan.duration_sec.max(0.1);

        tokio::spawn(async move {
            run_export_job(
                app_handle,
                jobs_map,
                job_id_bg,
                ffmpeg,
                args,
                output_path,
                tmp_dir,
                total_dur,
                cancel_rx,
            )
            .await;
        });

        Ok(json!({
            "jobId": job_id,
            "outputPath": out_path_str,
            "hwEncoder": hw_encoder,
        }))
    }

    async fn cmd_cancel_export(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            job_id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let cancelled = {
            let mut jobs = self.active_jobs.lock().await;
            if let Some(mut job) = jobs.remove(&req.job_id) {
                if let Some(tx) = job.cancel_tx.take() {
                    let _ = tx.send(());
                }
                true
            } else {
                false
            }
        };
        Ok(json!({ "cancelled": cancelled }))
    }

    async fn build_asr_status(&self) -> Value {
        let cfg = load_asr_config(&self.storage);
        let models_dir = resolve_asr_models_dir(&cfg);
        let whisper_bin = resolve_whisper_binary(cfg.custom_whisper_bin.as_deref());
        let downloading: Vec<String> = self.active_downloads.lock().await.keys().cloned().collect();

        let dir_clone = models_dir.clone();
        let models = tokio::task::spawn_blocking(move || {
            ASR_MODELS
                .iter()
                .map(|spec| {
                    let path = dir_clone.join(spec.file_name);
                    let meta = std::fs::metadata(&path)
                        .ok()
                        .filter(std::fs::Metadata::is_file);
                    let actual_bytes = meta.as_ref().map_or(0, std::fs::Metadata::len);
                    let installed = actual_bytes > 1_000_000;
                    json!({
                        "id": spec.id,
                        "name": spec.name,
                        "fileName": spec.file_name,
                        "sizeLabel": spec.size_label,
                        "approxBytes": spec.approx_bytes,
                        "installed": installed,
                        "actualBytes": actual_bytes,
                        "filePath": path.to_string_lossy(),
                    })
                })
                .collect::<Vec<Value>>()
        })
        .await
        .unwrap_or_default();

        json!({
            "whisperInstalled": whisper_bin.is_some(),
            "whisperPath": whisper_bin.map(|p| p.to_string_lossy().into_owned()),
            "customWhisperBin": cfg.custom_whisper_bin,
            "modelsDir": models_dir.to_string_lossy(),
            "downloadingModelIds": downloading,
            "models": models,
        })
    }

    async fn cmd_set_asr_config(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            models_dir: Option<String>,
            custom_whisper_bin: Option<String>,
        }
        let req: Req = serde_json::from_value(input)?;
        let mut cfg = load_asr_config(&self.storage);

        if let Some(raw_dir) = req.models_dir {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                cfg.models_dir = None;
            } else {
                let p = PathBuf::from(trimmed);
                if !p.is_absolute() {
                    return Err(DesktopError::Plugin {
                        code: "invalid_path".into(),
                        message: "模型存放路径必须是绝对路径".into(),
                    });
                }
                cfg.models_dir = Some(trimmed.to_owned());
            }
        }
        if let Some(raw_bin) = req.custom_whisper_bin {
            let trimmed = raw_bin.trim();
            cfg.custom_whisper_bin = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }

        save_asr_config(&self.storage, &cfg);
        Ok(self.build_asr_status().await)
    }

    async fn cmd_download_asr_model(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            model_id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let spec = ASR_MODELS
            .iter()
            .find(|m| m.id == req.model_id.trim())
            .ok_or_else(|| DesktopError::Plugin {
                code: "unknown_model".into(),
                message: format!("不支持的模型 ID：{}", req.model_id),
            })?;

        let cfg = load_asr_config(&self.storage);
        let models_dir = resolve_asr_models_dir(&cfg);
        tokio::fs::create_dir_all(&models_dir).await?;
        let target_path = models_dir.join(spec.file_name);

        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        {
            let mut dls = self.active_downloads.lock().await;
            if dls.contains_key(spec.id) {
                return Err(DesktopError::Plugin {
                    code: "already_downloading".into(),
                    message: "该模型正在下载中".into(),
                });
            }
            dls.insert(spec.id.to_owned(), cancel_tx);
        }

        let app_handle = app.clone();
        let dls_map = Arc::clone(&self.active_downloads);
        let model_id = spec.id.to_owned();
        let file_name = spec.file_name.to_owned();
        let approx_bytes = spec.approx_bytes;

        tokio::spawn(async move {
            run_asr_model_download(
                app_handle,
                dls_map,
                model_id,
                file_name,
                target_path,
                approx_bytes,
                cancel_rx,
            )
            .await;
        });

        Ok(json!({
            "started": true,
            "modelId": spec.id,
            "modelsDir": models_dir.to_string_lossy(),
        }))
    }

    async fn cmd_cancel_asr_download(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            model_id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let cancelled = {
            let mut dls = self.active_downloads.lock().await;
            if let Some(tx) = dls.remove(req.model_id.trim()) {
                let _ = tx.send(());
                true
            } else {
                false
            }
        };
        Ok(json!({ "cancelled": cancelled }))
    }

    async fn cmd_delete_asr_model(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            model_id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let spec = ASR_MODELS
            .iter()
            .find(|m| m.id == req.model_id.trim())
            .ok_or_else(|| DesktopError::Plugin {
                code: "unknown_model".into(),
                message: format!("不支持的模型 ID：{}", req.model_id),
            })?;
        let cfg = load_asr_config(&self.storage);
        let models_dir = resolve_asr_models_dir(&cfg);
        let target = models_dir.join(spec.file_name);
        let part = models_dir.join(format!("{}.part", spec.file_name));
        let _ = tokio::fs::remove_file(&part).await;
        let _ = tokio::fs::remove_file(&target).await;
        Ok(self.build_asr_status().await)
    }

    async fn cmd_transcribe(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            path: String,
            #[serde(default = "default_asr_mode")]
            mode: String,
            model_id: Option<String>,
            language: Option<String>,
            api_base_url: Option<String>,
            api_key: Option<String>,
            api_model: Option<String>,
            trim_start_sec: Option<f64>,
            duration_sec: Option<f64>,
        }
        fn default_asr_mode() -> String {
            "local".to_owned()
        }

        let req: Req = serde_json::from_value(input)?;
        let src_path = PathBuf::from(req.path.trim());
        if !src_path.is_file() {
            return Err(DesktopError::Plugin {
                code: "not_found".into(),
                message: "未找到待识别的视频或音频文件".into(),
            });
        }
        let ffmpeg = resolve_media_binary("ffmpeg").ok_or_else(|| DesktopError::Plugin {
            code: "ffmpeg_missing".into(),
            message: "未检测到 ffmpeg，无法提取音频轨道".into(),
        })?;

        let tmp_dir = std::env::temp_dir().join(format!("pigu_asr_{}", Uuid::new_v4().simple()));
        tokio::fs::create_dir_all(&tmp_dir).await?;
        let lang = req
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("zh");

        let result = if req.mode.eq_ignore_ascii_case("api") {
            let api_base = req
                .api_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| DesktopError::Plugin {
                    code: "missing_api_url".into(),
                    message: "请填写语音识别 API 地址（如 https://api.siliconflow.cn/v1）".into(),
                })?;
            let api_key = req.api_key.as_deref().map_or("", str::trim);
            let api_model = req
                .api_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("whisper-1");

            let mp3_path = tmp_dir.join("audio.mp3");
            extract_asr_audio(
                &ffmpeg,
                &src_path,
                &mp3_path,
                false,
                req.trim_start_sec,
                req.duration_sec,
            )
            .await?;
            transcribe_via_cloud_api(&mp3_path, api_base, api_key, api_model, lang).await
        } else {
            let cfg = load_asr_config(&self.storage);
            let whisper_bin = resolve_whisper_binary(cfg.custom_whisper_bin.as_deref())
                .ok_or_else(|| DesktopError::Plugin {
                    code: "whisper_missing".into(),
                    message: "本机尚未安装 whisper-cli（macOS 可运行 brew install whisper-cpp，或在设置中指定本地 whisper-cli 路径，也可切换到「云端 API」零安装识别）".into(),
                })?;
            let model_id = req.model_id.as_deref().unwrap_or("small-q5_1");
            let spec = ASR_MODELS
                .iter()
                .find(|m| m.id == model_id)
                .ok_or_else(|| DesktopError::Plugin {
                    code: "unknown_model".into(),
                    message: format!("未知模型：{model_id}"),
                })?;
            let model_path = resolve_asr_models_dir(&cfg).join(spec.file_name);
            if !model_path.is_file() {
                return Err(DesktopError::Plugin {
                    code: "model_missing".into(),
                    message: format!("模型 {} 尚未下载，请先点击「下载模型」", spec.name),
                });
            }
            let wav_path = tmp_dir.join("audio.wav");
            extract_asr_audio(
                &ffmpeg,
                &src_path,
                &wav_path,
                true,
                req.trim_start_sec,
                req.duration_sec,
            )
            .await?;
            transcribe_via_whisper_cli(&whisper_bin, &model_path, &wav_path, &tmp_dir, lang).await
        };

        let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
        let segments = result?;
        Ok(json!({ "segments": segments }))
    }

    async fn build_tts_status(&self) -> Value {
        let home = user_home_dir();
        tts_engine::build_tts_status(
            &self.storage,
            &self.active_tts_downloads,
            &home,
            resolve_media_binary,
        )
        .await
    }

    async fn cmd_set_tts_config(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            models_dir: Option<String>,
            custom_tts_bin: Option<String>,
        }
        let req: Req = serde_json::from_value(input)?;
        let mut cfg = tts_engine::load_tts_config(&self.storage);

        if let Some(raw_dir) = req.models_dir {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                cfg.models_dir = None;
            } else {
                let p = PathBuf::from(trimmed);
                if !p.is_absolute() {
                    return Err(DesktopError::Plugin {
                        code: "invalid_path".into(),
                        message: "语音模型存放路径必须是绝对路径".into(),
                    });
                }
                cfg.models_dir = Some(trimmed.to_owned());
            }
        }
        if let Some(raw_bin) = req.custom_tts_bin {
            let trimmed = raw_bin.trim();
            cfg.custom_tts_bin = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }

        tts_engine::save_tts_config(&self.storage, &cfg);
        Ok(self.build_tts_status().await)
    }

    async fn cmd_download_tts_model(&self, app: &AppHandle, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            model_id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let spec = tts_engine::LOCAL_TTS_MODELS
            .iter()
            .find(|m| m.id == req.model_id.trim())
            .ok_or_else(|| DesktopError::Plugin {
                code: "unknown_model".into(),
                message: format!("不支持的语音模型 ID：{}", req.model_id),
            })?;

        let cfg = tts_engine::load_tts_config(&self.storage);
        let models_dir = tts_engine::resolve_tts_models_dir(&cfg, &user_home_dir());
        tokio::fs::create_dir_all(&models_dir).await?;

        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        {
            let mut dls = self.active_tts_downloads.lock().await;
            if dls.contains_key(spec.id) {
                return Err(DesktopError::Plugin {
                    code: "already_downloading".into(),
                    message: "该语音模型正在下载中".into(),
                });
            }
            dls.insert(spec.id.to_owned(), cancel_tx);
        }

        let app_handle = app.clone();
        let dls_map = Arc::clone(&self.active_tts_downloads);
        let model_id = spec.id.to_owned();
        let archive_name = spec.archive_name.to_owned();
        let dir_name = spec.dir_name.to_owned();
        let models_dir_str = models_dir.to_string_lossy().into_owned();
        let approx_bytes = spec.approx_bytes;

        tokio::spawn(async move {
            tts_engine::run_tts_model_download(
                app_handle,
                dls_map,
                model_id,
                archive_name,
                dir_name,
                models_dir,
                approx_bytes,
                cancel_rx,
            )
            .await;
        });

        Ok(json!({
            "started": true,
            "modelId": spec.id,
            "modelsDir": models_dir_str,
        }))
    }

    async fn cmd_cancel_tts_download(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            model_id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let cancelled = {
            let mut dls = self.active_tts_downloads.lock().await;
            if let Some(tx) = dls.remove(req.model_id.trim()) {
                let _ = tx.send(());
                true
            } else {
                false
            }
        };
        Ok(json!({ "cancelled": cancelled }))
    }

    async fn cmd_delete_tts_model(&self, input: Value) -> DesktopResult<Value> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Req {
            model_id: String,
        }
        let req: Req = serde_json::from_value(input)?;
        let spec = tts_engine::LOCAL_TTS_MODELS
            .iter()
            .find(|m| m.id == req.model_id.trim())
            .ok_or_else(|| DesktopError::Plugin {
                code: "unknown_model".into(),
                message: format!("不支持的语音模型 ID：{}", req.model_id),
            })?;
        let cfg = tts_engine::load_tts_config(&self.storage);
        let models_dir = tts_engine::resolve_tts_models_dir(&cfg, &user_home_dir());
        let dir_target = models_dir.join(spec.dir_name);
        let part = models_dir.join(format!("{}.part", spec.archive_name));
        let _ = tokio::fs::remove_file(&part).await;
        let _ = tokio::fs::remove_dir_all(&dir_target).await;
        Ok(self.build_tts_status().await)
    }

    async fn cmd_synthesize_speech(&self, input: Value) -> DesktopResult<Value> {
        let req: tts_engine::SynthesizeSpeechReq = serde_json::from_value(input)?;
        let home = user_home_dir();
        let audio_path =
            tts_engine::synthesize_to_file(&req, &self.storage, &home, resolve_media_binary)
                .await?;
        self.cmd_probe(json!({ "path": audio_path.to_string_lossy() }))
            .await
    }
}

/* =========================== Stateless FFmpeg Analysis Commands =========================== */

async fn cmd_capabilities() -> DesktopResult<Value> {
    let ffmpeg = resolve_media_binary("ffmpeg");
    let ffprobe = resolve_media_binary("ffprobe");
    let (version, hw_encoder) = if let Some(ref bin) = ffmpeg {
        let ver = probe_ffmpeg_version(bin).await;
        let hw = detect_hw_encoder(bin).await;
        (ver, hw)
    } else {
        (None, None)
    };
    let projects_dir = default_projects_dir();
    let exports_dir = default_exports_dir();
    Ok(json!({
        "available": ffmpeg.is_some() && ffprobe.is_some(),
        "ffmpegPath": ffmpeg.map(|p| p.to_string_lossy().into_owned()),
        "ffprobePath": ffprobe.map(|p| p.to_string_lossy().into_owned()),
        "version": version,
        "hwEncoder": hw_encoder,
        "projectsDir": projects_dir.to_string_lossy(),
        "exportsDir": exports_dir.to_string_lossy(),
    }))
}

async fn cmd_thumbnails(input: Value) -> DesktopResult<Value> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Req {
        path: String,
        count: Option<u32>,
        height: Option<u32>,
        duration_sec: Option<f64>,
    }
    let req: Req = serde_json::from_value(input)?;
    let path = PathBuf::from(req.path.trim());
    if !path.is_file() {
        return Err(DesktopError::Plugin {
            code: "not_found".into(),
            message: "未找到视频文件".into(),
        });
    }
    let ffmpeg = resolve_media_binary("ffmpeg").ok_or_else(|| DesktopError::Plugin {
        code: "ffmpeg_missing".into(),
        message: "未检测到 ffmpeg".into(),
    })?;

    let count = req.count.unwrap_or(8).clamp(1, 24);
    let height = req.height.unwrap_or(64).clamp(32, 180);
    let duration = req.duration_sec.unwrap_or(10.0).max(0.5);
    let fps = (f64::from(count) / duration).clamp(0.02, 4.0);

    let tmp_dir = std::env::temp_dir().join(format!("pigu_thumbs_{}", Uuid::new_v4().simple()));
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let pattern = tmp_dir.join("frame_%03d.jpg");

    let vf = format!("fps={fps:.4},scale=-2:{height}");
    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-v", "error", "-y", "-i"])
        .arg(&path)
        .args(["-vf", &vf, "-frames:v", &count.to_string(), "-q:v", "6"])
        .arg(&pattern)
        .stdin(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let _ = tokio::time::timeout(Duration::from_secs(20), cmd.output()).await;

    let dir_clone = tmp_dir.clone();
    let data_urls = tokio::task::spawn_blocking(move || {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir_clone)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
            .collect();
        entries.sort();
        let mut urls = Vec::with_capacity(entries.len());
        for frame in entries {
            if let Ok(bytes) = std::fs::read(&frame)
                && !bytes.is_empty()
            {
                urls.push(format!(
                    "data:image/jpeg;base64,{}",
                    BASE64_STD.encode(bytes)
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&dir_clone);
        urls
    })
    .await
    .unwrap_or_default();

    Ok(json!({ "thumbnails": data_urls }))
}

async fn cmd_waveform(input: Value) -> DesktopResult<Value> {
    #[derive(Deserialize)]
    struct Req {
        path: String,
        buckets: Option<usize>,
    }
    let req: Req = serde_json::from_value(input)?;
    let path = PathBuf::from(req.path.trim());
    if !path.is_file() {
        return Err(DesktopError::Plugin {
            code: "not_found".into(),
            message: "未找到音频或视频文件".into(),
        });
    }
    let ffmpeg = resolve_media_binary("ffmpeg").ok_or_else(|| DesktopError::Plugin {
        code: "ffmpeg_missing".into(),
        message: "未检测到 ffmpeg".into(),
    })?;
    let buckets = req.buckets.unwrap_or(120).clamp(16, 400);

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-v", "error", "-i"])
        .arg(&path)
        .args(["-vn", "-ac", "1", "-ar", "4000", "-f", "s16le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let output = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "waveform_timeout".into(),
            message: "生成音频波形超时".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "waveform_failed".into(),
            message: format!("提取音频波形失败：{e}"),
        })?;

    let peaks = compute_pcm16_waveform(&output.stdout, buckets);
    Ok(json!({ "peaks": peaks }))
}

async fn cmd_detect_silences(input: Value) -> DesktopResult<Value> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Req {
        path: String,
        noise_db: Option<f64>,
        min_duration_sec: Option<f64>,
    }
    let req: Req = serde_json::from_value(input)?;
    let path = PathBuf::from(req.path.trim());
    if !path.is_file() {
        return Err(DesktopError::Plugin {
            code: "not_found".into(),
            message: "未找到媒体文件".into(),
        });
    }
    let ffmpeg = resolve_media_binary("ffmpeg").ok_or_else(|| DesktopError::Plugin {
        code: "ffmpeg_missing".into(),
        message: "未检测到 ffmpeg，无法执行静音检测".into(),
    })?;

    let noise_db = req.noise_db.unwrap_or(-35.0).clamp(-70.0, -10.0);
    let min_dur = req.min_duration_sec.unwrap_or(0.55).clamp(0.15, 10.0);
    let filter = format!("silencedetect=noise={noise_db:.1}dB:d={min_dur:.2}");

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-i"])
        .arg(&path)
        .args(["-vn", "-af", &filter, "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let output = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "silence_timeout".into(),
            message: "静音检测超时".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "silence_failed".into(),
            message: format!("静音检测执行失败：{e}"),
        })?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    let silences = parse_silence_detect_output(&stderr);
    Ok(json!({ "silences": silences }))
}

/* =========================== Export Plan & FFmpeg Graph Builder =========================== */

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportPlan {
    width: u32,
    height: u32,
    fps: u32,
    duration_sec: f64,
    #[serde(default = "default_export_format")]
    format: String,
    #[serde(default = "default_export_quality")]
    quality: String,
    output_path: Option<String>,
    project_name: Option<String>,
    #[serde(default)]
    video_clips: Vec<ExportVideoClip>,
    #[serde(default)]
    audio_clips: Vec<ExportAudioClip>,
    #[serde(default)]
    overlays: Vec<ExportOverlayPng>,
}

fn default_export_format() -> String {
    "mp4".to_owned()
}

fn default_export_quality() -> String {
    "high".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportVideoClip {
    path: String,
    is_image: bool,
    start_sec: f64,
    duration_sec: f64,
    trim_start_sec: f64,
    #[serde(default = "default_one")]
    speed: f64,
    #[serde(default = "default_one")]
    opacity: f64,
    #[serde(default = "default_one")]
    scale: f64,
    #[serde(default)]
    pos_x: f64,
    #[serde(default)]
    pos_y: f64,
    #[serde(default)]
    rotation: f64,
    #[serde(default)]
    brightness: f64,
    #[serde(default = "default_one")]
    contrast: f64,
    #[serde(default = "default_one")]
    saturation: f64,
    #[serde(default)]
    fade_in_sec: f64,
    #[serde(default)]
    fade_out_sec: f64,
    #[serde(default)]
    filter_preset: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportAudioClip {
    path: String,
    start_sec: f64,
    duration_sec: f64,
    trim_start_sec: f64,
    #[serde(default = "default_one")]
    speed: f64,
    #[serde(default = "default_one")]
    volume: f64,
    #[serde(default)]
    fade_in_sec: f64,
    #[serde(default)]
    fade_out_sec: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportOverlayPng {
    png_base64: String,
    start_sec: f64,
    duration_sec: f64,
    #[serde(default)]
    fade_in_sec: f64,
    #[serde(default)]
    fade_out_sec: f64,
}

const fn default_one() -> f64 {
    1.0
}

async fn materialize_overlay_pngs(
    overlays: &[ExportOverlayPng],
    tmp_dir: &Path,
) -> DesktopResult<Vec<(PathBuf, ExportOverlayPng)>> {
    let mut out = Vec::with_capacity(overlays.len());
    for (idx, ov) in overlays.iter().enumerate() {
        let raw_b64 = ov
            .png_base64
            .split_once(',')
            .map_or(ov.png_base64.as_str(), |(_, rhs)| rhs)
            .trim();
        let bytes = BASE64_STD
            .decode(raw_b64)
            .map_err(|e| DesktopError::Plugin {
                code: "invalid_overlay".into(),
                message: format!("字幕/文字图层编码无效：{e}"),
            })?;
        if bytes.len() > MAX_OVERLAY_PNG_BYTES {
            return Err(DesktopError::Plugin {
                code: "overlay_too_large".into(),
                message: "单个文字图层体积超过上限".into(),
            });
        }
        let path = tmp_dir.join(format!("overlay_{idx:03}.png"));
        tokio::fs::write(&path, &bytes).await?;
        out.push((path, ov.clone()));
    }
    Ok(out)
}

fn build_atempo_chain(speed: f64) -> String {
    let mut remaining = speed.clamp(0.25, 4.0);
    let mut parts = Vec::new();
    while remaining > 2.0 + 1e-4 {
        parts.push("atempo=2.0".to_owned());
        remaining /= 2.0;
    }
    while remaining < 0.5 - 1e-4 {
        parts.push("atempo=0.5".to_owned());
        remaining /= 0.5;
    }
    if (remaining - 1.0).abs() > 1e-3 {
        parts.push(format!("atempo={remaining:.4}"));
    }
    parts.join(",")
}

fn preset_filter_chain(preset: &str) -> Option<&'static str> {
    match preset {
        "cinematic" => Some(
            "eq=contrast=1.12:saturation=1.15:brightness=-0.02,colorbalance=rs=-0.04:gs=0.01:bs=0.08:rh=0.06:gh=0.02:bh=-0.05",
        ),
        "warm" => Some(
            "eq=contrast=1.06:saturation=1.12:brightness=0.03,colorbalance=rm=0.07:gm=0.02:bm=-0.06",
        ),
        "fresh" => Some(
            "eq=contrast=1.04:saturation=1.08:brightness=0.05,colorbalance=rm=-0.02:gm=0.03:bm=0.05",
        ),
        "bw" => Some("hue=s=0,eq=contrast=1.18"),
        "vivid" => Some("eq=contrast=1.16:saturation=1.32:brightness=0.01"),
        "cyber" => {
            Some("eq=contrast=1.20:saturation=1.35,colorbalance=rs=0.06:bs=0.12:rh=-0.04:bh=0.08")
        }
        _ => None,
    }
}

// Numeric casts below operate on explicitly clamped positive dimensions, pixel offsets, and ms delays.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn build_ffmpeg_export_args(
    plan: &ExportPlan,
    overlays: &[(PathBuf, ExportOverlayPng)],
    output_path: &Path,
    hw_encoder: Option<&str>,
) -> DesktopResult<Vec<String>> {
    let format = plan.format.to_ascii_lowercase();
    let width = (plan.width.clamp(320, 3840) / 2) * 2;
    let height = (plan.height.clamp(240, 3840) / 2) * 2;
    let fps = plan.fps.clamp(12, 60);
    let total_dur = plan.duration_sec.max(0.1);

    // Lossless fast-cut path (LosslessCut style): zero re-encoding for single video clip trim.
    if format == "lossless" {
        let clip = plan
            .video_clips
            .first()
            .filter(|c| !c.is_image)
            .ok_or_else(|| DesktopError::Plugin {
                code: "lossless_requires_video".into(),
                message: "无损快剪需要时间轴上至少有一个视频片段".into(),
            })?;
        return Ok(vec![
            "-v".into(),
            "error".into(),
            "-y".into(),
            "-progress".into(),
            "pipe:1".into(),
            "-ss".into(),
            format!("{:.3}", clip.trim_start_sec.max(0.0)),
            "-i".into(),
            clip.path.clone(),
            "-t".into(),
            format!("{:.3}", clip.duration_sec.max(0.1)),
            "-c".into(),
            "copy".into(),
            "-avoid_negative_ts".into(),
            "make_zero".into(),
            "-movflags".into(),
            "+faststart".into(),
            output_path.to_string_lossy().into_owned(),
        ]);
    }

    let mut args: Vec<String> = vec![
        "-v".into(),
        "error".into(),
        "-y".into(),
        "-progress".into(),
        "pipe:1".into(),
    ];

    let audio_only = matches!(format.as_str(), "mp3" | "wav");
    let mut input_idx: usize = 0;
    let mut filter_parts: Vec<String> = Vec::new();

    if !audio_only {
        filter_parts.push(format!(
            "color=c=black:s={width}x{height}:r={fps}:d={total_dur:.3},format=rgba[vbase]"
        ));
        let mut current_video = "vbase".to_owned();

        for (i, clip) in plan.video_clips.iter().enumerate() {
            let src_idx = input_idx;
            input_idx += 1;
            let clip_dur = clip.duration_sec.max(0.05);
            let speed = clip.speed.clamp(0.25, 4.0);
            let src_dur = clip_dur * speed;

            if clip.is_image {
                args.extend([
                    "-loop".into(),
                    "1".into(),
                    "-t".into(),
                    format!("{clip_dur:.3}"),
                    "-i".into(),
                    clip.path.clone(),
                ]);
            } else {
                args.extend([
                    "-ss".into(),
                    format!("{:.3}", clip.trim_start_sec.max(0.0)),
                    "-t".into(),
                    format!("{src_dur:.3}"),
                    "-i".into(),
                    clip.path.clone(),
                ]);
            }

            let target_w = ((f64::from(width) * clip.scale.clamp(0.1, 4.0)) as u32).clamp(16, 7680);
            let target_h =
                ((f64::from(height) * clip.scale.clamp(0.1, 4.0)) as u32).clamp(16, 7680);
            let mut chain: Vec<String> = Vec::new();
            if clip.is_image {
                chain.push(format!("fps={fps}"));
            } else if (speed - 1.0).abs() > 1e-3 {
                chain.push(format!("setpts=(PTS-STARTPTS)/{speed:.4}"));
                chain.push(format!("fps={fps}"));
            } else {
                chain.push("setpts=PTS-STARTPTS".to_owned());
                chain.push(format!("fps={fps}"));
            }
            chain.push(format!(
                "scale={target_w}:{target_h}:force_original_aspect_ratio=decrease"
            ));

            if clip.brightness.abs() > 1e-3
                || (clip.contrast - 1.0).abs() > 1e-3
                || (clip.saturation - 1.0).abs() > 1e-3
            {
                chain.push(format!(
                    "eq=brightness={:.3}:contrast={:.3}:saturation={:.3}",
                    clip.brightness.clamp(-0.6, 0.6),
                    clip.contrast.clamp(0.2, 2.5),
                    clip.saturation.clamp(0.0, 2.5),
                ));
            }
            if let Some(preset_f) = preset_filter_chain(&clip.filter_preset) {
                chain.push(preset_f.to_owned());
            }

            chain.push("format=rgba".to_owned());
            if clip.rotation.abs() > 0.05 {
                let rad = clip.rotation.to_radians();
                chain.push(format!(
                    "rotate={rad:.5}:c=none:ow=rotw({rad:.5}):oh=roth({rad:.5})"
                ));
            }
            let opacity = clip.opacity.clamp(0.0, 1.0);
            if opacity < 0.999 {
                chain.push(format!("colorchannelmixer=aa={opacity:.3}"));
            }
            if clip.fade_in_sec > 0.02 {
                chain.push(format!(
                    "fade=t=in:st=0:d={:.3}:alpha=1",
                    clip.fade_in_sec.min(clip_dur)
                ));
            }
            if clip.fade_out_sec > 0.02 {
                let st = (clip_dur - clip.fade_out_sec).max(0.0);
                chain.push(format!(
                    "fade=t=out:st={st:.3}:d={:.3}:alpha=1",
                    clip.fade_out_sec.min(clip_dur)
                ));
            }
            let start = clip.start_sec.max(0.0);
            let end = start + clip_dur;
            chain.push(format!("setpts=PTS+{start:.3}/TB"));

            let clip_lbl = format!("vc{i}");
            let next_lbl = format!("vm{i}");
            filter_parts.push(format!("[{src_idx}:v]{}[{clip_lbl}]", chain.join(",")));

            let offset_x = (clip.pos_x * f64::from(width)).round() as i64;
            let offset_y = (clip.pos_y * f64::from(height)).round() as i64;
            filter_parts.push(format!(
                "[{current_video}][{clip_lbl}]overlay=x=(W-w)/2+({offset_x}):y=(H-h)/2+({offset_y}):eof_action=pass:enable='between(t,{start:.3},{end:.3})'[{next_lbl}]"
            ));
            current_video = next_lbl;
        }

        for (i, (png_path, ov)) in overlays.iter().enumerate() {
            let src_idx = input_idx;
            input_idx += 1;
            let dur = ov.duration_sec.max(0.05);
            let start = ov.start_sec.max(0.0);
            let end = start + dur;

            args.extend([
                "-loop".into(),
                "1".into(),
                "-t".into(),
                format!("{dur:.3}"),
                "-i".into(),
                png_path.to_string_lossy().into_owned(),
            ]);

            let mut chain = vec![format!("fps={fps}"), "format=rgba".to_owned()];
            if ov.fade_in_sec > 0.02 {
                chain.push(format!(
                    "fade=t=in:st=0:d={:.3}:alpha=1",
                    ov.fade_in_sec.min(dur)
                ));
            }
            if ov.fade_out_sec > 0.02 {
                let st = (dur - ov.fade_out_sec).max(0.0);
                chain.push(format!(
                    "fade=t=out:st={st:.3}:d={:.3}:alpha=1",
                    ov.fade_out_sec.min(dur)
                ));
            }
            chain.push(format!("setpts=PTS+{start:.3}/TB"));

            let ov_lbl = format!("ov{i}");
            let next_lbl = format!("vo{i}");
            filter_parts.push(format!("[{src_idx}:v]{}[{ov_lbl}]", chain.join(",")));
            filter_parts.push(format!(
                "[{current_video}][{ov_lbl}]overlay=0:0:eof_action=pass:enable='between(t,{start:.3},{end:.3})'[{next_lbl}]"
            ));
            current_video = next_lbl;
        }

        if format == "gif" {
            filter_parts.push(format!(
                "[{current_video}]split[g0][g1];[g0]palettegen=stats_mode=diff[gp];[g1][gp]paletteuse=dither=bayer[vout]"
            ));
        } else {
            filter_parts.push(format!("[{current_video}]format=yuv420p[vout]"));
        }
    }

    let mut audio_labels: Vec<String> = Vec::new();
    if format != "gif" {
        for (i, aclip) in plan.audio_clips.iter().enumerate() {
            let src_idx = input_idx;
            input_idx += 1;
            let clip_dur = aclip.duration_sec.max(0.05);
            let speed = aclip.speed.clamp(0.25, 4.0);
            let src_dur = clip_dur * speed;

            args.extend([
                "-ss".into(),
                format!("{:.3}", aclip.trim_start_sec.max(0.0)),
                "-t".into(),
                format!("{src_dur:.3}"),
                "-i".into(),
                aclip.path.clone(),
            ]);

            let mut achain = vec!["asetpts=PTS-STARTPTS".to_owned()];
            let tempo = build_atempo_chain(speed);
            if !tempo.is_empty() {
                achain.push(tempo);
            }
            let vol = aclip.volume.clamp(0.0, 2.5);
            if (vol - 1.0).abs() > 1e-3 {
                achain.push(format!("volume={vol:.3}"));
            }
            if aclip.fade_in_sec > 0.02 {
                achain.push(format!(
                    "afade=t=in:st=0:d={:.3}",
                    aclip.fade_in_sec.min(clip_dur)
                ));
            }
            if aclip.fade_out_sec > 0.02 {
                let st = (clip_dur - aclip.fade_out_sec).max(0.0);
                achain.push(format!(
                    "afade=t=out:st={st:.3}:d={:.3}",
                    aclip.fade_out_sec.min(clip_dur)
                ));
            }
            let delay_ms = (aclip.start_sec.max(0.0) * 1000.0).round() as u64;
            if delay_ms > 0 {
                achain.push(format!("adelay={delay_ms}|{delay_ms}"));
            }
            let lbl = format!("ac{i}");
            filter_parts.push(format!("[{src_idx}:a]{}[{lbl}]", achain.join(",")));
            audio_labels.push(format!("[{lbl}]"));
        }

        if audio_labels.len() > 1 {
            filter_parts.push(format!(
                "{}amix=inputs={}:duration=longest:normalize=0:dropout_transition=0,alimiter=limit=0.98[aout]",
                audio_labels.join(""),
                audio_labels.len()
            ));
        } else if audio_labels.len() == 1 {
            filter_parts.push(format!("{}anull[aout]", audio_labels[0]));
        } else if audio_only {
            return Err(DesktopError::Plugin {
                code: "no_audio".into(),
                message: "当前时间轴没有可导出的音频内容".into(),
            });
        }
    }

    if !filter_parts.is_empty() {
        args.extend(["-filter_complex".into(), filter_parts.join(";")]);
    }

    if !audio_only {
        args.extend(["-map".into(), "[vout]".into()]);
    }
    if !audio_labels.is_empty() && format != "gif" {
        args.extend(["-map".into(), "[aout]".into()]);
    }

    match format.as_str() {
        "gif" => {
            args.extend(["-loop".into(), "0".into()]);
        }
        "mp3" => {
            args.extend([
                "-c:a".into(),
                "libmp3lame".into(),
                "-b:a".into(),
                "192k".into(),
                "-t".into(),
                format!("{total_dur:.3}"),
            ]);
        }
        "wav" => {
            args.extend([
                "-c:a".into(),
                "pcm_s16le".into(),
                "-t".into(),
                format!("{total_dur:.3}"),
            ]);
        }
        _ => {
            let bitrate = match (width >= 2560, plan.quality.as_str()) {
                (true, "high") => "24M",
                (true, _) => "14M",
                (false, "high") => "10M",
                (false, "fast") => "4M",
                (false, _) => "6M",
            };
            let crf = match plan.quality.as_str() {
                "high" => "18",
                "fast" => "26",
                _ => "22",
            };
            let preset = match plan.quality.as_str() {
                "high" => "medium",
                "fast" => "veryfast",
                _ => "fast",
            };

            if let Some(hw) = hw_encoder {
                args.extend(["-c:v".into(), hw.to_owned(), "-b:v".into(), bitrate.into()]);
            } else {
                args.extend([
                    "-c:v".into(),
                    "libx264".into(),
                    "-preset".into(),
                    preset.into(),
                    "-crf".into(),
                    crf.into(),
                ]);
            }

            if !audio_labels.is_empty() {
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "192k".into()]);
            }
            args.extend([
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-movflags".into(),
                "+faststart".into(),
                "-t".into(),
                format!("{total_dur:.3}"),
            ]);
        }
    }

    args.push(output_path.to_string_lossy().into_owned());
    Ok(args)
}

// Elapsed microsecond progress from ffmpeg is non-negative and bounded to media duration.
#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
async fn run_export_job(
    app: AppHandle,
    jobs: Arc<Mutex<HashMap<String, ActiveExportJob>>>,
    job_id: String,
    ffmpeg: PathBuf,
    args: Vec<String>,
    output_path: PathBuf,
    tmp_dir: PathBuf,
    total_dur: f64,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let out_str = output_path.to_string_lossy().into_owned();
    emit_export_progress(&app, &job_id, 0.0, 0.0, "", "running", &out_str, None);

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let mut child: Child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            emit_export_progress(
                &app,
                &job_id,
                0.0,
                0.0,
                "",
                "error",
                &out_str,
                Some(&format!("启动 ffmpeg 导出失败：{err}")),
            );
            jobs.lock().await.remove(&job_id);
            let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
            return;
        }
    };

    let stderr_handle = child.stderr.take().map(|mut err_pipe| {
        tokio::spawn(async move {
            let mut buf = String::new();
            let _ = err_pipe.read_to_string(&mut buf).await;
            buf
        })
    });

    let mut cancelled = false;
    if let Some(stdout) = child.stdout.take() {
        let mut lines = BufReader::new(stdout).lines();
        let mut latest_speed = String::new();
        loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    cancelled = true;
                    let _ = child.start_kill();
                    break;
                }
                next_line = lines.next_line() => {
                    match next_line {
                        Ok(Some(line)) => {
                            if let Some(sp) = line.strip_prefix("speed=") {
                                sp.trim().clone_into(&mut latest_speed);
                            } else if let Some(us_raw) = line.strip_prefix("out_time_us=")
                                && let Ok(us) = us_raw.trim().parse::<i64>()
                                && us >= 0
                            {
                                let sec = (us as f64) / 1_000_000.0;
                                let pct = ((sec / total_dur) * 100.0).clamp(0.0, 99.5);
                                emit_export_progress(
                                    &app,
                                    &job_id,
                                    pct,
                                    sec,
                                    &latest_speed,
                                    "running",
                                    &out_str,
                                    None,
                                );
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
            }
        }
    }

    let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let stderr_text = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };
    jobs.lock().await.remove(&job_id);
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;

    if cancelled {
        let _ = tokio::fs::remove_file(&output_path).await;
        emit_export_progress(&app, &job_id, 0.0, 0.0, "", "cancelled", &out_str, None);
        return;
    }

    match status {
        Ok(Ok(exit)) if exit.success() => {
            emit_export_progress(&app, &job_id, 100.0, total_dur, "", "done", &out_str, None);
        }
        Ok(Ok(exit)) => {
            let detail = stderr_text
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            let msg = if detail.is_empty() {
                format!("导出失败 ({exit})")
            } else {
                format!("导出失败：{detail}")
            };
            emit_export_progress(&app, &job_id, 0.0, 0.0, "", "error", &out_str, Some(&msg));
        }
        _ => {
            emit_export_progress(
                &app,
                &job_id,
                0.0,
                0.0,
                "",
                "error",
                &out_str,
                Some("等待 ffmpeg 导出结束超时"),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_export_progress(
    app: &AppHandle,
    job_id: &str,
    percent: f64,
    out_time_sec: f64,
    speed: &str,
    status: &str,
    output_path: &str,
    error: Option<&str>,
) {
    let _ = app.emit_to(
        "main",
        "desktop-event",
        json!({
            "_tag": "PluginEvent",
            "ipc": "desktop.video",
            "name": "progress",
            "data": {
                "jobId": job_id,
                "percent": percent,
                "outTimeSec": out_time_sec,
                "speed": speed,
                "status": status,
                "outputPath": output_path,
                "error": error,
            },
        }),
    );
}

/* =========================== HTTP 206 Byte-Range Media Server =========================== */

async fn serve_media_range(
    State(state): State<MediaServerState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<MediaTokenQuery>,
    headers: HeaderMap,
) -> Response {
    if query.token.as_deref() != Some(state.token.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let path = {
        let Ok(guard) = state.files.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        guard.get(&id).cloned()
    };
    let Some(path) = path else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let total_len = meta.len();
    let mime = media_mime_type(&path);

    let parsed_range = headers
        .get(RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| parse_http_range(s, total_len));

    let (status, start, end) = match parsed_range {
        Some(Ok((s, e))) => (StatusCode::PARTIAL_CONTENT, s, e),
        Some(Err(())) => {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                resp.headers_mut().insert(CONTENT_RANGE, v);
            }
            return resp;
        }
        None => (StatusCode::OK, 0, total_len.saturating_sub(1)),
    };

    if total_len > 0 && file.seek(SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let content_len = if total_len == 0 {
        0
    } else {
        end.saturating_sub(start).saturating_add(1)
    };

    let body_stream = stream::unfold((file, content_len), |(mut f, remaining)| async move {
        if remaining == 0 {
            return None;
        }
        let to_read =
            usize::try_from(remaining.min(RANGE_CHUNK_BYTES as u64)).unwrap_or(RANGE_CHUNK_BYTES);
        let mut buf = vec![0u8; to_read];
        match f.read(&mut buf).await {
            Ok(0) | Err(_) => None,
            Ok(n) => {
                buf.truncate(n);
                let next_rem = remaining.saturating_sub(n as u64);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (f, next_rem)))
            }
        }
    });

    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    h.insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600"),
    );
    if let Ok(v) = HeaderValue::from_str(&content_len.to_string()) {
        h.insert(CONTENT_LENGTH, v);
    }
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total_len}"))
    {
        h.insert(CONTENT_RANGE, v);
    }
    resp
}

fn parse_http_range(header: &str, total_len: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;
    if total_len == 0 {
        return Some(Err(()));
    }
    if start_s.is_empty() {
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return Some(Err(()));
        }
        let start = total_len.saturating_sub(suffix);
        return Some(Ok((start, total_len - 1)));
    }
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= total_len {
        return Some(Err(()));
    }
    let end = if end_s.trim().is_empty() {
        total_len - 1
    } else {
        let parsed_end: u64 = end_s.trim().parse().ok()?;
        parsed_end.min(total_len - 1)
    };
    if end < start {
        return Some(Err(()));
    }
    Some(Ok((start, end)))
}

fn media_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" | "aac" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    }
}

/* =========================== Project Files & Work Recordings =========================== */

async fn cmd_pick_save_path(app: &AppHandle, input: Value) -> DesktopResult<Value> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase")]
    struct Req {
        default_name: Option<String>,
        extension: Option<String>,
    }
    let req: Req = serde_json::from_value(input).unwrap_or_default();
    let ext = req
        .extension
        .as_deref()
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mp4".to_owned());
    let file_name = req
        .default_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("PiguCut_Export.{ext}"), str::to_owned);

    let exports_dir = default_exports_dir();
    let _ = tokio::fs::create_dir_all(&exports_dir).await;

    let (tx, rx) = oneshot::channel::<Option<PathBuf>>();
    app.dialog()
        .file()
        .set_directory(&exports_dir)
        .set_file_name(&file_name)
        .add_filter(ext.to_ascii_uppercase(), &[ext.as_str()])
        .save_file(move |picked| {
            let path = picked.and_then(|fp| fp.into_path().ok());
            let _ = tx.send(path);
        });

    let picked = rx.await.ok().flatten();
    Ok(json!({
        "path": picked.map(|p| p.to_string_lossy().into_owned()),
    }))
}

async fn cmd_save_project(input: Value) -> DesktopResult<Value> {
    #[derive(Deserialize)]
    struct Req {
        id: String,
        data: Value,
    }
    let req: Req = serde_json::from_value(input)?;
    let safe_id = sanitize_project_id(&req.id)?;
    let dir = default_projects_dir();
    tokio::fs::create_dir_all(&dir).await?;
    let path = dir.join(format!("{safe_id}.pigucut.json"));
    let encoded = serde_json::to_vec_pretty(&req.data)?;
    if encoded.len() > MAX_PROJECT_BYTES {
        return Err(DesktopError::Plugin {
            code: "project_too_large".into(),
            message: "工程文件超过 8 MB 限制".into(),
        });
    }
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, &encoded).await?;
    tokio::fs::rename(&tmp, &path).await?;
    Ok(json!({
        "id": safe_id,
        "path": path.to_string_lossy(),
        "savedAt": now_unix_ms(),
    }))
}

async fn cmd_load_project(input: Value) -> DesktopResult<Value> {
    #[derive(Deserialize)]
    struct Req {
        id: String,
    }
    let req: Req = serde_json::from_value(input)?;
    let safe_id = sanitize_project_id(&req.id)?;
    let path = default_projects_dir().join(format!("{safe_id}.pigucut.json"));
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "not_found".into(),
            message: "未找到该剪辑工程".into(),
        })?;
    let data: Value = serde_json::from_slice(&bytes)?;
    Ok(json!({
        "id": safe_id,
        "path": path.to_string_lossy(),
        "data": data,
    }))
}

async fn cmd_list_projects() -> DesktopResult<Value> {
    let dir = default_projects_dir();
    let list = tokio::task::spawn_blocking(move || {
        let mut items: Vec<Value> = Vec::new();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return items;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(id) = fname.strip_suffix(".pigucut.json") else {
                continue;
            };
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let Ok(val) = serde_json::from_slice::<Value>(&raw) else {
                continue;
            };
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("未命名工程")
                .to_owned();
            let updated_at = val
                .get("updatedAt")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| {
                    entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
                });
            let duration_sec = val
                .get("durationSec")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let width = val.get("width").and_then(Value::as_u64).unwrap_or(1920);
            let height = val.get("height").and_then(Value::as_u64).unwrap_or(1080);
            items.push(json!({
                "id": id,
                "name": name,
                "path": path.to_string_lossy(),
                "updatedAt": updated_at,
                "durationSec": duration_sec,
                "width": width,
                "height": height,
            }));
        }
        items.sort_by(|a, b| {
            let ta = a.get("updatedAt").and_then(Value::as_u64).unwrap_or(0);
            let tb = b.get("updatedAt").and_then(Value::as_u64).unwrap_or(0);
            tb.cmp(&ta)
        });
        items
    })
    .await
    .unwrap_or_default();
    Ok(json!({ "projects": list }))
}

async fn cmd_delete_project(input: Value) -> DesktopResult<Value> {
    #[derive(Deserialize)]
    struct Req {
        id: String,
    }
    let req: Req = serde_json::from_value(input)?;
    let safe_id = sanitize_project_id(&req.id)?;
    let path = default_projects_dir().join(format!("{safe_id}.pigucut.json"));
    let deleted = tokio::fs::remove_file(&path).await.is_ok();
    Ok(json!({ "deleted": deleted }))
}

async fn cmd_list_work_recordings() -> DesktopResult<Value> {
    let dir = user_home_dir().join("PiguMeet").join("Recordings");
    let items = tokio::task::spawn_blocking(move || {
        let mut results: Vec<Value> = Vec::new();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return results;
        };
        for entry in entries.flatten() {
            let bundle_dir = entry.path();
            if !bundle_dir.is_dir() {
                continue;
            }
            let bundle_name = entry.file_name().to_string_lossy().into_owned();
            for candidate in ["meeting.mp4", "meeting.webm", "audio.webm"] {
                let media_path = bundle_dir.join(candidate);
                if media_path.is_file() {
                    let modified = media_path
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
                    let size = media_path.metadata().map_or(0, |m| m.len());
                    results.push(json!({
                        "bundleId": bundle_name,
                        "fileName": candidate,
                        "path": media_path.to_string_lossy(),
                        "sizeBytes": size,
                        "updatedAt": modified,
                    }));
                    break;
                }
            }
        }
        results.sort_by(|a, b| {
            let ta = a.get("updatedAt").and_then(Value::as_u64).unwrap_or(0);
            let tb = b.get("updatedAt").and_then(Value::as_u64).unwrap_or(0);
            tb.cmp(&ta)
        });
        results
    })
    .await
    .unwrap_or_default();
    Ok(json!({ "recordings": items }))
}

/* =========================== Helpers & Pure Parsers =========================== */

struct ParsedMediaMeta {
    kind: &'static str,
    duration_sec: f64,
    width: u32,
    height: u32,
    fps: f64,
    has_video: bool,
    has_audio: bool,
    codec: String,
}

fn parse_ffprobe_metadata(raw: &Value, fallback_ext: &str) -> ParsedMediaMeta {
    let streams = raw
        .get("streams")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let video_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("video"));
    let audio_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("audio"));

    let has_video = video_stream.is_some();
    let has_audio = audio_stream.is_some();
    let kind = if has_video { "video" } else { "audio" };

    let duration_sec = raw
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            video_stream
                .or(audio_stream)
                .and_then(|s| s.get("duration"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0)
        .max(0.0);

    let width = video_stream
        .and_then(|s| s.get("width"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let height = video_stream
        .and_then(|s| s.get("height"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let fps = video_stream
        .and_then(|s| {
            s.get("avg_frame_rate")
                .or_else(|| s.get("r_frame_rate"))
                .and_then(Value::as_str)
        })
        .and_then(parse_fraction_fps)
        .unwrap_or(30.0);
    let codec = video_stream
        .or(audio_stream)
        .and_then(|s| s.get("codec_name"))
        .and_then(Value::as_str)
        .unwrap_or(fallback_ext)
        .to_owned();

    ParsedMediaMeta {
        kind,
        duration_sec,
        width,
        height,
        fps,
        has_video,
        has_audio,
        codec,
    }
}

fn parse_fraction_fps(raw: &str) -> Option<f64> {
    if let Some((num_s, den_s)) = raw.split_once('/') {
        let num: f64 = num_s.trim().parse().ok()?;
        let den: f64 = den_s.trim().parse().ok()?;
        if den > 0.0 && num > 0.0 {
            let val = num / den;
            if val.is_finite() && (1.0..=240.0).contains(&val) {
                return Some((val * 100.0).round() / 100.0);
            }
        }
        return None;
    }
    let val: f64 = raw.trim().parse().ok()?;
    (val.is_finite() && (1.0..=240.0).contains(&val)).then_some(val)
}

// Bucket indices and PCM sample counts are positive and bounded by ffmpeg pipe output.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn compute_pcm16_waveform(pcm_bytes: &[u8], buckets: usize) -> Vec<f32> {
    let sample_count = pcm_bytes.len() / 2;
    if sample_count == 0 || buckets == 0 {
        return vec![0.0; buckets];
    }
    let step = (sample_count as f64) / (buckets as f64);
    let mut peaks = Vec::with_capacity(buckets);
    let mut global_max = 0.0_f32;
    for b in 0..buckets {
        let start = ((b as f64) * step) as usize;
        let end = ((((b + 1) as f64) * step) as usize)
            .max(start + 1)
            .min(sample_count);
        let mut peak = 0.0_f32;
        for idx in start..end {
            let off = idx * 2;
            let sample = i16::from_le_bytes([pcm_bytes[off], pcm_bytes[off + 1]]);
            let mag = (f32::from(sample).abs()) / 32768.0;
            if mag > peak {
                peak = mag;
            }
        }
        if peak > global_max {
            global_max = peak;
        }
        peaks.push(peak);
    }
    if global_max > 0.01 {
        for p in &mut peaks {
            *p = ((*p / global_max) * 1000.0).round() / 1000.0;
        }
    }
    peaks
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct SilenceInterval {
    #[serde(rename = "startSec")]
    start: f64,
    #[serde(rename = "endSec")]
    end: f64,
    #[serde(rename = "durationSec")]
    duration: f64,
}

fn parse_silence_detect_output(stderr: &str) -> Vec<SilenceInterval> {
    let mut intervals = Vec::new();
    let mut pending_start: Option<f64> = None;
    for line in stderr.lines() {
        if let Some(pos) = line.find("silence_start:") {
            let rest = line[pos + "silence_start:".len()..].trim();
            if let Some(tok) = rest.split_whitespace().next()
                && let Ok(val) = tok.parse::<f64>()
            {
                pending_start = Some(val.max(0.0));
            }
        }
        if let Some(pos) = line.find("silence_end:") {
            let rest = line[pos + "silence_end:".len()..].trim();
            if let Some(tok) = rest.split_whitespace().next()
                && let Ok(end) = tok.parse::<f64>()
                && let Some(start) = pending_start.take()
                && end > start
            {
                intervals.push(SilenceInterval {
                    start: (start * 1000.0).round() / 1000.0,
                    end: (end * 1000.0).round() / 1000.0,
                    duration: ((end - start) * 1000.0).round() / 1000.0,
                });
            }
        }
    }
    intervals
}

async fn probe_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || image::image_dimensions(&p).ok())
        .await
        .ok()
        .flatten()
}

fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif")
}

fn sanitize_project_id(raw: &str) -> DesktopResult<String> {
    let clean = raw.trim();
    if clean.is_empty()
        || clean.len() > 96
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(DesktopError::Plugin {
            code: "invalid_project_id".into(),
            message: "无效的工程 ID".into(),
        });
    }
    Ok(clean.to_owned())
}

fn resolve_export_output_path(plan: &ExportPlan) -> PathBuf {
    if let Some(raw) = plan
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(raw);
    }
    let ext = match plan.format.to_ascii_lowercase().as_str() {
        "mov" => "mov",
        "gif" => "gif",
        "mp3" => "mp3",
        "wav" => "wav",
        _ => "mp4",
    };
    let stem: String = plan
        .project_name
        .as_deref()
        .unwrap_or("PiguCut")
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c > '\u{7f}' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let stem = if stem.is_empty() {
        "PiguCut".to_owned()
    } else {
        stem
    };
    let stamp = now_unix_ms() / 1000;
    default_exports_dir().join(format!("{stem}_{stamp}.{ext}"))
}

fn resolve_media_binary(name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(target_os = "windows") {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };

    for root in crate::plugins::default_plugin_roots() {
        let bundled = root.join("pigu-cut").join("bin").join(&exe_name);
        if bundled.is_file() {
            return Some(bundled);
        }
    }
    let managed = user_home_dir()
        .join(".config")
        .join("pigu")
        .join("bin")
        .join(&exe_name);
    if managed.is_file() {
        return Some(managed);
    }

    #[cfg(not(target_os = "windows"))]
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let candidate = Path::new(dir).join(&exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

async fn probe_ffmpeg_version(bin: &Path) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .ok()?
        .ok()?;
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()?
        .trim()
        .to_owned();
    (!line.is_empty()).then_some(line)
}

async fn detect_hw_encoder(bin: &Path) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(Duration::from_secs(3), cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    #[cfg(target_os = "macos")]
    {
        if text.contains("h264_videotoolbox") {
            return Some("h264_videotoolbox".to_owned());
        }
    }
    #[cfg(target_os = "windows")]
    {
        for cand in ["h264_nvenc", "h264_qsv", "h264_amf"] {
            if text.contains(cand) {
                return Some(cand.to_owned());
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if text.contains("h264_nvenc") {
            return Some("h264_nvenc".to_owned());
        }
    }
    let _ = text;
    None
}

fn user_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(std::env::temp_dir, PathBuf::from)
}

fn default_projects_dir() -> PathBuf {
    user_home_dir().join("PiguCut").join("Projects")
}

fn default_exports_dir() -> PathBuf {
    user_home_dir().join("PiguCut").join("Exports")
}

fn default_models_dir() -> PathBuf {
    user_home_dir().join("PiguCut").join("Models")
}

fn load_asr_config(storage: &DesktopStorage) -> AsrStoredConfig {
    storage
        .items(VIDEO_STORAGE_NAMESPACE)
        .ok()
        .and_then(|snap| snap.items.get(ASR_CONFIG_KEY).cloned())
        .and_then(|raw| serde_json::from_str::<AsrStoredConfig>(&raw).ok())
        .unwrap_or_default()
}

fn save_asr_config(storage: &DesktopStorage, cfg: &AsrStoredConfig) {
    if let Ok(encoded) = serde_json::to_string(cfg) {
        let mut insert = HashMap::new();
        insert.insert(ASR_CONFIG_KEY.to_owned(), encoded);
        let _ = storage.update(VIDEO_STORAGE_NAMESPACE, &insert, &[]);
    }
}

fn resolve_asr_models_dir(cfg: &AsrStoredConfig) -> PathBuf {
    cfg.models_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(default_models_dir, PathBuf::from)
}

fn resolve_whisper_binary(custom: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = custom.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
    }
    for name in ["whisper-cli", "whisper-cpp"] {
        if let Some(found) = resolve_media_binary(name) {
            return Some(found);
        }
    }
    None
}

/* =========================== On-Demand ASR Download & Transcription =========================== */

#[derive(Debug, Clone, PartialEq, Serialize)]
struct TranscriptSegment {
    #[serde(rename = "startSec")]
    start: f64,
    #[serde(rename = "endSec")]
    end: f64,
    text: String,
}

#[allow(clippy::cast_precision_loss)]
async fn run_asr_model_download(
    app: AppHandle,
    downloads: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
    model_id: String,
    file_name: String,
    target_path: PathBuf,
    approx_bytes: u64,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let urls = [
        format!("https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/{file_name}"),
        format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{file_name}"),
    ];
    let client = pigu_providers::proxy::build_proxy_aware_llm_client();
    let part_path = target_path.with_extension("bin.part");
    emit_asr_download_event(&app, &model_id, 0, approx_bytes, 0.0, "running", None);

    let mut last_err = String::from("下载失败");
    let mut succeeded = false;
    let mut cancelled = false;

    for url in &urls {
        let resp = tokio::select! {
            _ = &mut cancel_rx => {
                cancelled = true;
                break;
            }
            r = client.get(url).send() => r,
        };
        let Ok(resp) = resp else {
            last_err = format!("连接镜像失败：{url}");
            continue;
        };
        if !resp.status().is_success() {
            last_err = format!("镜像返回 HTTP {}", resp.status());
            continue;
        }
        let total = resp.content_length().unwrap_or(approx_bytes).max(1);
        let Ok(mut file) = tokio::fs::File::create(&part_path).await else {
            last_err = format!("无法写入模型目录：{}", part_path.display());
            break;
        };

        let mut stream = resp.bytes_stream();
        let mut downloaded: u64 = 0;
        let mut last_emit_bytes: u64 = 0;
        let mut failed_stream = false;

        loop {
            let chunk = tokio::select! {
                _ = &mut cancel_rx => {
                    cancelled = true;
                    break;
                }
                next = stream.next() => next,
            };
            match chunk {
                Some(Ok(bytes)) => {
                    if file.write_all(&bytes).await.is_err() {
                        "写入磁盘失败，请检查所选目录剩余空间".clone_into(&mut last_err);
                        failed_stream = true;
                        break;
                    }
                    downloaded = downloaded.saturating_add(bytes.len() as u64);
                    if downloaded.saturating_sub(last_emit_bytes) >= 512 * 1024 {
                        last_emit_bytes = downloaded;
                        let pct = ((downloaded as f64) / (total as f64) * 100.0).clamp(0.0, 99.5);
                        emit_asr_download_event(
                            &app, &model_id, downloaded, total, pct, "running", None,
                        );
                    }
                }
                Some(Err(e)) => {
                    last_err = format!("下载流中断：{e}");
                    failed_stream = true;
                    break;
                }
                None => break,
            }
        }

        if cancelled {
            break;
        }
        if !failed_stream && downloaded > 1_000_000 {
            let _ = file.flush().await;
            drop(file);
            if tokio::fs::rename(&part_path, &target_path).await.is_ok() {
                succeeded = true;
                emit_asr_download_event(
                    &app, &model_id, downloaded, downloaded, 100.0, "done", None,
                );
                break;
            }
            "保存模型文件失败".clone_into(&mut last_err);
        }
    }

    downloads.lock().await.remove(&model_id);
    if cancelled {
        let _ = tokio::fs::remove_file(&part_path).await;
        emit_asr_download_event(&app, &model_id, 0, approx_bytes, 0.0, "cancelled", None);
    } else if !succeeded {
        let _ = tokio::fs::remove_file(&part_path).await;
        emit_asr_download_event(
            &app,
            &model_id,
            0,
            approx_bytes,
            0.0,
            "error",
            Some(&last_err),
        );
    }
}

fn emit_asr_download_event(
    app: &AppHandle,
    model_id: &str,
    downloaded_bytes: u64,
    total_bytes: u64,
    percent: f64,
    status: &str,
    error: Option<&str>,
) {
    let _ = app.emit_to(
        "main",
        "desktop-event",
        json!({
            "_tag": "PluginEvent",
            "ipc": "desktop.video",
            "name": "asrDownload",
            "data": {
                "modelId": model_id,
                "downloadedBytes": downloaded_bytes,
                "totalBytes": total_bytes,
                "percent": percent,
                "status": status,
                "error": error,
            },
        }),
    );
}

async fn extract_asr_audio(
    ffmpeg: &Path,
    src_path: &Path,
    out_path: &Path,
    as_pcm_wav: bool,
    trim_start_sec: Option<f64>,
    duration_sec: Option<f64>,
) -> DesktopResult<()> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-y"]);
    if let Some(start) = trim_start_sec.filter(|v| *v > 0.01) {
        cmd.args(["-ss", &format!("{start:.3}")]);
    }
    if let Some(dur) = duration_sec.filter(|v| *v > 0.05) {
        cmd.args(["-t", &format!("{dur:.3}")]);
    }
    cmd.arg("-i")
        .arg(src_path)
        .args(["-vn", "-ac", "1", "-ar", "16000"]);
    if as_pcm_wav {
        cmd.args(["-c:a", "pcm_s16le"]);
    } else {
        cmd.args(["-c:a", "libmp3lame", "-b:a", "48k"]);
    }
    cmd.arg(out_path).stdin(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "audio_extract_timeout".into(),
            message: "提取音轨超时".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "audio_extract_failed".into(),
            message: format!("提取音轨失败：{e}"),
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DesktopError::Plugin {
            code: "audio_extract_failed".into(),
            message: format!("该文件可能不含音轨：{}", stderr.trim()),
        });
    }
    Ok(())
}

async fn transcribe_via_whisper_cli(
    whisper_bin: &Path,
    model_path: &Path,
    wav_path: &Path,
    tmp_dir: &Path,
    language: &str,
) -> DesktopResult<Vec<TranscriptSegment>> {
    let out_prefix = tmp_dir.join("captions");
    let mut cmd = Command::new(whisper_bin);
    cmd.arg("-m")
        .arg(model_path)
        .arg("-f")
        .arg(wav_path)
        .args(["-l", language, "-osrt", "-of"])
        .arg(&out_prefix)
        .args(["--max-len", "22", "--split-on-word"]);
    if language == "zh" {
        cmd.args(["--prompt", "以下是普通话的句子。"]);
    }
    cmd.stdin(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let out = tokio::time::timeout(Duration::from_secs(300), cmd.output())
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "asr_timeout".into(),
            message: "本地语音识别超时（5 分钟）".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "asr_failed".into(),
            message: format!("启动 whisper-cli 失败：{e}"),
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DesktopError::Plugin {
            code: "asr_failed".into(),
            message: format!("whisper-cli 识别失败：{}", stderr.trim()),
        });
    }
    let srt_path = tmp_dir.join("captions.srt");
    let srt_text =
        tokio::fs::read_to_string(&srt_path)
            .await
            .map_err(|_| DesktopError::Plugin {
                code: "asr_empty".into(),
                message: "未生成有效字幕结果".into(),
            })?;
    Ok(parse_srt_segments(&srt_text))
}

fn build_multipart_audio_body(
    boundary: &str,
    model: &str,
    language: &str,
    mp3_bytes: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(mp3_bytes.len() + 512);
    let mut push_field = |name: &str, val: &str| {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n").as_bytes(),
        );
    };
    push_field("model", model);
    push_field("response_format", "verbose_json");
    if language != "auto" && !language.is_empty() {
        push_field("language", language);
    }
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\n",
    );
    body.extend_from_slice(mp3_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

async fn transcribe_via_cloud_api(
    mp3_path: &Path,
    api_base: &str,
    api_key: &str,
    api_model: &str,
    language: &str,
) -> DesktopResult<Vec<TranscriptSegment>> {
    let bytes = tokio::fs::read(mp3_path).await?;
    let trimmed_base = api_base.trim().trim_end_matches('/');
    let url = if trimmed_base.ends_with("/audio/transcriptions") {
        trimmed_base.to_owned()
    } else if trimmed_base.ends_with("/v1") {
        format!("{trimmed_base}/audio/transcriptions")
    } else {
        format!("{trimmed_base}/v1/audio/transcriptions")
    };

    let boundary = format!("----PiguCutAsr{}", Uuid::new_v4().simple());
    let body_bytes = build_multipart_audio_body(&boundary, api_model, language, &bytes);

    let client = pigu_providers::proxy::build_proxy_aware_llm_client();
    let mut req = client
        .post(&url)
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body_bytes);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }
    let resp = tokio::time::timeout(Duration::from_secs(120), req.send())
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "asr_timeout".into(),
            message: "云端语音识别请求超时".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "asr_http".into(),
            message: format!("请求语音识别接口失败：{e}"),
        })?;
    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(DesktopError::Plugin {
            code: "asr_api_error".into(),
            message: format!(
                "接口返回 HTTP {code}：{}",
                body.chars().take(240).collect::<String>()
            ),
        });
    }
    let body = resp.text().await.map_err(|e| DesktopError::Plugin {
        code: "asr_read".into(),
        message: format!("读取识别结果失败：{e}"),
    })?;

    if let Ok(json_val) = serde_json::from_str::<Value>(&body) {
        let segs = parse_verbose_json_segments(&json_val);
        if !segs.is_empty() {
            return Ok(segs);
        }
    }
    let srt_segs = parse_srt_segments(&body);
    Ok(srt_segs)
}

fn parse_verbose_json_segments(val: &Value) -> Vec<TranscriptSegment> {
    if let Some(arr) = val.get("segments").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let start = item.get("start").and_then(Value::as_f64).unwrap_or(0.0);
            let end = item.get("end").and_then(Value::as_f64).unwrap_or(start);
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .map_or("", str::trim);
            if !text.is_empty() && end > start {
                out.push(TranscriptSegment {
                    start: (start * 1000.0).round() / 1000.0,
                    end: (end * 1000.0).round() / 1000.0,
                    text: text.to_owned(),
                });
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    let plain = val
        .get("text")
        .and_then(Value::as_str)
        .map_or("", str::trim);
    if plain.is_empty() {
        return Vec::new();
    }
    let dur = val
        .get("duration")
        .and_then(Value::as_f64)
        .unwrap_or(5.0)
        .max(1.0);
    vec![TranscriptSegment {
        start: 0.0,
        end: (dur * 1000.0).round() / 1000.0,
        text: plain.to_owned(),
    }]
}

fn parse_srt_timestamp_sec(raw: &str) -> Option<f64> {
    let clean = raw.trim().replace(',', ".");
    let parts: Vec<&str> = clean.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [hh, mm, ss] => (
            hh.parse::<f64>().ok()?,
            mm.parse::<f64>().ok()?,
            ss.parse::<f64>().ok()?,
        ),
        [mm, ss] => (0.0, mm.parse::<f64>().ok()?, ss.parse::<f64>().ok()?),
        _ => return None,
    };
    Some(((h * 3600.0 + m * 60.0 + s) * 1000.0).round() / 1000.0)
}

fn parse_srt_segments(raw: &str) -> Vec<TranscriptSegment> {
    let normalized = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut out = Vec::new();
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let Some(arrow_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((lhs, rhs)) = lines.get(arrow_idx).and_then(|l| l.split_once("-->")) else {
            continue;
        };
        let rhs_clean = rhs.split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (
            parse_srt_timestamp_sec(lhs),
            parse_srt_timestamp_sec(rhs_clean),
        ) else {
            continue;
        };
        if end <= start {
            continue;
        }
        let text = lines
            .get(arrow_idx + 1..)
            .unwrap_or_default()
            .join(" ")
            .trim()
            .to_owned();
        if !text.is_empty() {
            out.push(TranscriptSegment { start, end, text });
        }
    }
    out
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_byte_ranges_correctly() {
        assert_eq!(parse_http_range("bytes=0-99", 1000), Some(Ok((0, 99))));
        assert_eq!(parse_http_range("bytes=500-", 1000), Some(Ok((500, 999))));
        assert_eq!(parse_http_range("bytes=-200", 1000), Some(Ok((800, 999))));
        assert_eq!(parse_http_range("bytes=1000-1200", 1000), Some(Err(())));
        assert_eq!(parse_http_range("bytes=500-400", 1000), Some(Err(())));
    }

    #[test]
    fn parses_silence_detect_intervals_and_atempo_chain() {
        let stderr = "\
[silencedetect @ 0x1] silence_start: 1.2345
[silencedetect @ 0x1] silence_end: 2.5 | silence_duration: 1.2655
[silencedetect @ 0x1] silence_start: 10.0
[silencedetect @ 0x1] silence_end: 11.75 | silence_duration: 1.75
";
        let intervals = parse_silence_detect_output(stderr);
        assert_eq!(intervals.len(), 2);
        assert!((intervals[0].start - 1.235).abs() < 1e-3);
        assert!((intervals[0].end - 2.5).abs() < 1e-3);
        assert!((intervals[1].duration - 1.75).abs() < 1e-3);

        assert_eq!(build_atempo_chain(1.0), "");
        assert_eq!(build_atempo_chain(0.25), "atempo=0.5,atempo=0.5000");
        assert_eq!(build_atempo_chain(4.0), "atempo=2.0,atempo=2.0000");
    }

    #[test]
    fn computes_normalized_pcm_waveform_and_ffprobe_metadata() {
        let mut pcm = Vec::new();
        for sample in [0_i16, 16384, -32768, 8192] {
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        let peaks = compute_pcm16_waveform(&pcm, 2);
        assert_eq!(peaks.len(), 2);
        assert!((peaks[0] - 0.5).abs() < 0.01);
        assert!((peaks[1] - 1.0).abs() < 0.01);

        let probe = json!({
            "format": { "duration": "12.50" },
            "streams": [
                { "codec_type": "video", "width": 1920, "height": 1080, "avg_frame_rate": "30000/1001", "codec_name": "h264" },
                { "codec_type": "audio", "codec_name": "aac" }
            ]
        });
        let meta = parse_ffprobe_metadata(&probe, "mp4");
        assert_eq!(meta.kind, "video");
        assert_eq!(meta.width, 1920);
        assert_eq!(meta.height, 1080);
        assert!((meta.fps - 29.97).abs() < 0.05);
        assert!(meta.has_video && meta.has_audio);
    }

    #[test]
    fn parses_whisper_srt_and_verbose_json_segments() {
        let srt = "1\n00:00:01,200 --> 00:00:03,450\n大家好\n\n2\n00:00:03,600 --> 00:00:06,000\n今天来看 Pigu Cut";
        let segs = parse_srt_segments(srt);
        assert_eq!(segs.len(), 2);
        assert!((segs[0].start - 1.2).abs() < 1e-3);
        assert!((segs[0].end - 3.45).abs() < 1e-3);
        assert_eq!(segs[1].text, "今天来看 Pigu Cut");

        let vjson = json!({
            "segments": [
                { "start": 0.5, "end": 2.25, "text": " 第一句 " },
                { "start": 2.5, "end": 5.0, "text": "第二句" }
            ]
        });
        let parsed = parse_verbose_json_segments(&vjson);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].text, "第一句");
        assert!((parsed[1].end - 5.0).abs() < 1e-3);

        let body = build_multipart_audio_body("TESTBND", "whisper-1", "zh", b"ID3AUDIO");
        let as_str = String::from_utf8_lossy(&body);
        assert!(as_str.contains("--TESTBND\r\n"));
        assert!(as_str.contains("name=\"model\"\r\n\r\nwhisper-1\r\n"));
        assert!(as_str.contains("name=\"language\"\r\n\r\nzh\r\n"));
        assert!(as_str.contains("filename=\"audio.mp3\""));
        assert!(as_str.contains("ID3AUDIO"));
        assert!(as_str.ends_with("--TESTBND--\r\n"));
    }
}
