//! On-demand Text-to-Speech (TTS) engine for `desktop.video` (`Pigu Cut` subtitle dubbing).
//!
//! Supports three modes with zero pre-installed local models:
//! 1. **Edge Neural TTS (`mode: "edge"`)**: pure-Rust WebSocket client implementing the 2026
//!    `Sec-MS-GEC` v2 handshake with automatic proxy (`HTTP CONNECT`) and clock-skew retry.
//! 2. **Cloud OpenAI-Compatible TTS API (`mode: "api"`)**: posts to `/v1/audio/speech` (e.g.
//!    `SiliconFlow` `CosyVoice2`/`FishAudio`, `OpenAI` `gpt-4o-mini-tts`, or local GPT-SoVITS).
//! 3. **Local Offline TTS (`mode: "local"`)**: on-demand `sherpa-onnx-offline-tts` models stored
//!    in a user-configurable directory (`modelsDir`) so users never fill their system drive.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::{Mutex, oneshot};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use url::Url;
use uuid::Uuid;

use crate::error::{DesktopError, DesktopResult};
use crate::storage::DesktopStorage;

const TTS_STORAGE_NAMESPACE: &str = "pigu.video.v1";
const TTS_CONFIG_KEY: &str = "ttsConfig";

const EDGE_HOST: &str = "speech.platform.bing.com";
const EDGE_PORT: u16 = 443;
const EDGE_TRUSTED_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
const EDGE_CHROMIUM_MAJOR: &str = "143";
const EDGE_SEC_MS_GEC_VERSION: &str = "2-143.0.3650.75";
const WIN_EPOCH_SECS: f64 = 11_644_473_600.0;

static EDGE_CLOCK_SKEW_SECS: AtomicI64 = AtomicI64::new(0);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TtsStoredConfig {
    #[serde(default)]
    pub(crate) models_dir: Option<String>,
    #[serde(default)]
    pub(crate) custom_tts_bin: Option<String>,
}

pub(crate) struct EdgeVoiceSpec {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) locale: &'static str,
    pub(crate) gender: &'static str,
    pub(crate) style: &'static str,
}

pub(crate) const EDGE_VOICES: &[EdgeVoiceSpec] = &[
    EdgeVoiceSpec {
        id: "zh-CN-XiaoxiaoNeural",
        name: "晓晓",
        locale: "zh-CN",
        gender: "女",
        style: "温暖自然 · 通用推荐",
    },
    EdgeVoiceSpec {
        id: "zh-CN-YunxiNeural",
        name: "云希",
        locale: "zh-CN",
        gender: "男",
        style: "阳光清亮 · 短视频解说",
    },
    EdgeVoiceSpec {
        id: "zh-CN-YunjianNeural",
        name: "云健",
        locale: "zh-CN",
        gender: "男",
        style: "沉稳磁性 · 科普纪录",
    },
    EdgeVoiceSpec {
        id: "zh-CN-XiaoyiNeural",
        name: "晓伊",
        locale: "zh-CN",
        gender: "女",
        style: "活泼轻快 · 种草 Vlog",
    },
    EdgeVoiceSpec {
        id: "zh-CN-YunyangNeural",
        name: "云扬",
        locale: "zh-CN",
        gender: "男",
        style: "专业播音 · 新闻教程",
    },
    EdgeVoiceSpec {
        id: "zh-CN-liaoning-XiaobeiNeural",
        name: "晓北",
        locale: "zh-CN",
        gender: "女",
        style: "东北方言 · 幽默口播",
    },
    EdgeVoiceSpec {
        id: "zh-CN-shaanxi-XiaoniNeural",
        name: "晓妮",
        locale: "zh-CN",
        gender: "女",
        style: "陕西风味 · 特色旁白",
    },
    EdgeVoiceSpec {
        id: "zh-HK-HiuGaaiNeural",
        name: "晓佳",
        locale: "zh-HK",
        gender: "女",
        style: "粤语自然",
    },
    EdgeVoiceSpec {
        id: "zh-TW-HsiaoChenNeural",
        name: "晓臻",
        locale: "zh-TW",
        gender: "女",
        style: "台湾国语",
    },
    EdgeVoiceSpec {
        id: "en-US-EmmaMultilingualNeural",
        name: "Emma",
        locale: "en-US",
        gender: "女",
        style: "English / Multilingual",
    },
    EdgeVoiceSpec {
        id: "en-US-AndrewMultilingualNeural",
        name: "Andrew",
        locale: "en-US",
        gender: "男",
        style: "English / Multilingual",
    },
    EdgeVoiceSpec {
        id: "ja-JP-NanamiNeural",
        name: "Nanami",
        locale: "ja-JP",
        gender: "女",
        style: "日本語",
    },
];

pub(crate) struct LocalTtsModelSpec {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) dir_name: &'static str,
    pub(crate) archive_name: &'static str,
    pub(crate) size_label: &'static str,
    pub(crate) approx_bytes: u64,
    pub(crate) engine_kind: &'static str,
}

pub(crate) const LOCAL_TTS_MODELS: &[LocalTtsModelSpec] = &[
    LocalTtsModelSpec {
        id: "vits-melo-tts-zh_en",
        name: "MeloTTS 中英双语（轻量极速）",
        dir_name: "vits-melo-tts-zh_en",
        archive_name: "vits-melo-tts-zh_en.tar.bz2",
        size_label: "约 165 MB",
        approx_bytes: 165 * 1024 * 1024,
        engine_kind: "vits",
    },
    LocalTtsModelSpec {
        id: "kokoro-multi-lang-v1_1",
        name: "Kokoro v1.1 多音色（Apache 2.0 推荐）",
        dir_name: "kokoro-multi-lang-v1_1",
        archive_name: "kokoro-multi-lang-v1_1.tar.bz2",
        size_label: "约 350 MB",
        approx_bytes: 350 * 1024 * 1024,
        engine_kind: "kokoro",
    },
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SynthesizeSpeechReq {
    pub(crate) text: String,
    #[serde(default = "default_tts_mode")]
    pub(crate) mode: String,
    pub(crate) voice: Option<String>,
    pub(crate) rate: Option<f64>,
    pub(crate) pitch_hz: Option<i32>,
    pub(crate) model_id: Option<String>,
    pub(crate) speaker_id: Option<u32>,
    pub(crate) api_base_url: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) api_model: Option<String>,
    pub(crate) project_id: Option<String>,
    pub(crate) label: Option<String>,
}

fn default_tts_mode() -> String {
    "edge".to_owned()
}

