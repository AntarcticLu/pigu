//! Native OS microphone capture for Tauri desktop voice input.
//!
//! macOS `WKWebView` does not expose `navigator.mediaDevices.getUserMedia` on custom
//! `tauri://localhost` origins. This module captures real PCM audio from the system default
//! microphone via `cpal` on a dedicated capture thread and emits compact base64 mono `i16`
//! frames (`pigu-mic-chunk`) to the main webview, where a lightweight shim feeds a standard
//! `MediaStream` into the existing `ComposerVoiceControl`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter};
use tracing::{debug, info, warn};

use crate::error::{DesktopError, DesktopResult};

const MAX_OUTPUT_QUEUE_SAMPLES: usize = 24_000;

/// Returned by `desktop_mic_start` so the JS `MediaStream` bridge matches hardware sample rate.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MicStartInfo {
    /// Hardware capture sample rate in Hz (e.g. `48000` or `44100`).
    pub(crate) sample_rate: u32,
}

/// Serializable OS audio device descriptor exposed via `desktop.media.listAudioDevices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioDeviceInfo {
    /// Stable device identifier matched when starting native input or output streams.
    pub(crate) id: String,
    /// Human-readable OS device name (e.g. `MacBook Air麦克风` or `USBAudio2_0`).
    pub(crate) label: String,
    /// Whether this device is currently the OS default input/output device.
    pub(crate) is_default: bool,
}

/// Snapshot of currently available OS audio input (microphone) and output (speaker) devices.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioDeviceList {
    /// Available microphone / audio input devices.
    pub(crate) inputs: Vec<AudioDeviceInfo>,
    /// Available speaker / headphone output devices.
    pub(crate) outputs: Vec<AudioDeviceInfo>,
}

/// Returned by `desktop.media.startAudioOutput` so the renderer can match hardware sample rate.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioOutputStartInfo {
    /// Hardware playback sample rate in Hz.
    pub(crate) sample_rate: u32,
    /// Hardware output channel count.
    pub(crate) channels: u16,
    /// Selected output device identifier.
    pub(crate) device_id: String,
}

struct ActiveCapture {
    stop_tx: mpsc::Sender<()>,
    join: Option<JoinHandle<()>>,
}

struct ActiveOutput {
    stop_tx: mpsc::Sender<()>,
    queue: Arc<Mutex<VecDeque<i16>>>,
    join: Option<JoinHandle<()>>,
}

/// Manages active OS microphone capture and native speaker output routing sessions.
pub struct AudioRecorder {
    active: Mutex<Option<ActiveCapture>>,
    output: Mutex<Option<ActiveOutput>>,
}

