//! Visual long-term Markdown Memory store (global & project `.md` files + external instruction files).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use pigu_schema::memory::{
    MemoryCategory, MemoryExternalFile, MemoryExternalSource, MemoryImportExternalInput,
    MemoryItem, MemorySaveExternalInput, MemoryScope, MemorySnapshot, MemorySnapshotInput,
    MemoryToggleInput, MemoryUpsertInput,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{HostError, HostResult};

const STATE_FILENAME: &str = "pigu-memory-state.json";
const MAX_MEMORIES: usize = 500;
const MAX_CONTENT_CHARS: usize = 32_000;
const MAX_EXTERNAL_FILE_CHARS: usize = 256_000;

/// Configuration for [`MemoryStore`].
#[derive(Debug, Clone)]
pub struct MemoryStoreConfig {
    /// Active data directory where `memories/global` and `pigu-memory-state.json` live.
    pub data_dir: PathBuf,
    /// User home directory (for `~/.claude/projects/<slug>/memory`, `~/.claude/CLAUDE.md`, etc.).
    pub home_dir: PathBuf,
    /// User config directory (for global `AGENTS.md`).
    pub config_dir: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FileFlags {
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StateFile {
    version: u32,
    files: BTreeMap<String, FileFlags>,
}

/// File-backed visual Markdown memory store.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    config: MemoryStoreConfig,
    /// Optional sanitized tenant/user isolation namespace.
    namespace: Option<String>,
}

impl MemoryStore {
    /// Creates a new memory store pointing at `config` (unscoped / single-user local mode).
    #[must_use]
    pub fn new(config: MemoryStoreConfig) -> Self {
        Self {
            config,
            namespace: None,
        }
    }

    /// Sanitizes an arbitrary tenant/user namespace into a safe filesystem path component.
    /// Returns `None` when empty or containing no valid characters.
    #[must_use]
    pub fn sanitize_namespace(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut safe = String::with_capacity(trimmed.len().min(96));
        for ch in trimmed.chars().take(96) {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                safe.push(ch);
            } else {
                safe.push('_');
            }
        }
        let collapsed = safe.trim_matches('.');
        if collapsed.is_empty() || collapsed == "." || collapsed == ".." {
            return None;
        }
        Some(collapsed.to_owned())
    }

    /// Returns a namespace-isolated view of this store where all global/project memories and
    /// state files live exclusively under `<data_dir>/namespaces/<ns>/` and host external
    /// instruction files (`~/.claude/CLAUDE.md`, `AGENTS.md`, etc.) are never exposed.
    #[must_use]
    pub fn for_namespace(&self, namespace: &str) -> Self {
        let sanitized = Self::sanitize_namespace(namespace);
        Self {
            config: self.config.clone(),
            namespace: sanitized,
        }
    }

    /// Resolves either a namespace-isolated view when `namespace` is non-empty, or `self`.
    #[must_use]
    pub fn resolve_store(&self, namespace: Option<&str>) -> Self {
        match namespace.and_then(Self::sanitize_namespace) {
            Some(ns) => Self {
                config: self.config.clone(),
                namespace: Some(ns),
            },
            None => self.clone(),
        }
    }

    /// Returns the active isolation namespace, if any.
    #[must_use]
    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    /// Computes the Claude/Pigu project slug for a directory path.
    #[must_use]
    pub fn to_project_slug(directory: &str) -> String {
        normalize_dir(directory)
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    }

    /// Returns a snapshot of visible global/project memories and discovered external instruction files.
    pub fn snapshot(
        &self,
        location_dir: &str,
        input: &MemorySnapshotInput,
    ) -> HostResult<MemorySnapshot> {
        let target_dir = match input.scope {
            Some(MemoryScope::Global) => String::new(),
            Some(MemoryScope::Project) => normalize_dir(input.directory.as_deref().unwrap_or("")),
            None => normalize_dir(input.directory.as_deref().unwrap_or(location_dir)),
        };

        let combined = self.read_store(
            (!target_dir.is_empty()).then_some(target_dir.as_str()),
            (input.scope != Some(MemoryScope::Project)).then_some(location_dir),
        );

        let items = match input.scope {
            Some(MemoryScope::Global) => combined
                .into_iter()
                .filter(|item| item.scope == MemoryScope::Global)
                .collect(),
            Some(MemoryScope::Project) => combined
                .into_iter()
                .filter(|item| {
                    item.scope == MemoryScope::Project
                        && item.directory.as_deref().is_some_and(|dir| {
                            !target_dir.is_empty() && same_or_child_dir(&target_dir, dir)
                        })
                })
                .collect(),
            None => combined,
        };

        let external_files = self.discover_external_files(
            input.scope,
            (!target_dir.is_empty()).then_some(target_dir.as_str()),
        );

        Ok(MemorySnapshot {
            items,
            project_directories: if target_dir.is_empty() {
                Vec::new()
            } else {
                vec![target_dir]
            },
            external_files,
        })
    }