pub(crate) fn load_tts_config(storage: &DesktopStorage) -> TtsStoredConfig {
    storage
        .items(TTS_STORAGE_NAMESPACE)
        .ok()
        .and_then(|snap| snap.items.get(TTS_CONFIG_KEY).cloned())
        .and_then(|raw| serde_json::from_str::<TtsStoredConfig>(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn save_tts_config(storage: &DesktopStorage, cfg: &TtsStoredConfig) {
    if let Ok(encoded) = serde_json::to_string(cfg) {
        let mut insert = HashMap::new();
        insert.insert(TTS_CONFIG_KEY.to_owned(), encoded);
        let _ = storage.update(TTS_STORAGE_NAMESPACE, &insert, &[]);
    }
}

pub(crate) fn default_tts_models_dir(home: &Path) -> PathBuf {
    home.join("PiguCut").join("TtsModels")
}

pub(crate) fn default_voiceovers_dir(home: &Path) -> PathBuf {
    home.join("PiguCut").join("Voiceovers")
}

pub(crate) fn resolve_tts_models_dir(cfg: &TtsStoredConfig, home: &Path) -> PathBuf {
    cfg.models_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| default_tts_models_dir(home), PathBuf::from)
}

pub(crate) fn resolve_local_tts_binary(
    custom: Option<&str>,
    resolver: impl Fn(&str) -> Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(raw) = custom.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
    }
    for name in ["sherpa-onnx-offline-tts", "sherpa-onnx-offline-tts.exe"] {
        if let Some(found) = resolver(name) {
            return Some(found);
        }
    }
    None
}

pub(crate) async fn build_tts_status(
    storage: &DesktopStorage,
    active_downloads: &Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
    home: &Path,
    resolver: impl Fn(&str) -> Option<PathBuf>,
) -> Value {
    let cfg = load_tts_config(storage);
    let models_dir = resolve_tts_models_dir(&cfg, home);
    let local_bin = resolve_local_tts_binary(cfg.custom_tts_bin.as_deref(), resolver);
    let downloading: Vec<String> = active_downloads.lock().await.keys().cloned().collect();

    let dir_clone = models_dir.clone();
    let models = tokio::task::spawn_blocking(move || {
        LOCAL_TTS_MODELS
            .iter()
            .map(|spec| {
                let entry_dir = dir_clone.join(spec.dir_name);
                let onnx_path = entry_dir.join("model.onnx");
                let installed = onnx_path.is_file();
                let actual_bytes = if installed {
                    dir_size_bytes(&entry_dir)
                } else {
                    0
                };
                json!({
                    "id": spec.id,
                    "name": spec.name,
                    "dirName": spec.dir_name,
                    "sizeLabel": spec.size_label,
                    "approxBytes": spec.approx_bytes,
                    "installed": installed,
                    "actualBytes": actual_bytes,
                    "dirPath": entry_dir.to_string_lossy(),
                })
            })
            .collect::<Vec<Value>>()
    })
    .await
    .unwrap_or_default();

    let edge_voices: Vec<Value> = EDGE_VOICES
        .iter()
        .map(|v| {
            json!({
                "id": v.id,
                "name": v.name,
                "locale": v.locale,
                "gender": v.gender,
                "style": v.style,
            })
        })
        .collect();

    json!({
        "localBinInstalled": local_bin.is_some(),
        "localBinPath": local_bin.map(|p| p.to_string_lossy().into_owned()),
        "customTtsBin": cfg.custom_tts_bin,
        "modelsDir": models_dir.to_string_lossy(),
        "downloadingModelIds": downloading,
        "models": models,
        "edgeVoices": edge_voices,
    })
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/* =========================== On-Demand Local TTS Model Download =========================== */

#[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
pub(crate) async fn run_tts_model_download(
    app: AppHandle,
    downloads: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
    model_id: String,
    archive_name: String,
    dir_name: String,
    models_dir: PathBuf,
    approx_bytes: u64,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let urls = [
        format!(
            "https://gh-proxy.com/https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/{archive_name}"
        ),
        format!(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/{archive_name}"
        ),
    ];
    let client = pigu_providers::proxy::build_proxy_aware_llm_client();
    let part_path = models_dir.join(format!("{archive_name}.part"));
    emit_tts_download_event(&app, &model_id, 0, approx_bytes, 0.0, "running", None);

    let mut last_err = String::from("下载语音模型失败");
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
            last_err = format!("无法写入目录：{}", part_path.display());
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
                        "写入磁盘失败，请检查目标磁盘剩余空间".clone_into(&mut last_err);
                        failed_stream = true;
                        break;
                    }
                    downloaded = downloaded.saturating_add(bytes.len() as u64);
                    if downloaded.saturating_sub(last_emit_bytes) >= 512 * 1024 {
                        last_emit_bytes = downloaded;
                        let pct = ((downloaded as f64) / (total as f64) * 95.0).clamp(0.0, 95.0);
                        emit_tts_download_event(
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
            emit_tts_download_event(&app, &model_id, downloaded, total, 97.0, "running", None);

            let mut tar_cmd = Command::new("tar");
            tar_cmd
                .args(["-xjf"])
                .arg(&part_path)
                .args(["-C"])
                .arg(&models_dir)
                .stdin(Stdio::null());
            #[cfg(target_os = "windows")]
            tar_cmd.creation_flags(0x0800_0000);

            match tokio::time::timeout(Duration::from_secs(180), tar_cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    let expected_onnx = models_dir.join(&dir_name).join("model.onnx");
                    if expected_onnx.is_file() {
                        succeeded = true;
                        emit_tts_download_event(
                            &app, &model_id, downloaded, downloaded, 100.0, "done", None,
                        );
                        break;
                    }
                    "模型解压后缺少 model.onnx".clone_into(&mut last_err);
                }
                Ok(Ok(out)) => {
                    let err_msg = String::from_utf8_lossy(&out.stderr);
                    last_err = format!("解压模型失败：{}", err_msg.trim());
                }
                _ => {
                    "解压模型超时或系统缺少 tar 命令".clone_into(&mut last_err);
                }
            }
        }
    }

    downloads.lock().await.remove(&model_id);
    let _ = tokio::fs::remove_file(&part_path).await;
    if cancelled {
        emit_tts_download_event(&app, &model_id, 0, approx_bytes, 0.0, "cancelled", None);
    } else if !succeeded {
        emit_tts_download_event(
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

fn emit_tts_download_event(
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
            "name": "ttsDownload",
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

/* =========================== Speech Synthesis Entrypoint =========================== */

pub(crate) async fn synthesize_to_file(
    req: &SynthesizeSpeechReq,
    storage: &DesktopStorage,
    home: &Path,
    resolver: impl Fn(&str) -> Option<PathBuf>,
) -> DesktopResult<PathBuf> {
    let text = clean_tts_text(&req.text);
    if text.is_empty() {
        return Err(DesktopError::Plugin {
            code: "empty_text".into(),
            message: "待配音的字幕内容为空".into(),
        });
    }

    let proj_seg = sanitize_segment(req.project_id.as_deref().unwrap_or("draft"));
    let label_seg = sanitize_segment(req.label.as_deref().unwrap_or("voice"));
    let out_dir = default_voiceovers_dir(home).join(proj_seg);
    tokio::fs::create_dir_all(&out_dir).await?;
    let unique: String = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(8)
        .collect();
    let rate = req.rate.unwrap_or(1.0).clamp(0.5, 2.0);
    let pitch_hz = req.pitch_hz.unwrap_or(0).clamp(-30, 30);

    match req.mode.trim().to_ascii_lowercase().as_str() {
        "api" => {
            let api_base = req
                .api_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| DesktopError::Plugin {
                    code: "missing_api_url".into(),
                    message: "请填写语音合成 API 地址（如 https://api.siliconflow.cn/v1）".into(),
                })?;
            let api_key = req.api_key.as_deref().map_or("", str::trim);
            let api_model = req
                .api_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("tts-1");
            let voice = req
                .voice
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("alloy");
            let out_path = out_dir.join(format!("{label_seg}_{unique}.mp3"));
            synthesize_via_cloud_api(&text, api_base, api_key, api_model, voice, rate, &out_path)
                .await?;
            Ok(out_path)
        }
        "local" => {
            let cfg = load_tts_config(storage);
            let tts_bin = resolve_local_tts_binary(cfg.custom_tts_bin.as_deref(), resolver)
                .ok_or_else(|| DesktopError::Plugin {
                    code: "tts_bin_missing".into(),
                    message: "本机尚未安装 sherpa-onnx-offline-tts（可先使用「免装神经配音」或「云端 API」，或在设置中指定本地引擎路径）".into(),
                })?;
            let model_id = req.model_id.as_deref().unwrap_or("vits-melo-tts-zh_en");
            let spec = LOCAL_TTS_MODELS
                .iter()
                .find(|m| m.id == model_id)
                .ok_or_else(|| DesktopError::Plugin {
                    code: "unknown_model".into(),
                    message: format!("未知本地语音模型：{model_id}"),
                })?;
            let model_dir = resolve_tts_models_dir(&cfg, home).join(spec.dir_name);
            if !model_dir.join("model.onnx").is_file() {
                return Err(DesktopError::Plugin {
                    code: "model_missing".into(),
                    message: format!("模型 {} 尚未下载，请先点击「下载」", spec.name),
                });
            }
            let out_path = out_dir.join(format!("{label_seg}_{unique}.wav"));
            synthesize_via_sherpa_onnx(
                &tts_bin,
                spec,
                &model_dir,
                &text,
                req.speaker_id.unwrap_or(0),
                rate,
                &out_path,
            )
            .await?;
            Ok(out_path)
        }
        _ => {
            let voice = req
                .voice
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("zh-CN-XiaoxiaoNeural");
            let out_path = out_dir.join(format!("{label_seg}_{unique}.mp3"));
            let mp3 = synthesize_via_edge_ws(&text, voice, rate, pitch_hz).await?;
            tokio::fs::write(&out_path, &mp3).await?;
            Ok(out_path)
        }
    }
}

fn sanitize_segment(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(36)
        .collect();
    if cleaned.is_empty() {
        "voice".to_owned()
    } else {
        cleaned
    }
}

fn clean_tts_text(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            let code = c as u32;
            if (code <= 0x08) || (0x0B..=0x0C).contains(&code) || (0x0E..=0x1F).contains(&code) {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/* =========================== Mode 2: Cloud OpenAI-Compatible TTS API =========================== */

async fn synthesize_via_cloud_api(
    text: &str,
    api_base: &str,
    api_key: &str,
    api_model: &str,
    voice: &str,
    rate: f64,
    out_path: &Path,
) -> DesktopResult<()> {
    let trimmed = api_base.trim().trim_end_matches('/');
    let url = if trimmed.ends_with("/audio/speech") {
        trimmed.to_owned()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/audio/speech")
    } else {
        format!("{trimmed}/v1/audio/speech")
    };

    let client = pigu_providers::proxy::build_proxy_aware_llm_client();
    let payload = json!({
        "model": api_model,
        "input": text,
        "voice": voice,
        "speed": (rate * 100.0).round() / 100.0,
        "response_format": "mp3",
    });

    let mut req = client.post(&url).json(&payload);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }

    let resp = tokio::time::timeout(Duration::from_secs(60), req.send())
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "tts_timeout".into(),
            message: "云端语音合成超时".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "tts_http".into(),
            message: format!("请求语音合成接口失败：{e}"),
        })?;

    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(DesktopError::Plugin {
            code: "tts_api_error".into(),
            message: format!(
                "接口返回 HTTP {code}：{}",
                body.chars().take(240).collect::<String>()
            ),
        });
    }

    let bytes = resp.bytes().await.map_err(|e| DesktopError::Plugin {
        code: "tts_read".into(),
        message: format!("读取语音数据失败：{e}"),
    })?;
    if bytes.is_empty() {
        return Err(DesktopError::Plugin {
            code: "tts_empty".into(),
            message: "接口返回了空音频数据".into(),
        });
    }
    tokio::fs::write(out_path, &bytes).await?;
    Ok(())
}

/* =========================== Mode 3: Local Offline Sherpa-ONNX TTS =========================== */

async fn synthesize_via_sherpa_onnx(
    bin: &Path,
    spec: &LocalTtsModelSpec,
    model_dir: &Path,
    text: &str,
    speaker_id: u32,
    rate: f64,
    out_path: &Path,
) -> DesktopResult<()> {
    let length_scale = (1.0 / rate.clamp(0.5, 2.0)).clamp(0.4, 2.2);
    let mut cmd = Command::new(bin);

    if spec.engine_kind == "kokoro" {
        cmd.arg(format!(
            "--kokoro-model={}",
            model_dir.join("model.onnx").display()
        ))
        .arg(format!(
            "--kokoro-voices={}",
            model_dir.join("voices.bin").display()
        ))
        .arg(format!(
            "--kokoro-tokens={}",
            model_dir.join("tokens.txt").display()
        ))
        .arg(format!("--kokoro-length-scale={length_scale:.3}"));

        let data_dir = model_dir.join("espeak-ng-data");
        if data_dir.is_dir() {
            cmd.arg(format!("--kokoro-data-dir={}", data_dir.display()));
        }
        let dict_dir = model_dir.join("dict");
        if dict_dir.is_dir() {
            cmd.arg(format!("--kokoro-dict-dir={}", dict_dir.display()));
        }
        let mut lexicons = Vec::new();
        for name in ["lexicon-us-en.txt", "lexicon-zh.txt"] {
            let p = model_dir.join(name);
            if p.is_file() {
                lexicons.push(p.to_string_lossy().into_owned());
            }
        }
        if !lexicons.is_empty() {
            cmd.arg(format!("--kokoro-lexicon={}", lexicons.join(",")));
        }
    } else {
        cmd.arg(format!(
            "--vits-model={}",
            model_dir.join("model.onnx").display()
        ))
        .arg(format!(
            "--vits-tokens={}",
            model_dir.join("tokens.txt").display()
        ))
        .arg(format!("--vits-length-scale={length_scale:.3}"));

        let lex = model_dir.join("lexicon.txt");
        if lex.is_file() {
            cmd.arg(format!("--vits-lexicon={}", lex.display()));
        }
        let dict_dir = model_dir.join("dict");
        if dict_dir.is_dir() {
            cmd.arg(format!("--vits-dict-dir={}", dict_dir.display()));
        }
    }

    let mut fsts = Vec::new();
    for fst_name in [
        "phone.fst",
        "date.fst",
        "number.fst",
        "phone-zh.fst",
        "date-zh.fst",
        "number-zh.fst",
    ] {
        let p = model_dir.join(fst_name);
        if p.is_file() {
            fsts.push(p.to_string_lossy().into_owned());
        }
    }
    if !fsts.is_empty() {
        cmd.arg(format!("--tts-rule-fsts={}", fsts.join(",")));
    }

    cmd.arg(format!("--sid={speaker_id}"))
        .arg(format!("--output-filename={}", out_path.display()))
        .arg(text)
        .stdin(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let out = tokio::time::timeout(Duration::from_secs(90), cmd.output())
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "tts_timeout".into(),
            message: "本地语音合成超时".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "tts_exec".into(),
            message: format!("启动本地语音引擎失败：{e}"),
        })?;
    if !out.status.success() || !out_path.is_file() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DesktopError::Plugin {
            code: "tts_local_failed".into(),
            message: format!("本地语音合成失败：{}", stderr.trim()),
        });
    }
    Ok(())
}