impl AudioRecorder {
    /// Creates an idle audio host.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
            output: Mutex::new(None),
        }
    }

    /// Returns whether the host currently reports a default audio input device.
    #[must_use]
    pub fn has_input_device(&self) -> bool {
        let _ = self;
        cpal::default_host().default_input_device().is_some()
    }

    /// Enumerates all available OS audio input (microphone) and output (speaker) devices.
    #[must_use]
    pub(crate) fn list_audio_devices(&self) -> AudioDeviceList {
        let _ = self;
        let host = cpal::default_host();
        let default_in = host.default_input_device().and_then(|dev| dev.name().ok());
        let default_out = host.default_output_device().and_then(|dev| dev.name().ok());

        let raw_inputs: Vec<String> = host
            .input_devices()
            .map(|iter| iter.filter_map(|dev| dev.name().ok()).collect())
            .unwrap_or_default();
        let raw_outputs: Vec<String> = host
            .output_devices()
            .map(|iter| iter.filter_map(|dev| dev.name().ok()).collect())
            .unwrap_or_default();

        AudioDeviceList {
            inputs: build_device_infos(&raw_inputs, default_in.as_deref()),
            outputs: build_device_infos(&raw_outputs, default_out.as_deref()),
        }
    }

    /// Starts capturing mono PCM16 frames from the requested (or default) system microphone and
    /// emits `pigu-mic-chunk` events to the `"main"` webview until [`Self::stop`] is called.
    pub(crate) fn start(
        &self,
        app: AppHandle,
        device_id: Option<String>,
    ) -> DesktopResult<MicStartInfo> {
        self.stop();

        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let join = std::thread::Builder::new()
            .name("pigu-mic-capture".into())
            .spawn(move || {
                run_capture_thread(&app, device_id.as_deref(), &ready_tx, &stop_rx);
            })
            .map_err(|err| DesktopError::Sidecar(format!("failed to spawn mic thread: {err}")))?;

        match ready_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(sample_rate)) => {
                if let Ok(mut guard) = self.active.lock() {
                    *guard = Some(ActiveCapture {
                        stop_tx,
                        join: Some(join),
                    });
                }
                info!(sample_rate, "native microphone capture started");
                Ok(MicStartInfo { sample_rate })
            }
            Ok(Err(msg)) => {
                let _ = stop_tx.send(());
                let _ = join.join();
                Err(DesktopError::Sidecar(msg))
            }
            Err(_) => {
                let _ = stop_tx.send(());
                let _ = join.join();
                Err(DesktopError::Sidecar(
                    "timed out waiting for microphone permission or device initialization".into(),
                ))
            }
        }
    }

    /// Starts a native OS speaker output stream on the specified (or default) output device.
    pub(crate) fn start_output(
        &self,
        device_id: Option<String>,
    ) -> DesktopResult<AudioOutputStartInfo> {
        self.stop_output();

        let queue = Arc::new(Mutex::new(VecDeque::<i16>::with_capacity(
            MAX_OUTPUT_QUEUE_SAMPLES,
        )));
        let queue_worker = Arc::clone(&queue);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<AudioOutputStartInfo, String>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let join = std::thread::Builder::new()
            .name("pigu-audio-output".into())
            .spawn(move || {
                run_output_thread(device_id.as_deref(), &queue_worker, &ready_tx, &stop_rx);
            })
            .map_err(|err| {
                DesktopError::Sidecar(format!("failed to spawn audio output thread: {err}"))
            })?;

        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(info)) => {
                if let Ok(mut guard) = self.output.lock() {
                    *guard = Some(ActiveOutput {
                        stop_tx,
                        queue,
                        join: Some(join),
                    });
                }
                info!(
                    device_id = %info.device_id,
                    sample_rate = info.sample_rate,
                    channels = info.channels,
                    "native audio output stream started"
                );
                Ok(info)
            }
            Ok(Err(msg)) => {
                let _ = stop_tx.send(());
                let _ = join.join();
                Err(DesktopError::Sidecar(msg))
            }
            Err(_) => {
                let _ = stop_tx.send(());
                let _ = join.join();
                Err(DesktopError::Sidecar(
                    "timed out initializing native audio output device".into(),
                ))
            }
        }
    }

    /// Appends mono little-endian PCM16 audio frames to the active native speaker output stream.
    pub(crate) fn push_output_pcm(&self, pcm16_base64: &str) -> DesktopResult<()> {
        let samples = decode_pcm16_le_base64(pcm16_base64)?;
        if samples.is_empty() {
            return Ok(());
        }
        let guard = self
            .output
            .lock()
            .map_err(|_| DesktopError::Sidecar("audio output lock poisoned".into()))?;
        let Some(active) = guard.as_ref() else {
            return Ok(());
        };
        if let Ok(mut queue) = active.queue.lock() {
            append_bounded_samples(&mut queue, &samples, MAX_OUTPUT_QUEUE_SAMPLES);
        }
        Ok(())
    }

    /// Stops any active native speaker output stream cleanly.
    pub fn stop_output(&self) {
        let prev = self.output.lock().ok().and_then(|mut g| g.take());
        if let Some(mut out) = prev {
            let _ = out.stop_tx.send(());
            if let Some(join) = out.join.take() {
                let _ = join.join();
            }
            info!("native audio output stream stopped");
        }
    }

    /// Stops any active microphone capture and waits briefly for the audio stream to release.
    pub fn stop(&self) {
        let prev = self.active.lock().ok().and_then(|mut g| g.take());
        if let Some(mut capture) = prev {
            let _ = capture.stop_tx.send(());
            if let Some(join) = capture.join.take() {
                let _ = join.join();
            }
            info!("native microphone capture stopped");
        }
    }

    /// Stops both microphone capture and native speaker output streams cleanly.
    pub fn stop_all(&self) {
        self.stop();
        self.stop_output();
    }
}

