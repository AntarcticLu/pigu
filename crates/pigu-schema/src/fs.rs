//! Filesystem browsing, search, and write schemas.

use serde::{Deserialize, Serialize};

/// Entry type for `fs.list` and `fs.find`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FsEntryType {
    /// Regular file.
    File,
    /// Directory.
    Directory,
}

/// One filesystem entry relative to the requested location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEntry {
    /// Relative path (directories end with the platform separator `/`).
    pub path: String,
    /// Entry kind.
    #[serde(rename = "type")]
    pub kind: FsEntryType,
}

/// Result payload returned by `POST /api/experimental/fs/write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsWriteResult {
    /// Resolved absolute path of the written file.
    pub path: String,
}

/// Input parameters for `fs.find`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FsFindInput {
    /// Fuzzy query string.
    pub query: String,
    /// Optional entry type filter.
    #[serde(rename = "type")]
    pub kind: Option<FsEntryType>,
    /// Maximum number of entries returned.
    pub limit: Option<usize>,
}
