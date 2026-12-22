//! Native OS microphone capture for Tauri desktop voice input.
//!
//! macOS `WKWebView` does not expose `navigator.mediaDevices.getUserMedia` on custom
//! `tauri://localhost` origins. This module captures real PCM audio from the system default
//! microphone via `cpal` on a dedicated capture thread and emits compact base64 mono `i16`
//! frames (`pigu-mic-chunk`) to the main webview, where a lightweight shim feeds a standard
//! `MediaStream` into the existing `ComposerVoiceControl`.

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

/// Returned by `desktop_mic_start` so the JS `MediaStream` bridge matches hardware sample rate.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MicStartInfo {
    /// Hardware capture sample rate in Hz (e.g. `48000` or `44100`).
    pub(crate) sample_rate: u32,
}

struct ActiveCapture {
    stop_tx: mpsc::Sender<()>,
    join: Option<JoinHandle<()>>,
}

/// Manages a single active OS microphone capture session.
pub struct AudioRecorder {
    active: Mutex<Option<ActiveCapture>>,
}

impl AudioRecorder {
    /// Creates an idle microphone recorder.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
        }
    }

    /// Returns whether the host currently reports a default audio input device.
    #[must_use]
    pub fn has_input_device(&self) -> bool {
        let _ = self;
        cpal::default_host().default_input_device().is_some()
    }

    /// Starts capturing mono PCM16 frames from the default system microphone and emits
    /// `pigu-mic-chunk` events to the `"main"` webview until [`Self::stop`] is called.
    pub(crate) fn start(&self, app: AppHandle) -> DesktopResult<MicStartInfo> {
        self.stop();

        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let join = std::thread::Builder::new()
            .name("pigu-mic-capture".into())
            .spawn(move || {
                run_capture_thread(&app, &ready_tx, &stop_rx);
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
}

impl Default for AudioRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_capture_thread(
    app: &AppHandle,
    ready_tx: &mpsc::Sender<Result<u32, String>>,
    stop_rx: &mpsc::Receiver<()>,
) {
    let host = cpal::default_host();
    let Some(device) = host.default_input_device() else {
        let _ = ready_tx.send(Err("No default microphone input device found".into()));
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
}