impl Default for AudioRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn build_device_infos(raw_names: &[String], default_name: Option<&str>) -> Vec<AudioDeviceInfo> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut default_marked = false;
    let mut out = Vec::with_capacity(raw_names.len());

    for raw in raw_names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let count = seen.entry(trimmed).or_insert(0);
        *count += 1;
        let id = if *count == 1 {
            trimmed.to_owned()
        } else {
            format!("{trimmed}#{}", *count)
        };
        let is_default = !default_marked && default_name.is_some_and(|def| def.trim() == trimmed);
        if is_default {
            default_marked = true;
        }
        out.push(AudioDeviceInfo {
            id,
            label: trimmed.to_owned(),
            is_default,
        });
    }
    out
}

fn select_device_by_id<I>(devices: I, requested_id: Option<&str>) -> Option<cpal::Device>
where
    I: Iterator<Item = cpal::Device>,
{
    let target = requested_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.eq_ignore_ascii_case("default"))?;

    let mut seen: HashMap<String, usize> = HashMap::new();
    for dev in devices {
        let Ok(name) = dev.name() else {
            continue;
        };
        let trimmed = name.trim().to_owned();
        if trimmed.is_empty() {
            continue;
        }
        let count = seen.entry(trimmed.clone()).or_insert(0);
        *count += 1;
        let candidate_id = if *count == 1 {
            trimmed.clone()
        } else {
            format!("{trimmed}#{}", *count)
        };
        if candidate_id == target || trimmed == target {
            return Some(dev);
        }
    }
    None
}

fn run_capture_thread(
    app: &AppHandle,
    device_id: Option<&str>,
    ready_tx: &mpsc::Sender<Result<u32, String>>,
    stop_rx: &mpsc::Receiver<()>,
) {
    let host = cpal::default_host();
    let selected = host
        .input_devices()
        .ok()
        .and_then(|devs| select_device_by_id(devs, device_id));
    let Some(device) = selected.or_else(|| host.default_input_device()) else {
        let _ = ready_tx.send(Err("No microphone input device found".into()));
        return;
    };

    let supported = match device.default_input_config() {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = ready_tx.send(Err(format!(
                "Unable to access microphone configuration (check OS microphone permission): {err}"
            )));
            return;
        }
    };

    let sample_rate = supported.sample_rate().0;
    let channels = usize::from(supported.channels().max(1));
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();

    // Flush ~50ms chunks (e.g. 2400 samples at 48kHz) so Web Audio playback stays smooth
    // without flooding IPC with tiny packets.
    let flush_samples = ((sample_rate as usize) / 20).max(512);
    let pending: Arc<Mutex<Vec<i16>>> = Arc::new(Mutex::new(Vec::with_capacity(flush_samples * 2)));

    let app_err = app.clone();
    let err_fn = move |err: cpal::StreamError| {
        warn!("microphone input stream error: {err}");
        let _ = app_err.emit_to(
            "main",
            "pigu-mic-error",
            json!({ "message": err.to_string() }),
        );
    };

    let stream_res = match sample_format {
        SampleFormat::F32 => build_typed_input_stream::<f32, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::F64 => build_typed_input_stream::<f64, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::I8 => build_typed_input_stream::<i8, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::I16 => build_typed_input_stream::<i16, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::I32 => build_typed_input_stream::<i32, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::I64 => build_typed_input_stream::<i64, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::U8 => build_typed_input_stream::<u8, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::U16 => build_typed_input_stream::<u16, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::U32 => build_typed_input_stream::<u32, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        SampleFormat::U64 => build_typed_input_stream::<u64, _>(
            &device,
            &config,
            app,
            &pending,
            channels,
            flush_samples,
            err_fn,
        ),
        other => {
            let _ = ready_tx.send(Err(format!(
                "Unsupported microphone sample format: {other:?}"
            )));
            return;
        }
    };

    let stream = match stream_res {
        Ok(s) => s,
        Err(err) => {
            let _ = ready_tx.send(Err(format!("Failed to open microphone stream: {err}")));
            return;
        }
    };

    if let Err(err) = stream.play() {
        let _ = ready_tx.send(Err(format!("Failed to start microphone stream: {err}")));
        return;
    }

    let _ = ready_tx.send(Ok(sample_rate));
    debug!(
        sample_rate,
        channels,
        ?sample_format,
        "microphone stream playing"
    );

    // Block cleanly until `stop()` signals shutdown; dropping `stream` releases the mic hardware.
    let _ = stop_rx.recv();
    drop(stream);
}