/* =========================== Mode 1: Pure-Rust Edge Neural TTS v2 =========================== */

#[allow(clippy::cast_possible_truncation)]
fn format_edge_rate(rate: f64) -> String {
    let pct = ((rate.clamp(0.5, 2.0) - 1.0) * 100.0).round() as i32;
    if pct >= 0 {
        format!("+{pct}%")
    } else {
        format!("{pct}%")
    }
}

fn format_edge_pitch(pitch_hz: i32) -> String {
    let clamped = pitch_hz.clamp(-30, 30);
    if clamped >= 0 {
        format!("+{clamped}Hz")
    } else {
        format!("{clamped}Hz")
    }
}

async fn synthesize_via_edge_ws(
    text: &str,
    voice: &str,
    rate: f64,
    pitch_hz: i32,
) -> DesktopResult<Vec<u8>> {
    for attempt in 0..2 {
        match run_edge_ws_once(text, voice, rate, pitch_hz).await {
            Ok(audio) => return Ok(audio),
            Err(EdgeWsErr::ClockSkewAdjusted) if attempt == 0 => {}
            Err(EdgeWsErr::Fatal(e)) => return Err(e),
            Err(EdgeWsErr::ClockSkewAdjusted) => {
                return Err(DesktopError::Plugin {
                    code: "edge_tts_auth".into(),
                    message: "免装神经配音鉴权失败（HTTP 403），请检查系统时间是否准确，或切换「云端 API / 本地离线」模式".into(),
                });
            }
        }
    }
    Err(DesktopError::Plugin {
        code: "edge_tts_failed".into(),
        message: "免装神经配音连接失败".into(),
    })
}