    /// Creates or updates a Markdown memory file and keeps `MEMORY.md` and state flags in sync.
    pub fn upsert(&self, location_dir: &str, input: &MemoryUpsertInput) -> HostResult<MemoryItem> {
        let scope = input.scope;
        let directory = (scope == MemoryScope::Project).then(|| {
            let raw = input
                .directory
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .unwrap_or(location_dir);
            normalize_dir(raw)
        });

        let target_mem_dir = match scope {
            MemoryScope::Global => self.global_memory_dir(),
            MemoryScope::Project => self.project_memory_dir(
                directory
                    .as_deref()
                    .filter(|d| !d.is_empty())
                    .unwrap_or(location_dir),
            ),
        };
        std::fs::create_dir_all(&target_mem_dir)?;

        let mut state_map = self.read_state_map();
        let existing_by_id = input
            .id
            .as_deref()
            .and_then(|id| self.find_by_id(id, &state_map));

        let dir_items =
            read_memory_dir_items(&target_mem_dir, scope, directory.as_deref(), &state_map);

        let trimmed_title = truncate_chars(input.title.trim(), 160);
        let title = if trimmed_title.is_empty() {
            "Untitled Memory".to_owned()
        } else {
            trimmed_title
        };
        let content = truncate_chars(input.content.trim(), MAX_CONTENT_CHARS);
        let category = input
            .category
            .or_else(|| existing_by_id.as_ref().map(|item| item.category))
            .unwrap_or_else(|| {
                let sample = format!(
                    "{title}\n{}\n{content}",
                    input.description.as_deref().unwrap_or("")
                );
                infer_category(None, &sample)
            });

        let tags: Vec<String> = match &input.tags {
            Some(list) => list
                .iter()
                .map(|t| t.trim())
                .filter(|t| !t.is_empty())
                .take(12)
                .map(str::to_owned)
                .collect(),
            None => existing_by_id
                .as_ref()
                .map(|item| item.tags.clone())
                .unwrap_or_default(),
        };

        let sanitized_requested_file = input.file_name.as_deref().map(sanitize_memory_file_name);
        let existing = existing_by_id.or_else(|| {
            dir_items
                .iter()
                .find(|item| {
                    item.title.eq_ignore_ascii_case(&title)
                        || sanitized_requested_file.as_deref().is_some_and(|want| {
                            item.file_name
                                .as_deref()
                                .is_some_and(|name| name.eq_ignore_ascii_case(want))
                        })
                })
                .cloned()
        });

        let desired_file_name = sanitize_memory_file_name(
            input
                .file_name
                .as_deref()
                .or_else(|| existing.as_ref().and_then(|e| e.file_name.as_deref()))
                .unwrap_or(&title),
        );
        let dest_path = resolve_abs(&target_mem_dir.join(&desired_file_name));
        let dest_key = dest_path.display().to_string();

        if let Some(old_path_str) = existing.as_ref().and_then(|e| e.file_path.as_deref()) {
            let old_path = resolve_abs(Path::new(old_path_str));
            if old_path != dest_path && old_path.is_file() {
                let old_key = old_path.display().to_string();
                if let Some(prev_flags) = state_map.remove(&old_key) {
                    state_map.insert(dest_key.clone(), prev_flags);
                }
                let _ = std::fs::remove_file(&old_path);
            }
        }

        let next_enabled = input
            .enabled
            .or_else(|| existing.as_ref().map(|e| e.enabled))
            .unwrap_or(true);
        let next_pinned = input
            .pinned
            .or_else(|| existing.as_ref().and_then(|e| e.pinned))
            .unwrap_or(false);

        update_state_flags(
            &mut state_map,
            &dest_key,
            next_enabled,
            next_pinned,
            &tags,
            directory.as_deref(),
        );
        self.write_state_map(&state_map)?;

        let description = input
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| existing.as_ref().and_then(|e| e.description.clone()))
            .or_else(|| {
                let s = summarize_one_line(None, &content);
                (!s.is_empty()).then_some(s)
            });

        let session_id = input
            .session_id
            .clone()
            .or_else(|| existing.as_ref().and_then(|e| e.session_id.clone()));

        let markdown = format_markdown_memory_file(
            &title,
            description.as_deref(),
            category,
            session_id.as_deref(),
            &content,
        );
        std::fs::write(&dest_path, markdown)?;

        let mut refreshed =
            read_memory_dir_items(&target_mem_dir, scope, directory.as_deref(), &state_map);
        for item in &mut refreshed {
            if item.file_path.as_deref() == Some(dest_key.as_str()) {
                item.title.clone_from(&title);
                if description.is_some() {
                    item.description.clone_from(&description);
                }
            }
        }
        sync_memory_index_file(&target_mem_dir, &refreshed);

