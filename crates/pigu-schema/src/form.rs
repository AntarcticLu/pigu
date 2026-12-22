//! Interactive session forms / clarifying question schemas.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Lifecycle state of an interactive form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormStatus {
    /// Waiting for user answer.
    Pending,
    /// User submitted an answer.
    Replied,
    /// Form was cancelled or session interrupted.
    Cancelled,
}

/// Selectable choice inside a form field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormFieldOption {
    /// Option value submitted when selected.
    pub value: String,
    /// Human-readable display label.
    pub label: String,
    /// Optional explanatory description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One question or input field within an interactive form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormField {
    /// Field key identifier.
    pub name: String,
    /// Prompt/question label shown to the user.
    pub label: String,
    /// Field widget kind (`"text"`, `"select"`, `"multiselect"`, `"confirm"`).
    #[serde(rename = "type", default = "default_text_kind")]
    pub field_type: String,
    /// Optional longer description/help text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether an answer is required.
    #[serde(default)]
    pub required: bool,
    /// Selectable options when `field_type` is `"select"` or `"multiselect"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<FormFieldOption>,
    /// Optional default value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

fn default_text_kind() -> String {
    "text".to_owned()
}

/// Interactive form summary and detail returned by `/api/form` and `/api/session/{id}/form`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormInfo {
    /// Unique form ID (`form_...`).
    pub id: String,
    /// Owning session ID.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Form title/header.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional intro description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Current lifecycle state.
    pub status: FormStatus,
    /// Questions / fields presented to the user.
    pub fields: Vec<FormField>,
    /// Submitted answers once `status == FormStatus::Replied`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<Value>,
    /// Optional source metadata (e.g. tool call ID).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
    /// Creation timestamp (Unix ms).
    pub created: i64,
    /// Settlement timestamp (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled: Option<i64>,
}

/// Request body for `POST /api/session/{sessionID}/form`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormCreateInput {
    /// Optional form title.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional form description.
    #[serde(default)]
    pub description: Option<String>,
    /// Form fields.
    pub fields: Vec<FormField>,
    /// Optional source metadata.
    #[serde(default)]
    pub source: Option<Value>,
}

/// Request body for `POST /api/session/{sessionID}/form/{formID}/reply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormReplyInput {
    /// Map of field name -> answer value.
    pub answers: Value,
}
