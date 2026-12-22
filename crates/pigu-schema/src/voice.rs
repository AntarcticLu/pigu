//! Voice transcription & multimodal speech configuration schemas.

use serde::{Deserialize, Serialize};

/// Voice model descriptor returned by `GET /api/experimental/voice/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceModelInfo {
    /// Model ID (e.g. `"whisper-1"`, `"gpt-4o-mini-transcribe"`).
    pub id: String,
    /// Provider ID supplying this voice model.
    #[serde(rename = "providerID")]
    pub provider_id: String,
    /// Human-readable display name.
    pub name: String,
}

/// Request payload for `POST /api/experimental/voice/session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceSessionInput {
    /// Optional preferred provider ID.
    #[serde(rename = "providerID", default)]
    pub provider_id: Option<String>,
    /// Optional preferred model ID.
    #[serde(rename = "modelID", default)]
    pub model_id: Option<String>,
    /// Optional BCP-47 language hint (e.g. `"zh"`, `"en"`).
    #[serde(default)]
    pub language: Option<String>,
}

/// Transport description returned by `POST /api/experimental/voice/session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceTransportInfo {
    /// Transport mode (`"http-transcribe"` or `"realtime"`).
    pub mode: String,
    /// Target transcription endpoint URL.
    pub url: String,
    /// Selected provider ID.
    #[serde(rename = "providerID")]
    pub provider_id: String,
    /// Selected model ID.
    #[serde(rename = "modelID")]
    pub model_id: String,
}

/// Result returned by server-side audio transcription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceTranscribeResult {
    /// Transcribed plain text.
    pub text: String,
    /// Optional detected language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}