        let index_meta = IndexMeta {
            title,
            summary: description,
        };
        parse_single_memory_file(
            &dest_path,
            scope,
            directory.as_deref(),
            Some(&index_meta),
            state_map.get(&dest_key),
        )
        .ok_or_else(|| HostError::Io(std::io::Error::other("failed to re-read saved memory file")))
    }

    /// Toggles `enabled` and/or `pinned` state for an existing memory item.
    pub fn toggle(&self, input: &MemoryToggleInput) -> HostResult<Option<MemoryItem>> {
        let mut state_map = self.read_state_map();
        let Some(target) = self.find_by_id(&input.id, &state_map) else {
            return Ok(None);
        };
        let Some(file_path_str) = target.file_path.as_deref() else {
            return Ok(None);
        };
        let full_path = resolve_abs(Path::new(file_path_str));
        let full_key = full_path.display().to_string();

        let prev = state_map.get(&full_key).cloned().unwrap_or_default();
        let next_enabled = input
            .enabled
            .unwrap_or_else(|| prev.enabled.unwrap_or(target.enabled));
        let next_pinned = input
            .pinned
            .unwrap_or_else(|| prev.pinned.or(target.pinned).unwrap_or(false));
        let next_tags = prev.tags.unwrap_or_else(|| target.tags.clone());

        update_state_flags(
            &mut state_map,
            &full_key,
            next_enabled,
            next_pinned,
            &next_tags,
            target.directory.as_deref().or(prev.directory.as_deref()),
        );
        self.write_state_map(&state_map)?;

        let Some(mem_dir) = full_path.parent() else {
            return Ok(None);
        };
        let dir_items = read_memory_dir_items(
            mem_dir,
            target.scope,
            target.directory.as_deref(),
            &state_map,
        );
        sync_memory_index_file(mem_dir, &dir_items);
        Ok(dir_items.into_iter().find(|item| item.id == input.id))
    }

    /// Deletes a Markdown memory file and updates `MEMORY.md` and state flags.
    pub fn remove(&self, id: &str) -> HostResult<bool> {
        let mut state_map = self.read_state_map();
        let Some(target) = self.find_by_id(id, &state_map) else {
            return Ok(false);
        };
        let Some(file_path_str) = target.file_path.as_deref() else {
            return Ok(false);
        };
        let full_path = resolve_abs(Path::new(file_path_str));
        if !full_path.is_file() {
            return Ok(false);
        }
        let _ = std::fs::remove_file(&full_path);

        let full_key = full_path.display().to_string();
        if state_map.remove(&full_key).is_some() {
            self.write_state_map(&state_map)?;
        }

        if let Some(mem_dir) = full_path.parent() {
            let remaining = read_memory_dir_items(
                mem_dir,
                target.scope,
                target.directory.as_deref(),
                &state_map,
            );
            sync_memory_index_file(mem_dir, &remaining);
        }
        Ok(true)
    }

    /// Saves an allowed external instruction file (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`).
    pub fn save_external_file(
        &self,
        input: &MemorySaveExternalInput,
    ) -> HostResult<MemoryExternalFile> {
        let resolved = resolve_abs(Path::new(&input.path));
        let Some((source, scope)) = self.allowed_external_write(&resolved) else {
            return Err(HostError::InvalidInput {
                message: format!(
                    "Writing external file is restricted to instruction files: {}",
                    input.path
                ),
                kind: None,
                field: Some("path".into()),
            });
        };
        let bounded = truncate_chars(&input.content, MAX_EXTERNAL_FILE_CHARS);
        if let Some(parent) = resolved.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&resolved, bounded)?;

        let title = resolved
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("AGENTS.md")
            .to_owned();
        read_external_file_entry(&resolved, source, scope, None, &title, true).ok_or_else(|| {
            HostError::Io(std::io::Error::other(format!(
                "Failed to read saved file: {}",
                input.path
            )))
        })
    }

    /// Splits and imports an external Markdown file into Pigu visual memory items.
    pub fn import_external(
        &self,
        location_dir: &str,
        input: &MemoryImportExternalInput,
    ) -> HostResult<Vec<MemoryItem>> {
        let resolved = resolve_abs(Path::new(&input.path));
        if !resolved.is_file() {
            return Ok(Vec::new());
        }
        let Ok(content) = std::fs::read_to_string(&resolved) else {
            return Ok(Vec::new());
        };
        let fallback_title = resolved
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported Memory");
        let directory = (input.scope == MemoryScope::Project).then(|| {
            input
                .directory
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .map_or_else(
                    || {
                        let loc = normalize_dir(location_dir);
                        if loc.is_empty() {
                            resolved
                                .parent()
                                .map(|p| normalize_dir(&p.display().to_string()))
                                .unwrap_or_default()
                        } else {
                            loc
                        }
                    },
                    normalize_dir,
                )
        });

        let parsed =
            parse_external_markdown(&content, fallback_title, input.scope, directory.as_deref());
        let mut saved = Vec::new();
        for entry in parsed {
            let item = self.upsert(location_dir, &entry)?;
            saved.push(item);
        }
        Ok(saved)
    }

    fn namespace_root_dir(&self) -> Option<PathBuf> {
        self.namespace
            .as_deref()
            .map(|ns| self.config.data_dir.join("namespaces").join(ns))
    }

    fn state_dir(&self) -> PathBuf {
        self.namespace_root_dir()
            .unwrap_or_else(|| self.config.data_dir.clone())
    }

    fn global_memory_dir(&self) -> PathBuf {
        self.state_dir().join("memories").join("global")
    }

    fn project_memory_dir(&self, directory: &str) -> PathBuf {
        if let Some(ns_root) = self.namespace_root_dir() {
            return ns_root
                .join("memories")
                .join("projects")
                .join(Self::to_project_slug(directory));
        }
        self.config
            .home_dir
            .join(".claude")
            .join("projects")
            .join(Self::to_project_slug(directory))
            .join("memory")
    }

    fn read_state_map(&self) -> BTreeMap<String, FileFlags> {
        let state_path = self.state_dir().join(STATE_FILENAME);
        let Ok(raw) = std::fs::read_to_string(state_path) else {
            return BTreeMap::new();
        };
        serde_json::from_str::<StateFile>(&raw)
            .map(|sf| sf.files)
            .unwrap_or_default()
    }

    fn write_state_map(&self, files: &BTreeMap<String, FileFlags>) -> HostResult<()> {
        let dir = self.state_dir();
        std::fs::create_dir_all(&dir)?;
        let state_path = dir.join(STATE_FILENAME);
        let tmp_path = dir.join(format!(
            "{STATE_FILENAME}.{}.{}.tmp",
            std::process::id(),
            now_millis()
        ));
        let payload = StateFile {
            version: 1,
            files: files.clone(),
        };
        let encoded = serde_json::to_string_pretty(&payload)
            .map_err(|err| HostError::Io(std::io::Error::other(err)))?;
        std::fs::write(&tmp_path, format!("{encoded}\n"))?;
        std::fs::rename(tmp_path, state_path)?;
        Ok(())
    }

    fn read_store(&self, directory: Option<&str>, project_root: Option<&str>) -> Vec<MemoryItem> {
        let state_map = self.read_state_map();
        let mut seen = HashSet::new();
        let mut results = Vec::new();

        let mut append = |items: Vec<MemoryItem>| {
            for item in items {
                let key = item.file_path.clone().unwrap_or_else(|| item.id.clone());
                if seen.insert(key) {
                    results.push(item);
                }
            }
        };

        append(read_memory_dir_items(
            &self.global_memory_dir(),
            MemoryScope::Global,
            None,
            &state_map,
        ));
        if self.namespace.is_none() {
            append(read_memory_dir_items(
                &self.config.home_dir.join(".claude").join("memory"),
                MemoryScope::Global,
                None,
                &state_map,
            ));
        }

        if directory.is_some() || project_root.is_some() {
            for cand in resolve_candidate_project_dirs(directory.unwrap_or(""), project_root) {
                append(read_memory_dir_items(
                    &self.project_memory_dir(&cand),
                    MemoryScope::Project,
                    Some(&cand),
                    &state_map,
                ));
            }
        }

        results
    }

    fn find_by_id(&self, id: &str, state_map: &BTreeMap<String, FileFlags>) -> Option<MemoryItem> {
        if let Some(found) = read_memory_dir_items(
            &self.global_memory_dir(),
            MemoryScope::Global,
            None,
            state_map,
        )
        .into_iter()
        .find(|item| item.id == id)
        {
            return Some(found);
        }

        if let Some(ns_root) = self.namespace_root_dir() {
            let projects_root = ns_root.join("memories").join("projects");
            let Ok(entries) = std::fs::read_dir(projects_root) else {
                return None;
            };
            for entry in entries.flatten() {
                let mem_dir = entry.path();
                if let Some(found) =
                    read_memory_dir_items(&mem_dir, MemoryScope::Project, None, state_map)
                        .into_iter()
                        .find(|item| item.id == id)
                {
                    return Some(found);
                }
            }
            return None;
        }

        if let Some(found) = read_memory_dir_items(
            &self.config.home_dir.join(".claude").join("memory"),
            MemoryScope::Global,
            None,
            state_map,
        )
        .into_iter()
        .find(|item| item.id == id)
        {
            return Some(found);
        }

        let projects_root = self.config.home_dir.join(".claude").join("projects");
        let Ok(entries) = std::fs::read_dir(projects_root) else {
            return None;
        };
        for entry in entries.flatten() {
            let mem_dir = entry.path().join("memory");
            if let Some(found) =
                read_memory_dir_items(&mem_dir, MemoryScope::Project, None, state_map)
                    .into_iter()
                    .find(|item| item.id == id)
            {
                return Some(found);
            }
        }
        None
    }

    fn discover_external_files(
        &self,
        scope: Option<MemoryScope>,
        directory: Option<&str>,
    ) -> Vec<MemoryExternalFile> {
        if self.namespace.is_some() {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();

        let mut push = |entry: Option<MemoryExternalFile>| {
            if let Some(item) = entry {
                let canonical = crate::fs::canonicalize_clean(Path::new(&item.path))
                    .map_or_else(|_| item.path.clone(), |p| p.display().to_string());
                if seen.insert(canonical) {
                    out.push(item);
                }
            }
        };

        if scope != Some(MemoryScope::Project) {
            push(read_external_file_entry(
                &self.config.config_dir.join("AGENTS.md"),
                MemoryExternalSource::AgentsMd,
                MemoryScope::Global,
                None,
                "Global AGENTS.md",
                true,
            ));
            push(read_external_file_entry(
                &self.config.home_dir.join(".claude").join("CLAUDE.md"),
                MemoryExternalSource::ClaudeMd,
                MemoryScope::Global,
                None,
                "Global CLAUDE.md",
                true,
            ));
            push(read_external_file_entry(
                &self.config.home_dir.join(".gemini").join("GEMINI.md"),
                MemoryExternalSource::GeminiMd,
                MemoryScope::Global,
                None,
                "Global GEMINI.md",
                true,
            ));
        }

        if scope != Some(MemoryScope::Global)
            && let Some(dir) = directory.map(normalize_dir).filter(|d| !d.is_empty())
        {
            let dir_path = PathBuf::from(&dir);
            let label = dir_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&dir);
            push(read_external_file_entry(
                &dir_path.join("AGENTS.md"),
                MemoryExternalSource::AgentsMd,
                MemoryScope::Project,
                Some(&dir),
                &format!("{label} / AGENTS.md"),
                true,
            ));
            push(read_external_file_entry(
                &dir_path.join("CLAUDE.md"),
                MemoryExternalSource::ClaudeMd,
                MemoryScope::Project,
                Some(&dir),
                &format!("{label} / CLAUDE.md"),
                true,
            ));
        }

        out
    }

    fn allowed_external_write(
        &self,
        resolved: &Path,
    ) -> Option<(MemoryExternalSource, MemoryScope)> {
        if resolved == resolve_abs(&self.config.config_dir.join("AGENTS.md")) {
            return Some((MemoryExternalSource::AgentsMd, MemoryScope::Global));
        }
        if resolved == resolve_abs(&self.config.home_dir.join(".claude").join("CLAUDE.md")) {
            return Some((MemoryExternalSource::ClaudeMd, MemoryScope::Global));
        }
        if resolved == resolve_abs(&self.config.home_dir.join(".gemini").join("GEMINI.md")) {
            return Some((MemoryExternalSource::GeminiMd, MemoryScope::Global));
        }
        match resolved.file_name().and_then(|n| n.to_str()) {
            Some("AGENTS.md") => Some((MemoryExternalSource::AgentsMd, MemoryScope::Project)),
            Some("CLAUDE.md") => Some((MemoryExternalSource::ClaudeMd, MemoryScope::Project)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct IndexMeta {
    title: String,
    summary: Option<String>,
}

fn update_state_flags(
    state_map: &mut BTreeMap<String, FileFlags>,
    key: &str,
    enabled: bool,
    pinned: bool,
    tags: &[String],
    directory: Option<&str>,
) {
    let dir_opt = directory.map(normalize_dir).filter(|d| !d.is_empty());
    if !enabled || pinned || !tags.is_empty() || dir_opt.is_some() {
        state_map.insert(
            key.to_owned(),
            FileFlags {
                enabled: (!enabled).then_some(false),
                pinned: pinned.then_some(true),
                tags: (!tags.is_empty()).then(|| tags.to_vec()),
                directory: dir_opt,
            },
        );
    } else {
        state_map.remove(key);
    }
}

fn read_memory_dir_items(
    dir: &Path,
    scope: MemoryScope,
    directory: Option<&str>,
    state_map: &BTreeMap<String, FileFlags>,
) -> Vec<MemoryItem> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read_dir
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.to_ascii_lowercase().ends_with(".md") && !name.eq_ignore_ascii_case("MEMORY.md")
        })
        .collect();
    names.sort();
    names.truncate(MAX_MEMORIES);

    let index_links = read_memory_index_links(dir);
    let mut items = Vec::new();
    for name in names {
        let full = resolve_abs(&dir.join(&name));
        let key = full.display().to_string();
        if let Some(item) = parse_single_memory_file(
            &full,
            scope,
            directory,
            index_links.get(&name),
            state_map.get(&key),
        ) {
            items.push(item);
        }
    }
    items
}