fn build_typed_input_stream<T, E>(
    device: &cpal::Device,
    config: &StreamConfig,
    app: &AppHandle,
    pending: &Arc<Mutex<Vec<i16>>>,
    channels: usize,
    flush_samples: usize,
    err_fn: E,
) -> Result<Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
    E: FnMut(cpal::StreamError) + Send + 'static,
{
    let app_cb = app.clone();
    let buf_cb = Arc::clone(pending);
    device.build_input_stream(
        config,
        move |data: &[T], _| {
            push_mono_samples(
                &app_cb,
                &buf_cb,
                channels,
                flush_samples,
                data.iter().map(|&sample| f32::from_sample(sample)),
            );
        },
        err_fn,
        None,
    )
}

fn push_mono_samples<I>(
    app: &AppHandle,
    pending: &Arc<Mutex<Vec<i16>>>,
    channels: usize,
    flush_samples: usize,
    iter: I,
) where
    I: Iterator<Item = f32>,
{
    let mut mono = mix_to_mono_i16(iter, channels);
    if mono.is_empty() {
        return;
    }

    let drained = {
        let Ok(mut guard) = pending.lock() else {
            return;
        };
        guard.append(&mut mono);
        if guard.len() >= flush_samples {
            Some(std::mem::take(&mut *guard))
        } else {
            None
        }
    };

    if let Some(samples) = drained {
        emit_pcm16_chunk(app, &samples);
    }
}

fn mix_to_mono_i16<I>(iter: I, channels: usize) -> Vec<i16>
where
    I: Iterator<Item = f32>,
{
    let ch = channels.max(1);
    let mut out = Vec::new();
    let mut acc = 0.0_f32;
    let mut count = 0_usize;
    #[allow(clippy::cast_precision_loss)]
    let denom = ch as f32;

    for sample in iter {
        acc += sample;
        count += 1;
        if count == ch {
            let mixed = (acc / denom).clamp(-1.0, 1.0);
            #[allow(clippy::cast_possible_truncation)]
            let quantized = if mixed < 0.0 {
                (mixed * 32768.0).round() as i16
            } else {
                (mixed * 32767.0).round() as i16
            };
            out.push(quantized);
            acc = 0.0;
            count = 0;
        }
    }
    out
}

fn emit_pcm16_chunk(app: &AppHandle, samples: &[i16]) {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let _ = app.emit_to("main", "pigu-mic-chunk", json!({ "pcm16Base64": encoded }));
}

fn decode_pcm16_le_base64(encoded: &str) -> DesktopResult<Vec<i16>> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .map_err(|err| DesktopError::InvalidArgument(format!("invalid pcm16 base64: {err}")))?;
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.chunks_exact(2) {
        out.push(i16::from_le_bytes([pair[0], pair[1]]));
    }
    Ok(out)
}

fn append_bounded_samples(queue: &mut VecDeque<i16>, samples: &[i16], max_len: usize) {
    queue.extend(samples.iter().copied());
    while queue.len() > max_len {
        let _ = queue.pop_front();
    }
}

fn run_output_thread(
    device_id: Option<&str>,
    queue: &Arc<Mutex<VecDeque<i16>>>,
    ready_tx: &mpsc::Sender<Result<AudioOutputStartInfo, String>>,
    stop_rx: &mpsc::Receiver<()>,
) {
    let host = cpal::default_host();
    let selected = host
        .output_devices()
        .ok()
        .and_then(|devs| select_device_by_id(devs, device_id));
    let Some(device) = selected.or_else(|| host.default_output_device()) else {
        let _ = ready_tx.send(Err("No audio output device found".into()));
        return;
    };

    let resolved_name = device.name().unwrap_or_else(|_| "default".to_owned());
    let supported = match device.default_output_config() {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = ready_tx.send(Err(format!(
                "Unable to access speaker configuration for `{resolved_name}`: {err}"
            )));
            return;
        }
    };

    let sample_rate = supported.sample_rate().0;
    let channels = supported.channels().max(1);
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();

    let err_fn = |err: cpal::StreamError| {
        warn!("audio output stream error: {err}");
    };

    let stream_res = match sample_format {
        SampleFormat::F32 => build_typed_output_stream::<f32, _>(
            &device,
            &config,
            queue,
            usize::from(channels),
            err_fn,
        ),
        SampleFormat::F64 => build_typed_output_stream::<f64, _>(
            &device,
            &config,
            queue,
            usize::from(channels),
            err_fn,
        ),
        SampleFormat::I16 => build_typed_output_stream::<i16, _>(
            &device,
            &config,
            queue,
            usize::from(channels),
            err_fn,
        ),
        SampleFormat::I32 => build_typed_output_stream::<i32, _>(
            &device,
            &config,
            queue,
            usize::from(channels),
            err_fn,
        ),
        SampleFormat::U16 => build_typed_output_stream::<u16, _>(
            &device,
            &config,
            queue,
            usize::from(channels),
            err_fn,
        ),
        other => {
            let _ = ready_tx.send(Err(format!("Unsupported speaker sample format: {other:?}")));
            return;
        }
    };

    let stream = match stream_res {
        Ok(s) => s,
        Err(err) => {
            let _ = ready_tx.send(Err(format!(
                "Failed to open speaker stream on `{resolved_name}`: {err}"
            )));
            return;
        }
    };

    if let Err(err) = stream.play() {
        let _ = ready_tx.send(Err(format!(
            "Failed to start speaker stream on `{resolved_name}`: {err}"
        )));
        return;
    }

    let _ = ready_tx.send(Ok(AudioOutputStartInfo {
        sample_rate,
        channels,
        device_id: resolved_name,
    }));

    let _ = stop_rx.recv();
    drop(stream);
}