enum EdgeWsErr {
    ClockSkewAdjusted,
    Fatal(DesktopError),
}

async fn run_edge_ws_once(
    text: &str,
    voice: &str,
    rate: f64,
    pitch_hz: i32,
) -> Result<Vec<u8>, EdgeWsErr> {
    let now_unix = current_unix_secs_with_skew();
    let gec = generate_sec_ms_gec_v2(now_unix);
    let conn_id = Uuid::new_v4().simple().to_string();
    let wss_url = format!(
        "wss://{EDGE_HOST}/consumer/speech/synthesize/readaloud/edge/v1?TrustedClientToken={EDGE_TRUSTED_TOKEN}&ConnectionId={conn_id}&Sec-MS-GEC={gec}&Sec-MS-GEC-Version={EDGE_SEC_MS_GEC_VERSION}"
    );

    let mut req = wss_url.into_client_request().map_err(|e| {
        EdgeWsErr::Fatal(DesktopError::Plugin {
            code: "edge_ws_req".into(),
            message: format!("构建语音连接请求失败：{e}"),
        })
    })?;
    let headers = req.headers_mut();
    let ua = format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{EDGE_CHROMIUM_MAJOR}.0.0.0 Safari/537.36 Edg/{EDGE_CHROMIUM_MAJOR}.0.0.0"
    );
    let muid = generate_random_muid();
    let pairs: &[(&str, &str)] = &[
        ("Pragma", "no-cache"),
        ("Cache-Control", "no-cache"),
        (
            "Origin",
            "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold",
        ),
        ("User-Agent", &ua),
        ("Accept-Language", "zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7"),
        ("Cookie", &format!("muid={muid};")),
    ];
    for (k, v) in pairs {
        if let (Ok(name), Ok(val)) = (
            tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }

    let tls_stream = connect_edge_tls().await.map_err(EdgeWsErr::Fatal)?;
    let ws_res = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::client_async_with_config(
            req,
            tls_stream,
            Some(WebSocketConfig::default()),
        ),
    )
    .await
    .map_err(|_| {
        EdgeWsErr::Fatal(DesktopError::Plugin {
            code: "edge_ws_timeout".into(),
            message: "连接微软神经语音服务超时，可开启 Pigu Clash 或切换云端/本地模式".into(),
        })
    })?;

    let (mut ws, _) = match ws_res {
        Ok(ok) => ok,
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
            if resp.status().as_u16() == 403
                && let Some(date_val) = resp.headers().get("date").and_then(|v| v.to_str().ok())
                && let Some(server_ts) = parse_http_date_unix(date_val)
            {
                let local_ts = raw_unix_secs();
                EDGE_CLOCK_SKEW_SECS.store(server_ts.saturating_sub(local_ts), Ordering::Relaxed);
                return Err(EdgeWsErr::ClockSkewAdjusted);
            }
            return Err(EdgeWsErr::Fatal(DesktopError::Plugin {
                code: "edge_ws_http".into(),
                message: format!(
                    "免装神经配音握手失败（HTTP {}），请稍后重试或切换云端/本地模式",
                    resp.status()
                ),
            }));
        }
        Err(err) => {
            return Err(EdgeWsErr::Fatal(DesktopError::Plugin {
                code: "edge_ws_connect".into(),
                message: format!("连接神经语音服务失败：{err}"),
            }));
        }
    };

    let ts = js_utc_timestamp();
    let cfg_msg = format!(
        "X-Timestamp:{ts}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n{{\"context\":{{\"synthesis\":{{\"audio\":{{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"false\",\"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"audio-24khz-48kbitrate-mono-mp3\"}}}}}}}}\r\n"
    );
    ws.send(TungMessage::Text(cfg_msg.into()))
        .await
        .map_err(|e| {
            EdgeWsErr::Fatal(DesktopError::Plugin {
                code: "edge_ws_send".into(),
                message: format!("发送语音配置失败：{e}"),
            })
        })?;

    let req_id = Uuid::new_v4().simple().to_string();
    let rate_str = format_edge_rate(rate);
    let pitch_str = format_edge_pitch(pitch_hz);
    let escaped = escape_xml(text);
    let ssml = format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='zh-CN'><voice name='{voice}'><prosody pitch='{pitch_str}' rate='{rate_str}' volume='+0%'>{escaped}</prosody></voice></speak>"
    );
    let ssml_msg = format!(
        "X-RequestId:{req_id}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{ts}Z\r\nPath:ssml\r\n\r\n{ssml}"
    );
    ws.send(TungMessage::Text(ssml_msg.into()))
        .await
        .map_err(|e| {
            EdgeWsErr::Fatal(DesktopError::Plugin {
                code: "edge_ws_send".into(),
                message: format!("发送朗读文本失败：{e}"),
            })
        })?;

    let mut mp3_bytes: Vec<u8> = Vec::with_capacity(32 * 1024);
    let read_result = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(frame) = ws.next().await {
            match frame {
                Ok(TungMessage::Binary(bin)) => {
                    if let Some((hdr_bytes, payload)) = parse_edge_binary_frame(&bin)
                        && hdr_bytes.windows(10).any(|w| w == b"Path:audio")
                        && !payload.is_empty()
                    {
                        mp3_bytes.extend_from_slice(payload);
                    }
                }
                Ok(TungMessage::Text(ctrl_msg)) => {
                    if ctrl_msg.contains("Path:turn.end") {
                        break;
                    }
                }
                Ok(TungMessage::Close(_)) => break,
                Ok(TungMessage::Ping(p)) => {
                    let _ = ws.send(TungMessage::Pong(p)).await;
                }
                Ok(_) => {}
                Err(err) => {
                    return Err(DesktopError::Plugin {
                        code: "edge_ws_read".into(),
                        message: format!("接收语音流中断：{err}"),
                    });
                }
            }
        }
        Ok(())
    })
    .await;

    let _ = ws.close(None).await;
    match read_result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(EdgeWsErr::Fatal(e)),
        Err(_) => {
            return Err(EdgeWsErr::Fatal(DesktopError::Plugin {
                code: "edge_ws_timeout".into(),
                message: "等待语音生成超时".into(),
            }));
        }
    }

    if mp3_bytes.is_empty() {
        return Err(EdgeWsErr::Fatal(DesktopError::Plugin {
            code: "edge_tts_empty".into(),
            message: "未收到有效人声音频，请检查字幕文本是否包含可朗读内容".into(),
        }));
    }
    Ok(mp3_bytes)
}