fn read_memory_index_links(dir: &Path) -> HashMap<String, IndexMeta> {
    let mut map = HashMap::new();
    let Ok(raw) = std::fs::read_to_string(dir.join("MEMORY.md")) else {
        return map;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("- [") else {
            continue;
        };
        let Some((title, after_bracket)) = rest.split_once("](") else {
            continue;
        };
        let Some((target, tail)) = after_bracket.split_once(')') else {
            continue;
        };
        if !target.to_ascii_lowercase().ends_with(".md") {
            continue;
        }
        let file_key = Path::new(target.trim())
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(target.trim())
            .to_owned();
        let summary = tail.trim().trim_start_matches(['—', '–', '-', ' ']).trim();
        map.insert(
            file_key,
            IndexMeta {
                title: title.trim().to_owned(),
                summary: (!summary.is_empty()).then(|| summary.to_owned()),
            },
        );
    }
    map
}

fn sync_memory_index_file(dir: &Path, items: &[MemoryItem]) {
    if !dir.is_dir() {
        return;
    }
    let index_path = dir.join("MEMORY.md");
    let enabled: Vec<&MemoryItem> = items
        .iter()
        .filter(|item| item.enabled && item.file_name.is_some())
        .collect();
    if enabled.is_empty() {
        let _ = std::fs::remove_file(index_path);
        return;
    }
    let lines: Vec<String> = enabled
        .iter()
        .filter_map(|item| {
            let file_name = item.file_name.as_deref()?;
            let summary = summarize_one_line(item.description.as_deref(), &item.content);
            if summary.is_empty() {
                Some(format!("- [{}]({file_name})", item.title))
            } else {
                Some(format!("- [{}]({file_name}) — {summary}", item.title))
            }
        })
        .collect();
    let _ = std::fs::write(index_path, format!("{}\n", lines.join("\n")));
}