fn build_typed_output_stream<T, E>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: &Arc<Mutex<VecDeque<i16>>>,
    channels: usize,
    err_fn: E,
) -> Result<Stream, cpal::BuildStreamError>
where
    T: SizedSample + FromSample<i16>,
    E: FnMut(cpal::StreamError) + Send + 'static,
{
    let buf = Arc::clone(queue);
    let ch = channels.max(1);
    device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let Ok(mut guard) = buf.lock() else {
                data.fill(T::EQUILIBRIUM);
                return;
            };
            for frame in data.chunks_mut(ch) {
                let sample = guard.pop_front().map_or(T::EQUILIBRIUM, T::from_sample);
                frame.fill(sample);
            }
        },
        err_fn,
        None,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn mixes_stereo_f32_to_mono_i16_with_clamping() {
        let stereo = [0.5_f32, -0.5, 1.0, 1.0, -2.0, -2.0, 0.25, 0.75];
        let mono = mix_to_mono_i16(stereo.into_iter(), 2);
        assert_eq!(mono, vec![0, 32767, -32768, 16384]);
    }

    #[test]
    fn converts_i32_u8_and_f64_samples_to_mono_i16() {
        let i32_samples = [0_i32, i32::MAX, i32::MIN];
        let mono_i32 = mix_to_mono_i16(i32_samples.into_iter().map(f32::from_sample), 1);
        assert_eq!(mono_i32, vec![0, 32767, -32768]);

        let u8_samples = [128_u8, 0_u8, 255_u8];
        let mono_u8 = mix_to_mono_i16(u8_samples.into_iter().map(f32::from_sample), 1);
        assert_eq!(mono_u8[0], 0);
        assert_eq!(mono_u8[1], -32768);
        assert!(mono_u8[2] > 32000);

        let float_samples = [-0.5_f64, 0.5_f64];
        let converted_float = mix_to_mono_i16(float_samples.into_iter().map(f32::from_sample), 1);
        assert_eq!(converted_float, vec![-16384, 16384]);
    }

    #[test]
    fn builds_audio_device_infos_with_default_and_duplicate_suffixes() {
        let names = vec![
            "MacBook Air扬声器".to_owned(),
            "USBAudio2_0".to_owned(),
            "USBAudio2_0".to_owned(),
        ];
        let infos = build_device_infos(&names, Some("USBAudio2_0"));
        assert_eq!(infos.len(), 3);
        assert_eq!(infos[0].id, "MacBook Air扬声器");
        assert!(!infos[0].is_default);
        assert_eq!(infos[1].id, "USBAudio2_0");
        assert!(infos[1].is_default);
        assert_eq!(infos[2].id, "USBAudio2_0#2");
        assert!(!infos[2].is_default);
    }

    #[test]
    fn decodes_pcm16_base64_and_bounds_ring_buffer() {
        let raw = [0x00_u8, 0x00, 0xFF, 0x7F, 0x00, 0x80];
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
        let decoded = decode_pcm16_le_base64(&encoded).unwrap();
        assert_eq!(decoded, vec![0_i16, 32767, -32768]);

        let mut q = VecDeque::new();
        append_bounded_samples(&mut q, &[1, 2, 3, 4, 5], 3);
        assert_eq!(q.into_iter().collect::<Vec<_>>(), vec![3, 4, 5]);
    }
}