fn parse_edge_binary_frame(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let len_hi = *data.first()?;
    let len_lo = *data.get(1)?;
    let hdr_len = usize::from(u16::from_be_bytes([len_hi, len_lo]));
    let payload_start = 2_usize.checked_add(hdr_len)?;
    if payload_start > data.len() {
        return None;
    }
    Some((data.get(2..payload_start)?, data.get(payload_start..)?))
}

async fn connect_edge_tls() -> DesktopResult<tokio_rustls::client::TlsStream<TcpStream>> {
    let tcp = if let Some(proxy_url) = pigu_providers::proxy::detect_system_http_proxy()
        && let Ok(parsed) = Url::parse(&proxy_url)
        && let Some(proxy_host) = parsed.host_str()
    {
        let proxy_port = parsed.port_or_known_default().unwrap_or(7890);
        match dial_http_connect_tunnel(proxy_host, proxy_port, EDGE_HOST, EDGE_PORT).await {
            Ok(s) => s,
            Err(_) => dial_direct_edge_tcp().await?,
        }
    } else {
        dial_direct_edge_tcp().await?
    };

    let connector = build_rustls_connector()?;
    let server_name =
        ServerName::try_from(EDGE_HOST.to_owned()).map_err(|_| DesktopError::Plugin {
            code: "edge_tls_host".into(),
            message: "无效的语音服务域名".into(),
        })?;
    tokio::time::timeout(Duration::from_secs(15), connector.connect(server_name, tcp))
        .await
        .map_err(|_| DesktopError::Plugin {
            code: "edge_tls_timeout".into(),
            message: "语音服务 TLS 握手超时".into(),
        })?
        .map_err(|e| DesktopError::Plugin {
            code: "edge_tls_failed".into(),
            message: format!("语音服务 TLS 握手失败：{e}"),
        })
}

async fn dial_direct_edge_tcp() -> DesktopResult<TcpStream> {
    let stream = tokio::time::timeout(
        Duration::from_secs(15),
        TcpStream::connect((EDGE_HOST, EDGE_PORT)),
    )
    .await
    .map_err(|_| DesktopError::Plugin {
        code: "edge_connect_timeout".into(),
        message: "连接神经语音服务器超时".into(),
    })?
    .map_err(|e| DesktopError::Plugin {
        code: "edge_connect_failed".into(),
        message: format!("无法连接神经语音服务器：{e}"),
    })?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

async fn dial_http_connect_tunnel(
    proxy_host: &str,
    proxy_port: u16,
    target_host: &str,
    target_port: u16,
) -> DesktopResult<TcpStream> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(10),
        TcpStream::connect((proxy_host, proxy_port)),
    )
    .await
    .map_err(|_| DesktopError::Plugin {
        code: "proxy_timeout".into(),
        message: "连接代理服务器超时".into(),
    })?
    .map_err(|e| DesktopError::Plugin {
        code: "proxy_connect".into(),
        message: format!("无法连接代理服务器：{e}"),
    })?;
    let _ = stream.set_nodelay(true);

    let req = format!(
        "CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;

    let mut buf = Vec::with_capacity(512);
    let mut b = [0u8; 1];
    while buf.len() < 4096 {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut b))
            .await
            .map_err(|_| DesktopError::Plugin {
                code: "proxy_timeout".into(),
                message: "代理握手超时".into(),
            })??;
        if n == 0 {
            return Err(DesktopError::Plugin {
                code: "proxy_eof".into(),
                message: "代理提前断开连接".into(),
            });
        }
        buf.push(b[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf);
    if !head.lines().next().unwrap_or("").contains(" 200") {
        return Err(DesktopError::Plugin {
            code: "proxy_rejected".into(),
            message: "代理拒绝隧道连接".into(),
        });
    }
    Ok(stream)
}