fn parse_single_memory_file(
    file_path: &Path,
    scope: MemoryScope,
    directory: Option<&str>,
    index_meta: Option<&IndexMeta>,
    flags: Option<&FileFlags>,
) -> Option<MemoryItem> {
    let meta = std::fs::metadata(file_path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(file_path).ok()?;
    let file_name = file_path.file_name()?.to_str()?.to_owned();
    let stem = file_path.file_stem()?.to_str()?.to_owned();

    let (meta_raw, body) = split_memory_frontmatter(raw.trim());
    let parsed_name = extract_fm_field(meta_raw, "name");
    let parsed_desc = extract_fm_field(meta_raw, "description");
    let parsed_type = extract_fm_field(meta_raw, "type");
    let parsed_session = extract_fm_field(meta_raw, "originSessionId");

    let title_src = index_meta
        .map(|m| m.title.as_str())
        .or(parsed_name.as_deref())
        .unwrap_or(&stem);
    let title = truncate_chars(title_src, 160);
    let description = parsed_desc.or_else(|| index_meta.and_then(|m| m.summary.clone()));
    let content_src = if !body.is_empty() {
        body
    } else if let Some(d) = description.as_deref() {
        d
    } else {
        &title
    };
    let content = truncate_chars(content_src, MAX_CONTENT_CHARS);
    let category = infer_category(
        parsed_type.as_deref(),
        &format!(
            "{title}\n{}\n{content}",
            description.as_deref().unwrap_or("")
        ),
    );

    let mtime = system_time_to_millis(meta.modified().ok());
    let ctime = meta
        .created()
        .ok()
        .map_or(mtime, |t| system_time_to_millis(Some(t)));
    let abs_path = resolve_abs(file_path);

    Some(MemoryItem {
        id: make_memory_id_from_path(&abs_path),
        scope,
        directory: (scope == MemoryScope::Project)
            .then(|| {
                directory
                    .map(normalize_dir)
                    .filter(|d| !d.is_empty())
                    .or_else(|| {
                        flags
                            .and_then(|f| f.directory.as_deref())
                            .map(normalize_dir)
                            .filter(|d| !d.is_empty())
                    })
            })
            .flatten(),
        file_name: Some(file_name),
        file_path: Some(abs_path.display().to_string()),
        title,
        description,
        content,
        category,
        tags: flags.and_then(|f| f.tags.clone()).unwrap_or_default(),
        enabled: flags.and_then(|f| f.enabled).unwrap_or(true),
        pinned: flags.and_then(|f| f.pinned).filter(|&p| p),
        source: parsed_session.as_ref().map(|_| "ai".to_owned()),
        session_id: parsed_session,
        created_at: ctime,
        updated_at: mtime,
    })
}

fn read_external_file_entry(
    file_path: &Path,
    source: MemoryExternalSource,
    scope: MemoryScope,
    directory: Option<&str>,
    title: &str,
    writable: bool,
) -> Option<MemoryExternalFile> {
    let meta = std::fs::metadata(file_path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(file_path).ok()?;
    let path_str = file_path.display().to_string();
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(path_str.as_bytes());
    let id = format!("ext_{}", encoded.chars().take(24).collect::<String>());
    Some(MemoryExternalFile {
        id,
        source,
        scope,
        directory: directory.map(normalize_dir).filter(|d| !d.is_empty()),
        title: title.to_owned(),
        path: path_str,
        content: truncate_chars(&raw, MAX_EXTERNAL_FILE_CHARS),
        writable,
        updated_at: system_time_to_millis(meta.modified().ok()),
    })
}

fn parse_external_markdown(
    content: &str,
    fallback_title: &str,
    scope: MemoryScope,
    directory: Option<&str>,
) -> Vec<MemoryUpsertInput> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let (meta_raw, body) = split_memory_frontmatter(trimmed);
    if !meta_raw.is_empty() {
        if body.is_empty() {
            return Vec::new();
        }
        let name = extract_fm_field(meta_raw, "name");
        let desc = extract_fm_field(meta_raw, "description");
        let kind = extract_fm_field(meta_raw, "type");
        let title = truncate_chars(
            name.as_deref()
                .or(desc.as_deref())
                .unwrap_or(fallback_title),
            120,
        );
        let full_body = match (desc.as_deref(), name.as_deref()) {
            (Some(d), Some(_)) => format!("{d}\n\n{body}"),
            _ => body.to_owned(),
        };
        let category = infer_category(kind.as_deref(), &format!("{title}\n{full_body}"));
        return vec![MemoryUpsertInput {
            id: None,
            scope,
            directory: directory.map(str::to_owned),
            file_name: None,
            title,
            description: desc,
            content: truncate_chars(&full_body, MAX_CONTENT_CHARS),
            category: Some(category),
            tags: Some(vec!["imported".into()]),
            enabled: Some(true),
            pinned: None,
            source: Some("imported".into()),
            session_id: None,
            namespace: None,
        }];
    }

    let mut sections: Vec<(String, Vec<&str>)> = Vec::new();
    let mut cur_title = fallback_title.to_owned();
    let mut cur_lines: Vec<&str> = Vec::new();

    for line in trimmed.lines() {
        let stripped = line.trim_start();
        if let Some(heading) = stripped
            .strip_prefix("### ")
            .or_else(|| stripped.strip_prefix("## "))
            .or_else(|| stripped.strip_prefix("# "))
        {
            if !cur_lines.join("\n").trim().is_empty() {
                sections.push((cur_title, cur_lines));
                cur_lines = Vec::new();
            }
            cur_title = truncate_chars(heading.trim(), 120);
            continue;
        }
        cur_lines.push(line);
    }
    if !cur_lines.join("\n").trim().is_empty() {
        sections.push((cur_title, cur_lines));
    }

    sections
        .into_iter()
        .take(25)
        .enumerate()
        .map(|(idx, (sec_title, lines))| {
            let body = truncate_chars(lines.join("\n").trim(), MAX_CONTENT_CHARS);
            let title = if sec_title.is_empty() {
                format!("{fallback_title} #{}", idx + 1)
            } else {
                sec_title
            };
            let cat = infer_category(None, &format!("{title}\n{body}"));
            MemoryUpsertInput {
                id: None,
                scope,
                directory: directory.map(str::to_owned),
                file_name: None,
                title,
                description: None,
                content: body,
                category: Some(cat),
                tags: Some(vec!["imported".into()]),
                enabled: Some(true),
                pinned: None,
                source: Some("imported".into()),
                session_id: None,
                namespace: None,
            }
        })
        .collect()
}

fn format_markdown_memory_file(
    name: &str,
    description: Option<&str>,
    category: MemoryCategory,
    session_id: Option<&str>,
    content: &str,
) -> String {
    let clean_name = name.replace(['\r', '\n'], " ");
    let clean_desc = summarize_one_line(description, content).replace('"', "\\\"");
    let mut lines = vec!["---".to_owned(), format!("name: {}", clean_name.trim())];
    if !clean_desc.is_empty() {
        lines.push(format!("description: \"{clean_desc}\""));
    }
    lines.push("metadata:".to_owned());
    lines.push("  node_type: memory".to_owned());
    lines.push(format!("  type: {}", category_to_fm_type(category)));
    if let Some(sid) = session_id {
        lines.push(format!("  originSessionId: {sid}"));
    }
    lines.push("---".to_owned());
    lines.push(String::new());
    lines.push(content.trim().to_owned());
    lines.push(String::new());
    lines.join("\n")
}

fn category_to_fm_type(category: MemoryCategory) -> &'static str {
    match category {
        MemoryCategory::Preference => "feedback",
        MemoryCategory::Reference => "reference",
        MemoryCategory::Architecture => "architecture",
        MemoryCategory::Convention => "convention",
        MemoryCategory::Context => "project",
    }
}

fn infer_category(raw_type: Option<&str>, text: &str) -> MemoryCategory {
    let kind = raw_type.unwrap_or("").to_ascii_lowercase();
    if kind.contains("pref") || kind.contains("user") || kind.contains("feedback") {
        return MemoryCategory::Preference;
    }
    if kind.contains("arch") {
        return MemoryCategory::Architecture;
    }
    if kind.contains("conv") || kind.contains("style") || kind.contains("rule") {
        return MemoryCategory::Convention;
    }
    if kind.contains("ref") || kind.contains("quirk") {
        return MemoryCategory::Reference;
    }
    if kind.contains("proj") || kind.contains("context") {
        return MemoryCategory::Context;
    }

    let sample = text.to_lowercase();
    if ["architecture", "schema", "layer", "架构", "依赖", "数据流"]
        .iter()
        .any(|k| sample.contains(k))
    {
        return MemoryCategory::Architecture;
    }
    if ["lint", "test", "commit", "branch", "规范", "测试", "命名"]
        .iter()
        .any(|k| sample.contains(k))
    {
        return MemoryCategory::Convention;
    }
    if [
        "endpoint", "port", "api", "ssh", "url", "踩坑", "报错", "价格", "token",
    ]
    .iter()
    .any(|k| sample.contains(k))
    {
        return MemoryCategory::Reference;
    }
    if ["prefer", "不要", "禁止", "习惯", "风格", "always", "never"]
        .iter()
        .any(|k| sample.contains(k))
    {
        return MemoryCategory::Preference;
    }
    MemoryCategory::Context
}