fn build_rustls_connector() -> DesktopResult<TlsConnector> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| DesktopError::Plugin {
            code: "tls_init".into(),
            message: format!("初始化 TLS 客户端失败：{e}"),
        })?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/* =========================== Edge Sec-MS-GEC v2 DRM Token =========================== */

const SHA256_INITIAL: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const SHA256_STATE: [u32; 8] = [
    0xFD9F_BEA2,
    0x9124_3CE7,
    0xBE49_9094,
    0xCD2E_1E0A,
    0x6C00_6F49,
    0x04BD_35AB,
    0xFEB0_A7E4,
    0x03EF_FBD2,
];

const SHA256_SCHEDULE: [u32; 14] = [
    0xEB24_BF9E,
    0x1558_691F,
    0xA0C0_9EE2,
    0x0CFA_32BA,
    0xA622_EE8C,
    0xD1DD_9491,
    0xC0DD_25A0,
    0xF9E7_0AB6,
    0xF0C3_1573,
    0x7058_CE4E,
    0x7188_E606,
    0x00E5_AB33,
    0xD258_B060,
    0x7276_6564,
];

const SHA256_ROUND_CONSTANTS: [u32; 64] = [
    0x428A_2F98,
    0x7137_4491,
    0xB5C0_FBCF,
    0xE9B5_DBA5,
    0x3956_C25B,
    0x59F1_11F1,
    0x923F_82A4,
    0xAB1C_5ED5,
    0xD807_AA98,
    0x1283_5B01,
    0x2431_85BE,
    0x550C_7DC3,
    0x72BE_5D74,
    0x80DE_B1FE,
    0x9BDC_06A7,
    0xC19B_F174,
    0xE49B_69C1,
    0xEFBE_4786,
    0x0FC1_9DC6,
    0x240C_A1CC,
    0x2DE9_2C6F,
    0x4A74_84AA,
    0x5CB0_A9DC,
    0x76F9_88DA,
    0x983E_5152,
    0xA831_C66D,
    0xB003_27C8,
    0xBF59_7FC7,
    0xC6E0_0BF3,
    0xD5A7_9147,
    0x06CA_6351,
    0x1429_2967,
    0x27B7_0A85,
    0x2E1B_2138,
    0x4D2C_6DFC,
    0x5338_0D13,
    0x650A_7354,
    0x766A_0ABB,
    0x81C2_C92E,
    0x9272_2C85,
    0xA2BF_E8A1,
    0xA81A_664B,
    0xC24B_8B70,
    0xC76C_51A3,
    0xD192_E819,
    0xD699_0624,
    0xF40E_3585,
    0x106A_A070,
    0x19A4_C116,
    0x1E37_6C08,
    0x2748_774C,
    0x34B0_BCB5,
    0x391C_0CB3,
    0x4ED8_AA4A,
    0x5B9C_CA4F,
    0x682E_6FF3,
    0x748F_82EE,
    0x78A5_636F,
    0x84C8_7814,
    0x8CC7_0208,
    0x90BE_FFFA,
    0xA450_6CEB,
    0xBEF9_A3F7,
    0xC671_78F2,
];

const SHA256_ADJUSTMENT: u32 = 0xC9DC_06A7;
const SHA256_SIGMA0_ADJUSTMENT: u32 = 0x059C_0B80;
const SHA256_SIGMA1_ADJUSTMENT: u32 = 0x000B_92C0;

const CS64_COEFFICIENTS: [(u32, u32); 14] = [
    (0xE82E_91B1, 0xB327_00D0),
    (0x44DE_24C6, 0x88DF_F51D),
    (0x3BEB_65BC, 0x2951_4038),
    (0xC89C_5933, 0xB328_CBDF),
    (0x8D1E_C211, 0xD405_B4D5),
    (0x314E_F5D5, 0x26E5_5F3C),
    (0xE924_91B1, 0x6078_01C6),
    (0xF0A5_B9D5, 0x82B2_C1FB),
    (0x0606_4CF3, 0xFA51_A3DA),
    (0xDA79_FA60, 0x207C_C464),
    (0xBED2_0560, 0x3C3C_74F3),
    (0x89F9_C9F8, 0xD2D1_4B61),
    (0x35FA_38C6, 0xBB04_A2C1),
    (0xCB49_E3C6, 0xC562_6167),
];
const CS64_FACTOR: u32 = 0x8289_3933;
const CS64_ADJUSTMENT0: u32 = 0xF2F9_0B1A;
const CS64_ADJUSTMENT1: u32 = 0x0B1A_0000;

const fn sigma0(v: u32) -> u32 {
    v.rotate_right(7) ^ v.rotate_right(18) ^ (v >> 3)
}

const fn sigma1(v: u32) -> u32 {
    v.rotate_right(17) ^ v.rotate_right(19) ^ (v >> 10)
}