fn split_memory_frontmatter(raw: &str) -> (&str, &str) {
    let Some(rest) = raw
        .strip_prefix("---\r\n")
        .or_else(|| raw.strip_prefix("---\n"))
    else {
        return ("", raw);
    };
    let mut offset = 0_usize;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return (&rest[..offset], rest[offset + line.len()..].trim());
        }
        offset += line.len();
    }
    ("", raw)
}

fn extract_fm_field(meta_raw: &str, key: &str) -> Option<String> {
    for line in meta_raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&format!("{key}:")) {
            let val = rest.trim().trim_matches(['"', '\'']).trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

fn summarize_one_line(description: Option<&str>, content: &str) -> String {
    let first = description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| content.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("");
    let cleaned = first
        .trim_start_matches('#')
        .trim_start()
        .trim_start_matches(['-', '*'])
        .trim_start();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, 140)
}

fn sanitize_memory_file_name(raw: &str) -> String {
    let without_ext = raw
        .trim()
        .strip_suffix(".md")
        .or_else(|| raw.trim().strip_suffix(".MD"))
        .unwrap_or_else(|| raw.trim());
    let mut out = String::new();
    let mut last_dash = false;
    for ch in without_ext.chars() {
        let bad = matches!(
            ch,
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
        ) || ch.is_whitespace();
        if bad {
            if !last_dash {
                out.push('-');
                last_dash = true;
            }
        } else {
            out.push(ch);
            last_dash = ch == '-';
        }
    }
    let trimmed = out.trim_matches(['.', '-']);
    let bounded = truncate_chars(trimmed, 80);
    if bounded.is_empty() {
        format!("memory-{}.md", now_millis())
    } else if bounded.eq_ignore_ascii_case("MEMORY") {
        "memory-note.md".into()
    } else {
        format!("{bounded}.md")
    }
}

fn make_memory_id_from_path(abs_path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(abs_path.display().to_string().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("mem_{}", &digest[..14])
}

fn resolve_candidate_project_dirs(directory: &str, project_root: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |dir: Option<&str>| {
        if let Some(raw) = dir {
            let norm = normalize_dir(raw);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    };
    push(project_root);
    push(Some(directory));

    let mut cursor = PathBuf::from(normalize_dir(directory));
    for _ in 0..6 {
        let Some(parent) = cursor.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == cursor || parent == Path::new("/") {
            break;
        }
        let s = normalize_dir(&parent.display().to_string());
        if s.len() <= 3 && s.ends_with(':') {
            break;
        }
        push(Some(&s));
        cursor = parent;
    }
    out
}

fn normalize_dir(dir: &str) -> String {
    let trimmed = dir.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        dir.trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn same_or_child_dir(candidate: &str, base: &str) -> bool {
    let left = normalize_dir(candidate);
    let right = normalize_dir(base);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    let sep = if right.contains('\\') { '\\' } else { '/' };
    left.starts_with(&format!("{right}{sep}")) || right.starts_with(&format!("{left}{sep}"))
}

fn resolve_abs(path: &Path) -> PathBuf {
    crate::fs::canonicalize_clean(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            crate::fs::strip_windows_verbatim_path(path.to_path_buf())
        } else {
            std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
        }
    })
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    input.chars().take(max_chars).collect()
}

fn system_time_to_millis(time: Option<SystemTime>) -> i64 {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn now_millis() -> i64 {
    system_time_to_millis(Some(SystemTime::now()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn memory_store_upsert_toggle_snapshot_remove_round_trip() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let data = dir.path().join("data");
        let config = dir.path().join("config");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("AGENTS.md"), "# Repo Rules\n").unwrap();

        let store = MemoryStore::new(MemoryStoreConfig {
            data_dir: data,
            home_dir: home,
            config_dir: config,
        });
        let repo_str = repo.display().to_string();

        let saved = store
            .upsert(
                &repo_str,
                &MemoryUpsertInput {
                    id: None,
                    scope: MemoryScope::Project,
                    directory: Some(repo_str.clone()),
                    file_name: None,
                    title: "Use cargo clippy lint".into(),
                    description: None,
                    content: "Run cargo clippy -D warnings lint checks before finishing.".into(),
                    category: None,
                    tags: Some(vec!["rust".into()]),
                    enabled: Some(true),
                    pinned: Some(true),
                    source: None,
                    session_id: None,
                    namespace: None,
                },
            )
            .unwrap();
        assert!(saved.id.starts_with("mem_"));
        assert_eq!(saved.category, MemoryCategory::Convention);
        assert_eq!(saved.pinned, Some(true));

        let snap = store
            .snapshot(&repo_str, &MemorySnapshotInput::default())
            .unwrap();
        assert_eq!(snap.items.len(), 1);
        assert_eq!(snap.external_files.len(), 1);

        let toggled = store
            .toggle(&MemoryToggleInput {
                id: saved.id.clone(),
                enabled: Some(false),
                pinned: Some(false),
                namespace: None,
            })
            .unwrap()
            .unwrap();
        assert!(!toggled.enabled);

        assert!(store.remove(&saved.id).unwrap());
        let after = store
            .snapshot(&repo_str, &MemorySnapshotInput::default())
            .unwrap();
        assert_eq!(after.items.len(), 0);
    }

    #[test]
    fn namespace_isolation_prevents_cross_tenant_and_host_leakage() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let data = dir.path().join("data");
        let config = dir.path().join("config");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("AGENTS.md"), "# Host Secret Instructions\n").unwrap();

        let root = MemoryStore::new(MemoryStoreConfig {
            data_dir: data,
            home_dir: home,
            config_dir: config,
        });
        let repo_str = repo.display().to_string();

        let alice = root.for_namespace("user_alice");
        let bob = root.for_namespace("user_bob");

        let alice_mem = alice
            .upsert(
                &repo_str,
                &MemoryUpsertInput {
                    id: None,
                    scope: MemoryScope::Global,
                    directory: None,
                    file_name: None,
                    title: "Alice preference".into(),
                    description: None,
                    content: "Alice prefers concise bullet replies.".into(),
                    category: Some(MemoryCategory::Preference),
                    tags: None,
                    enabled: Some(true),
                    pinned: None,
                    source: Some("ai".into()),
                    session_id: None,
                    namespace: Some("user_alice".into()),
                },
            )
            .unwrap();

        let alice_snap = alice
            .snapshot(&repo_str, &MemorySnapshotInput::default())
            .unwrap();
        assert_eq!(alice_snap.items.len(), 1);
        assert_eq!(
            alice_snap.external_files.len(),
            0,
            "namespaced store must never leak host external instruction files"
        );

        let bob_snap = bob
            .snapshot(&repo_str, &MemorySnapshotInput::default())
            .unwrap();
        assert_eq!(bob_snap.items.len(), 0);
        assert_eq!(bob_snap.external_files.len(), 0);

        // Cross-tenant delete must fail cleanly
        assert!(!bob.remove(&alice_mem.id).unwrap());
        assert!(alice.remove(&alice_mem.id).unwrap());
    }
}