fn expand_sha256_schedule(words: &mut [u32; 64], first_word: usize) {
    for idx in first_word..64 {
        let w2 = words.get(idx.wrapping_sub(2)).copied().unwrap_or(0);
        let w7 = words.get(idx.wrapping_sub(7)).copied().unwrap_or(0);
        let w15 = words.get(idx.wrapping_sub(15)).copied().unwrap_or(0);
        let w16 = words.get(idx.wrapping_sub(16)).copied().unwrap_or(0);
        let val = sigma1(w2)
            .wrapping_add(w7)
            .wrapping_add(sigma0(w15))
            .wrapping_add(w16);
        if let Some(slot) = words.get_mut(idx) {
            *slot = val;
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn sha256_rounds(state: [u32; 8], words: &[u32; 64], first_round: usize) -> [u32; 8] {
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
    for idx in first_round..64 {
        let k = if first_round == 14 && idx == 14 {
            SHA256_ADJUSTMENT
        } else {
            SHA256_ROUND_CONSTANTS.get(idx).copied().unwrap_or(0)
        };
        let w = words.get(idx).copied().unwrap_or(0);
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(k)
            .wrapping_add(w);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    [a, b, c, d, e, f, g, h]
}

fn sha256_token_init(prefix7: &[u8]) -> [u32; 8] {
    let mut words = [0u32; 64];
    let b0 = prefix7.first().copied().unwrap_or(0);
    let b1 = prefix7.get(1).copied().unwrap_or(0);
    let b2 = prefix7.get(2).copied().unwrap_or(0);
    let b3 = prefix7.get(3).copied().unwrap_or(0);
    let b4 = prefix7.get(4).copied().unwrap_or(0);
    let b5 = prefix7.get(5).copied().unwrap_or(0);
    let b6 = prefix7.get(6).copied().unwrap_or(0);
    words[14] = u32::from_be_bytes([0, b0, b1, b2]);
    words[15] = u32::from_be_bytes([b3, b4, b5, b6]);

    for idx in 16..30 {
        let mut val = SHA256_SCHEDULE.get(idx - 16).copied().unwrap_or(0);
        let s1 = sigma1(words.get(idx - 2).copied().unwrap_or(0));
        val = val.wrapping_add(if idx == 16 {
            s1 ^ SHA256_SIGMA1_ADJUSTMENT
        } else {
            s1
        });
        if idx >= 21 {
            val = val.wrapping_add(words.get(idx - 7).copied().unwrap_or(0));
        }
        if idx >= 29 {
            let s0 = sigma0(words.get(idx - 15).copied().unwrap_or(0));
            val = val.wrapping_add(if idx == 29 {
                s0 ^ SHA256_SIGMA0_ADJUSTMENT
            } else {
                s0
            });
        }
        if let Some(slot) = words.get_mut(idx) {
            *slot = val;
        }
    }

    words[30] = sigma1(words[28])
        .wrapping_add(words[23])
        .wrapping_add(sigma0(words[15]))
        .wrapping_add(words[14])
        .wrapping_add(SHA256_ADJUSTMENT)
        .wrapping_sub(SHA256_ROUND_CONSTANTS[14]);

    expand_sha256_schedule(&mut words, 31);
    let working = sha256_rounds(SHA256_STATE, &words, 14);
    let mut out = [0u32; 8];
    for i in 0..8 {
        out[i] = SHA256_INITIAL[i].wrapping_add(working[i]);
    }
    out
}

fn sha256_token_digest(data: &[u8]) -> [u8; 32] {
    let prefix = data.get(..7).unwrap_or(data);
    let tail = data.get(7..).unwrap_or(&[]);
    let length = 57_usize.saturating_add(data.len());
    let pad_zeros = (55_isize - isize::try_from(length).unwrap_or(0)).rem_euclid(64);
    let pad_zeros_usize = usize::try_from(pad_zeros).unwrap_or(0);

    let mut padded = Vec::with_capacity(tail.len() + 1 + pad_zeros_usize + 8);
    padded.extend_from_slice(tail);
    padded.push(0x80);
    padded.resize(padded.len() + pad_zeros_usize, 0);
    let bit_len = (length as u64).saturating_mul(8);
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut state = sha256_token_init(prefix);
    for chunk in padded.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (i, w_bytes) in chunk.chunks_exact(4).enumerate() {
            let b0 = w_bytes.first().copied().unwrap_or(0);
            let b1 = w_bytes.get(1).copied().unwrap_or(0);
            let b2 = w_bytes.get(2).copied().unwrap_or(0);
            let b3 = w_bytes.get(3).copied().unwrap_or(0);
            if let Some(slot) = words.get_mut(i) {
                *slot = u32::from_be_bytes([b0, b1, b2, b3]);
            }
        }
        expand_sha256_schedule(&mut words, 16);
        let working = sha256_rounds(state, &words, 0);
        for i in 0..8 {
            state[i] = state[i].wrapping_add(working[i]);
        }
    }

    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        let be = word.to_be_bytes();
        let off = i * 4;
        if let Some(dst) = out.get_mut(off..off + 4) {
            dst.copy_from_slice(&be);
        }
    }
    out
}

fn words_le4_even(data: &[u8]) -> Vec<u32> {
    if data.is_empty() {
        return Vec::new();
    }
    let rem = data.len() % 4;
    let pad = if rem == 0 { 0 } else { 4 - rem };
    let mut buf = Vec::with_capacity(data.len() + pad);
    buf.extend_from_slice(data);
    buf.resize(buf.len() + pad, 0);
    let mut words: Vec<u32> = buf
        .chunks_exact(4)
        .map(|c| {
            u32::from_le_bytes([
                c.first().copied().unwrap_or(0),
                c.get(1).copied().unwrap_or(0),
                c.get(2).copied().unwrap_or(0),
                c.get(3).copied().unwrap_or(0),
            ])
        })
        .collect();
    if words.len() % 2 == 1 {
        words.push(0);
    }
    words
}

fn cs64_digest(data: &[u8], digest: &[u8; 32]) -> (u32, u32) {
    let key_a = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) | 1;
    let key_b = u32::from_le_bytes([digest[4], digest[5], digest[6], digest[7]]) | 1;
    let factors = [
        key_a.wrapping_mul(CS64_FACTOR),
        key_b.wrapping_mul(CS64_FACTOR),
    ];

    let mut prefixed = Vec::with_capacity(data.len() + 1);
    prefixed.push(0);
    prefixed.extend_from_slice(data);
    let extra_words = words_le4_even(&prefixed);

    let mut terms = Vec::with_capacity(CS64_COEFFICIENTS.len() + extra_words.len());
    let mut offsets = Vec::with_capacity(CS64_COEFFICIENTS.len() + extra_words.len());
    for (idx, &(coeff, off)) in CS64_COEFFICIENTS.iter().enumerate() {
        terms.push(coeff.wrapping_mul(factors[idx % 2]));
        offsets.push(off);
    }
    for (idx, word) in extra_words.into_iter().enumerate() {
        let mut term = word.wrapping_mul(if idx % 2 == 0 { key_a } else { key_b });
        let mut offset = word.rotate_left(16).wrapping_mul(if idx % 2 == 0 {
            0xEF05_69FB
        } else {
            0xC317_13DB
        });
        if idx == 0 {
            term = term.wrapping_add(CS64_ADJUSTMENT0.wrapping_mul(factors[0]));
            offset = offset.wrapping_add(CS64_ADJUSTMENT1);
        }
        terms.push(term);
        offsets.push(offset);
    }

    let mut swap_acc: u32 = 0;
    let mut swap_last: u32 = 0;
    let mut state: u32 = 0;
    let mut acc: u32 = 0;

    let mut idx = 0;
    while idx + 1 < terms.len() {
        let x = terms.get(idx).copied().unwrap_or(0);
        let y = terms.get(idx + 1).copied().unwrap_or(0);
        let ox = offsets.get(idx).copied().unwrap_or(0);
        let oy = offsets.get(idx + 1).copied().unwrap_or(0);

        let t1 = ox.wrapping_add(x).rotate_left(16);
        let q1 = t1.wrapping_mul(0x76F5_0F34);
        swap_acc = swap_acc.wrapping_add(
            q1.rotate_left(16)
                .wrapping_mul(0xC3EF_EA97)
                .wrapping_add(q1),
        );

        let t2 = oy.wrapping_add(y).rotate_left(16);
        let q2 = t2.wrapping_mul(0x1881_CE3C);
        swap_last = q2
            .rotate_left(16)
            .wrapping_mul(0x35BD_1EC9)
            .wrapping_add(q2);
        swap_acc = swap_acc.wrapping_add(swap_last);

        state = state.wrapping_mul(key_a).wrapping_add(x);
        state = state.rotate_left(16).wrapping_mul(0xCF98_B111);
        state = state.rotate_left(16).wrapping_mul(0x8708_5B9F);
        state = state.rotate_left(16).wrapping_mul(0x12CE_B96D);
        state = state.rotate_left(16).wrapping_mul(0x257E_1D83);
        acc = acc.wrapping_add(state);

        let t3 = state.wrapping_mul(key_b).wrapping_add(y);
        let t4 = t3.rotate_left(16).wrapping_mul(0xA274_16F5);
        let t5 = t4.rotate_left(16).wrapping_mul(0xD383_96FF);
        state = t5
            .rotate_left(16)
            .wrapping_mul(0x7C93_2B89)
            .rotate_left(16)
            .wrapping_mul(0xBFA4_9F69);
        acc = acc.wrapping_add(state);

        idx += 2;
    }

    (swap_last ^ state, swap_acc ^ acc)
}

/// Generates a v2 `Sec-MS-GEC` token (`<16-hex CS64>-<64-hex SHA256>`) matching Edge 143.
pub(crate) fn generate_sec_ms_gec_v2(unix_timestamp_secs: f64) -> String {
    let mut ticks = unix_timestamp_secs + WIN_EPOCH_SECS;
    ticks -= ticks.rem_euclid(300.0);
    ticks *= 1e7;
    let payload = format!("{ticks:.0}{EDGE_TRUSTED_TOKEN}");
    let digest = sha256_token_digest(payload.as_bytes());
    let (w0, w1) = cs64_digest(payload.as_bytes(), &digest);
    let mut cs_bytes = [0u8; 8];
    cs_bytes[0..4].copy_from_slice(&w0.to_le_bytes());
    cs_bytes[4..8].copy_from_slice(&w1.to_le_bytes());
    format!(
        "{}-{}",
        encode_upper_hex(&cs_bytes),
        encode_upper_hex(&digest)
    )
}

fn encode_upper_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02X}");
    }
    out
}

fn generate_random_muid() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    encode_upper_hex(&bytes)
}

fn raw_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

#[allow(clippy::cast_precision_loss)]
fn current_unix_secs_with_skew() -> f64 {
    let base = raw_unix_secs().saturating_add(EDGE_CLOCK_SKEW_SECS.load(Ordering::Relaxed));
    base as f64
}

fn js_utc_timestamp() -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = raw_unix_secs().max(0);
    let (year, month, day, weekday, hour, min, sec) = unix_secs_to_utc(secs);
    let day_name = DAYS.get(weekday).copied().unwrap_or("Thu");
    let month_name = MONTHS
        .get(month.saturating_sub(1))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{day_name} {month_name} {day:02} {year:04} {hour:02}:{min:02}:{sec:02} GMT+0000 (Coordinated Universal Time)"
    )
}

fn unix_secs_to_utc(unix_secs: i64) -> (i64, usize, u32, usize, u32, u32, u32) {
    let days = unix_secs.div_euclid(86_400);
    let rem = unix_secs.rem_euclid(86_400);
    let hour = u32::try_from(rem / 3600).unwrap_or(0);
    let min = u32::try_from((rem % 3600) / 60).unwrap_or(0);
    let sec = u32::try_from(rem % 60).unwrap_or(0);
    let weekday = usize::try_from((days + 4).rem_euclid(7)).unwrap_or(0);

    // Howard Hinnant civil-from-days algorithm (Gregorian UTC).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = usize::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, weekday, hour, min, sec)
}

/// Parses RFC 2616 HTTP `Date` headers (e.g. `Tue, 30 Dec 2026 03:15:00 GMT`) into Unix seconds.
fn parse_http_date_unix(raw: &str) -> Option<i64> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts.get(1)?.parse().ok()?;
    let month: i64 = match *parts.get(2)? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.get(3)?.parse().ok()?;
    let hms: Vec<&str> = parts.get(4)?.split(':').collect();
    let hour: i64 = hms.first()?.parse().ok()?;
    let min: i64 = hms.get(1)?.parse().ok()?;
    let sec: i64 = hms.get(2)?.parse().ok()?;

    // Howard Hinnant days-from-civil algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_sec_ms_gec_v2_matching_upstream_golden_vectors() {
        assert_eq!(
            generate_sec_ms_gec_v2(1_735_555_200.0),
            "889693C1EAA851D7-DA157C675C05B01BCAB12E7E2D70BF227EB302FAD43169A0650C24DCC36261FC"
        );
        assert_eq!(
            generate_sec_ms_gec_v2(1_767_091_200.0),
            "5C5F1F0B83DB85C5-73CB7CC2C69FE77399ADA93ACC43C89C5ED48D3BD99544D4CBF540633593AA66"
        );
    }

    #[test]
    fn parses_http_dates_and_edge_binary_audio_frames() {
        let ts = parse_http_date_unix("Mon, 30 Dec 2024 10:40:00 GMT");
        assert_eq!(ts, Some(1_735_555_200));
        let (y, m, d, wd, hh, mm, ss) = unix_secs_to_utc(1_735_555_200);
        assert_eq!((y, m, d, wd, hh, mm, ss), (2024, 12, 30, 1, 10, 40, 0));

        let hdr = b"X-RequestId:abc\r\nContent-Type:audio/mpeg\r\nPath:audio\r\n";
        let mut frame = Vec::new();
        frame.extend_from_slice(&u16::try_from(hdr.len()).unwrap_or(0).to_be_bytes());
        frame.extend_from_slice(hdr);
        frame.extend_from_slice(b"MP3BYTES");
        let parsed = parse_edge_binary_frame(&frame);
        assert_eq!(parsed, Some((&hdr[..], &b"MP3BYTES"[..])));
    }

    #[test]
    fn formats_rate_pitch_and_escapes_ssml() {
        assert_eq!(format_edge_rate(1.0), "+0%");
        assert_eq!(format_edge_rate(1.25), "+25%");
        assert_eq!(format_edge_rate(0.8), "-20%");
        assert_eq!(format_edge_pitch(0), "+0Hz");
        assert_eq!(format_edge_pitch(-5), "-5Hz");
        assert_eq!(
            escape_xml("A & <B> \"C\""),
            "A &amp; &lt;B&gt; &quot;C&quot;"
        );
    }
}
