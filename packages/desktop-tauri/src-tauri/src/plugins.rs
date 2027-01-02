//! External GUI plugin discovery and dynamic loading for Pigu's plugin host.
//!
//! Scans external plugin directories (`$PIGU_PLUGINS_DIR`, `~/.config/pigu/plugins/`, and
//! `~/.config/opencode/plugins/`), validates manifests and entry bundles with path-traversal
//! protection, computes deterministic content revisions for hot reload, and merges enable/disable
//! flags from `DesktopStorage`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};
#[cfg(not(target_os = "android"))]
use tauri_plugin_dialog::DialogExt;
use tracing::warn;
use url::Url;
use uuid::Uuid;
use zip::ZipArchive;

use crate::AppState;
use crate::error::{DesktopError, DesktopResult};
use crate::storage::DesktopStorage;

/// Maximum GUI bundle size accepted from disk or network (16 MiB).
const MAX_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum plugin archive size accepted for `.zip` / `.p3` installation (64 MiB, supports bundled binaries).
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum uncompressed total bytes read from a plugin archive (128 MiB).
const MAX_ARCHIVE_UNCOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum size per bundled helper binary under `bin/` (64 MiB).
const MAX_BUNDLED_BIN_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of bundled helper binaries under `bin/`.
const MAX_BUNDLED_BINS: usize = 8;
/// Maximum number of entries accepted inside a plugin archive.
const MAX_ARCHIVE_ENTRIES: usize = 256;
/// Maximum number of bundled skill markdown files copied alongside a plugin.
const MAX_BUNDLED_SKILLS: usize = 64;
/// Maximum size per bundled skill markdown file (256 KiB).
const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;
/// Maximum plugin manifest size accepted from network (256 KiB).
const MAX_MANIFEST_BYTES: usize = 256 * 1024;
/// Maximum plugin catalog JSON size accepted from network (1 MiB).
const MAX_CATALOG_BYTES: usize = 1024 * 1024;
/// Official built-in P3 Plugin Developer Skill embedded directly from `pigu-pty`.
const P3_DEV_SKILL_MARKDOWN: &str =
    include_str!("../../../../crates/pigu-pty/src/p3_plugin_dev.md");
/// Storage namespace for generic plugin installer settings (e.g. configured catalog URL).
const PLUGIN_SETTINGS_NS: &str = "pigu.plugins";
/// Storage key for the optional plugin catalog URL.
const CATALOG_URL_KEY: &str = "catalogUrl";

/// Built-in plugin IDs shipped with Pigu (mirrors `packages/gui-plugins/src/renderer.ts` plus
/// reserved core namespaces). External plugins cannot claim or nest under these IDs.
const BUILTIN_PLUGIN_IDS: &[&str] = &[
    "opencode",
    "pigu",
    "context",
    "btw",
    "debug",
    "terminal",
    "file",
    "review",
    "details",
    "browser",
    "pairing",
    "updater",
    "ssh",
    "wsl",
    "microsoft-office",
    "sources",
    "goal",
    "sandbox",
    "subagent",
    "swarm",
];

/// On-disk or remote plugin manifest (`plugin.json` or `manifest.json`).
#[derive(Debug, Clone, Deserialize, Serialize)]
struct PluginManifest {
    /// Plugin identifier (defaults to directory name when omitted).
    id: Option<String>,
    /// Optional human-readable display name.
    name: Option<String>,
    /// Optional semantic version string (e.g. `"1.2.1"`).
    version: Option<String>,
    /// Optional short summary shown in Settings › Extensions › Plugins.
    description: Option<String>,
    /// Optional author or organization name.
    author: Option<String>,
    /// Optional homepage or repository URL.
    homepage: Option<String>,
    /// Relative path to the `CommonJS` GUI bundle (defaults to `gui.js`).
    entry: Option<String>,
    /// Alternative relative path key mirroring `package.json` conventions.
    gui: Option<String>,
    /// Optional remote manifest URL recorded for one-click update checks.
    #[serde(rename = "manifestUrl")]
    manifest_url: Option<String>,
    /// Optional explicit remote bundle URL (defaults to `entry` resolved against `manifestUrl`).
    #[serde(rename = "bundleUrl")]
    bundle_url: Option<String>,
    /// Optional lowercase hex SHA-256 digest of the GUI bundle for integrity verification.
    sha256: Option<String>,
    /// Optional OS allowlist (`macos`, `windows`, `linux`).
    os: Option<Vec<String>>,
    /// Arbitrary JSON options forwarded to the plugin as `ctx.options`.
    options: Option<Map<String, Value>>,
    /// Optional MCP server metadata declared alongside the GUI plugin.
    mcp: Option<Value>,
}

/// Discovered external plugin snapshot used to build `PluginGuis` and `PluginList` RPC replies.
#[derive(Debug, Clone)]
pub(crate) struct DiscoveredPlugin {
    /// Plugin identifier.
    pub(crate) id: String,
    /// Optional human-readable display name.
    pub(crate) name: Option<String>,
    /// Optional semantic version string.
    pub(crate) version: Option<String>,
    /// Optional plugin description.
    pub(crate) description: Option<String>,
    /// Optional remote manifest URL for update checks.
    pub(crate) manifest_url: Option<String>,
    /// SHA-256 hex digest of the loaded bundle bytes, if read.
    pub(crate) bundle_sha256: Option<String>,
    /// Whether this plugin ID collides with a reserved built-in ID.
    pub(crate) reserved: bool,
    /// Whether this plugin's `os` declaration excludes the current OS.
    pub(crate) unsupported: bool,
    /// Whether the plugin also declares a server/MCP companion part.
    pub(crate) has_server: bool,
    /// Content hash revision (changes whenever manifest or bundle bytes change).
    pub(crate) revision: String,
    /// Loaded `CommonJS` bundle source code, when readable and supported.
    pub(crate) code: Option<String>,
    /// JSON options passed as `ctx.options`.
    pub(crate) options: Map<String, Value>,
    /// Load/validation error message if bundle reading failed.
    pub(crate) error: Option<String>,
}

/// Serialized `PluginGuis` RPC payload matching `packages/desktop/src/shared/ipc-rpc/plugins.ts`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct PluginGuisPayload {
    /// Active external GUI bundles for the window host to evaluate.
    pub(crate) plugins: Vec<BridgePluginGui>,
    /// External plugin IDs rejected because a built-in owns the namespace.
    pub(crate) reserved: Vec<String>,
}

/// Single plugin bundle payload for `BridgePluginGui`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct BridgePluginGui {
    /// Plugin identifier.
    pub(crate) id: String,
    /// Content hash revision; changing it triggers window-side re-evaluation.
    pub(crate) revision: String,
    /// `CommonJS` bundle source code.
    pub(crate) code: String,
    /// Plugin options exposed via `ctx.options`.
    pub(crate) options: Map<String, Value>,
}

/// Resolves the ordered list of external plugin directories scanned by Pigu.
#[must_use]
pub(crate) fn default_plugin_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(override_dir) = std::env::var_os("PIGU_PLUGINS_DIR")
        && !override_dir.is_empty()
    {
        roots.push(PathBuf::from(override_dir));
    }

    if let Some(config_base) = resolve_config_base_dir() {
        roots.push(config_base.join("pigu").join("plugins"));
        roots.push(config_base.join("opencode").join("plugins"));
    }

    roots
}

fn resolve_config_base_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg));
    }
    crate::resolve_user_home_dir().map(|home| home.join(".config"))
}

/// Checks whether an external plugin ID is available (not colliding with or nested under a built-in).
#[must_use]
pub(crate) fn plugin_id_available(id: &str) -> bool {
    if id.is_empty() || id.len() > 256 {
        return false;
    }
    BUILTIN_PLUGIN_IDS.iter().all(|taken| {
        id != *taken
            && !id.starts_with(&format!("{taken}."))
            && !taken.starts_with(&format!("{id}."))
    })
}

/// Returns the current operating system identifier matching `@opencode/plugin/gui` (`macos`/`windows`/`linux`).
#[must_use]
pub(crate) const fn current_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Discovers external GUI plugins across the provided root directories.
#[must_use]
pub(crate) fn discover_plugins_in_roots(roots: &[PathBuf]) -> Vec<DiscoveredPlugin> {
    let mut by_id: BTreeMap<String, DiscoveredPlugin> = BTreeMap::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut child_dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        child_dirs.sort();

        for dir in child_dirs {
            if let Some(plugin) = load_plugin_dir(&dir) {
                by_id.entry(plugin.id.clone()).or_insert(plugin);
            }
        }
    }

    by_id.into_values().collect()
}

fn load_plugin_dir(dir: &Path) -> Option<DiscoveredPlugin> {
    let manifest_path = ["plugin.json", "manifest.json"]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())?;

    let dir_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();

    let manifest_raw = match std::fs::read_to_string(&manifest_path) {
        Ok(raw) => raw,
        Err(err) => {
            warn!(path = %manifest_path.display(), "failed reading plugin manifest: {err}");
            return Some(DiscoveredPlugin {
                id: dir_name,
                name: None,
                version: None,
                description: None,
                manifest_url: None,
                bundle_sha256: None,
                reserved: false,
                unsupported: false,
                has_server: false,
                revision: String::new(),
                code: None,
                options: Map::new(),
                error: Some(format!("Failed to read plugin manifest: {err}")),
            });
        }
    };

    let manifest: PluginManifest = match serde_json::from_str(&manifest_raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            warn!(path = %manifest_path.display(), "invalid plugin manifest JSON: {err}");
            return Some(DiscoveredPlugin {
                id: dir_name,
                name: None,
                version: None,
                description: None,
                manifest_url: None,
                bundle_sha256: None,
                reserved: false,
                unsupported: false,
                has_server: false,
                revision: String::new(),
                code: None,
                options: Map::new(),
                error: Some(format!("Invalid plugin manifest JSON: {err}")),
            });
        }
    };

    let name = clean_opt_str(manifest.name.as_deref());
    let version = clean_opt_str(manifest.version.as_deref());
    let description = clean_opt_str(manifest.description.as_deref());
    let manifest_url = clean_opt_str(manifest.manifest_url.as_deref());

    let id = manifest
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(dir_name, str::to_owned);

    if !is_valid_plugin_id(&id) {
        return Some(DiscoveredPlugin {
            id,
            name,
            version,
            description,
            manifest_url,
            bundle_sha256: None,
            reserved: false,
            unsupported: false,
            has_server: manifest.mcp.is_some(),
            revision: String::new(),
            code: None,
            options: manifest.options.unwrap_or_default(),
            error: Some("Invalid plugin id: use 1-256 characters from [a-zA-Z0-9._-]".to_owned()),
        });
    }

    let reserved = !plugin_id_available(&id);
    let unsupported = manifest.os.as_ref().is_some_and(|allowed| {
        !allowed
            .iter()
            .any(|os| os.eq_ignore_ascii_case(current_os()))
    });
    let has_server = manifest.mcp.is_some();
    let options = manifest.options.unwrap_or_default();

    if reserved || unsupported {
        return Some(DiscoveredPlugin {
            id,
            name,
            version,
            description,
            manifest_url,
            bundle_sha256: None,
            reserved,
            unsupported,
            has_server,
            revision: String::new(),
            code: None,
            options,
            error: None,
        });
    }

    let entry_candidates: Vec<&str> = match manifest.entry.as_deref().or(manifest.gui.as_deref()) {
        Some(explicit) if !explicit.trim().is_empty() => vec![explicit.trim()],
        _ => vec!["gui.js", "dist/gui.js", "index.js"],
    };

    let Some(entry_path) = resolve_entry_file(dir, &entry_candidates) else {
        return Some(DiscoveredPlugin {
            id,
            name,
            version,
            description,
            manifest_url,
            bundle_sha256: None,
            reserved: false,
            unsupported: false,
            has_server,
            revision: String::new(),
            code: None,
            options,
            error: Some(format!(
                "GUI bundle not found (checked: {})",
                entry_candidates.join(", ")
            )),
        });
    };

    let metadata = match std::fs::metadata(&entry_path) {
        Ok(m) => m,
        Err(err) => {
            return Some(DiscoveredPlugin {
                id,
                name,
                version,
                description,
                manifest_url,
                bundle_sha256: None,
                reserved: false,
                unsupported: false,
                has_server,
                revision: String::new(),
                code: None,
                options,
                error: Some(format!("Failed to stat GUI bundle: {err}")),
            });
        }
    };

    if metadata.len() > MAX_BUNDLE_BYTES {
        return Some(DiscoveredPlugin {
            id,
            name,
            version,
            description,
            manifest_url,
            bundle_sha256: None,
            reserved: false,
            unsupported: false,
            has_server,
            revision: String::new(),
            code: None,
            options,
            error: Some(format!(
                "GUI bundle exceeds {} MiB size limit",
                MAX_BUNDLE_BYTES / (1024 * 1024)
            )),
        });
    }

    let code = match std::fs::read_to_string(&entry_path) {
        Ok(code) => code,
        Err(err) => {
            return Some(DiscoveredPlugin {
                id,
                name,
                version,
                description,
                manifest_url,
                bundle_sha256: None,
                reserved: false,
                unsupported: false,
                has_server,
                revision: String::new(),
                code: None,
                options,
                error: Some(format!("Failed to read GUI bundle: {err}")),
            });
        }
    };

    let bundle_sha256 = Some(sha256_hex(code.as_bytes()));
    let revision = compute_revision(&manifest_raw, &code);
    Some(DiscoveredPlugin {
        id,
        name,
        version,
        description,
        manifest_url,
        bundle_sha256,
        reserved: false,
        unsupported: false,
        has_server,
        revision,
        code: Some(code),
        options,
        error: None,
    })
}

fn is_valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn resolve_entry_file(plugin_dir: &Path, candidates: &[&str]) -> Option<PathBuf> {
    let canonical_root = std::fs::canonicalize(plugin_dir).ok()?;
    for rel in candidates {
        let rel_path = Path::new(rel);
        if rel_path.is_absolute() {
            continue;
        }
        let joined = plugin_dir.join(rel_path);
        if !joined.is_file() {
            continue;
        }
        let Ok(canonical_target) = std::fs::canonicalize(&joined) else {
            continue;
        };
        if canonical_target.starts_with(&canonical_root) {
            return Some(canonical_target);
        }
    }
    None
}

fn compute_revision(manifest_raw: &str, code: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(manifest_raw.as_bytes());
    hasher.update([0u8]);
    hasher.update(code.as_bytes());
    let digest = hex::encode(hasher.finalize());
    digest.chars().take(24).collect()
}

/// Builds the `PluginGuis` RPC response payload for active external GUI plugins.
#[must_use]
pub(crate) fn build_plugin_guis() -> PluginGuisPayload {
    build_plugin_guis_from_roots(&default_plugin_roots())
}

/// Builds the `PluginGuis` RPC response payload from explicit roots (used by tests).
#[must_use]
pub(crate) fn build_plugin_guis_from_roots(roots: &[PathBuf]) -> PluginGuisPayload {
    let discovered = discover_plugins_in_roots(roots);
    let mut plugins = Vec::new();
    let mut reserved = Vec::new();

    for item in discovered {
        if item.reserved {
            reserved.push(item.id);
            continue;
        }
        if item.unsupported {
            continue;
        }
        if let Some(code) = item.code {
            plugins.push(BridgePluginGui {
                id: item.id,
                revision: item.revision,
                code,
                options: item.options,
            });
        }
    }

    PluginGuisPayload { plugins, reserved }
}

/// Builds the `PluginList` RPC response merging persisted states with discovered external plugins.
pub(crate) fn build_plugin_list(storage: &DesktopStorage) -> DesktopResult<Vec<Value>> {
    build_plugin_list_from_roots(storage, &default_plugin_roots())
}

/// Builds the `PluginList` RPC response from explicit roots (used by tests).
pub(crate) fn build_plugin_list_from_roots(
    storage: &DesktopStorage,
    roots: &[PathBuf],
) -> DesktopResult<Vec<Value>> {
    let saved_rows = storage.plugin_states()?;
    let enabled_map: HashMap<String, bool> = saved_rows
        .into_iter()
        .map(|row| (row.id, row.enabled))
        .collect();

    let discovered = discover_plugins_in_roots(roots);
    let mut list = Vec::new();
    let mut seen_external = HashSet::new();

    for item in discovered {
        if item.reserved {
            continue;
        }
        seen_external.insert(item.id.clone());
        let enabled = enabled_map.get(&item.id).copied().unwrap_or(true);
        let mut entry = json!({
            "id": item.id,
            "builtin": false,
            "enabled": enabled,
        });
        if let Some(obj) = entry.as_object_mut() {
            if let Some(name) = item.name {
                obj.insert("name".to_owned(), Value::String(name));
            }
            if let Some(version) = item.version {
                obj.insert("version".to_owned(), Value::String(version));
            }
            if let Some(description) = item.description {
                obj.insert("description".to_owned(), Value::String(description));
            }
            if let Some(manifest_url) = item.manifest_url {
                obj.insert("manifestUrl".to_owned(), Value::String(manifest_url));
            }
            if let Some(err) = item.error {
                obj.insert("error".to_owned(), Value::String(err));
            }
            if item.has_server {
                obj.insert("server".to_owned(), Value::Bool(true));
            }
            if item.unsupported {
                obj.insert("unsupported".to_owned(), Value::Bool(true));
            }
        }
        list.push(entry);
    }

    for (id, enabled) in enabled_map {
        if seen_external.contains(&id) {
            continue;
        }
        let is_builtin = !plugin_id_available(&id);
        if is_builtin {
            list.push(json!({
                "id": id,
                "builtin": true,
                "enabled": enabled,
            }));
        }
    }

    Ok(list)
}

/// Tracks the last emitted external plugin snapshot fingerprint so directory watchers only emit
/// `PluginsChanged` / `PluginGuisChanged` when plugins are actually added, modified, or removed.
pub(crate) struct PluginWatcherState {
    last_fingerprint: Mutex<String>,
}

impl PluginWatcherState {
    /// Initializes watcher state with the current on-disk plugin fingerprint.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            last_fingerprint: Mutex::new(plugin_snapshot_fingerprint(&default_plugin_roots())),
        }
    }

    /// Re-scans external plugins and emits `PluginsChanged` + `PluginGuisChanged` if the on-disk
    /// snapshot changed since the previous check.
    pub(crate) fn sync_if_changed(&self, app: &AppHandle, storage: &DesktopStorage) {
        let next = plugin_snapshot_fingerprint(&default_plugin_roots());
        let changed = self.last_fingerprint.lock().is_ok_and(|mut guard| {
            if *guard == next {
                false
            } else {
                *guard = next;
                true
            }
        });
        if !changed {
            return;
        }
        emit_all_plugin_updates(app, storage);
    }

    /// Records the current fingerprint right after an explicit RPC-triggered plugin update.
    pub(crate) fn record_current(&self) {
        let next = plugin_snapshot_fingerprint(&default_plugin_roots());
        if let Ok(mut guard) = self.last_fingerprint.lock() {
            *guard = next;
        }
    }
}

/// Spawns a lightweight background watcher that detects external plugin additions, edits, and
/// removals on disk and pushes live `PluginsChanged` / `PluginGuisChanged` events to the window.
pub(crate) fn spawn_plugin_watcher(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip the immediate initial tick (startup already fetches `PluginGuis` / `PluginList`).
        interval.tick().await;
        loop {
            interval.tick().await;
            let state = app.state::<AppState>();
            state.plugins.sync_if_changed(&app, &state.storage);
        }
    });
}

/// Pushes current `PluginsChanged` and `PluginGuisChanged` events to the main desktop webview.
pub(crate) fn emit_all_plugin_updates(app: &AppHandle, storage: &DesktopStorage) {
    if let Ok(list) = build_plugin_list(storage)
        && let Err(err) = app.emit_to(
            "main",
            "desktop-event",
            json!({ "_tag": "PluginsChanged", "list": list }),
        )
    {
        warn!("failed emitting PluginsChanged event: {err}");
    }
    let guis = build_plugin_guis();
    if let Err(err) = app.emit_to(
        "main",
        "desktop-event",
        json!({
            "_tag": "PluginGuisChanged",
            "plugins": guis.plugins,
            "reserved": guis.reserved,
        }),
    ) {
        warn!("failed emitting PluginGuisChanged event: {err}");
    }
}

fn clean_opt_str(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Resolves the primary writable directory where installed external plugins are placed.
fn primary_install_root() -> DesktopResult<PathBuf> {
    let root = default_plugin_roots()
        .into_iter()
        .next()
        .ok_or_else(|| DesktopError::Plugin {
            code: "plugin_dir".into(),
            message: "unable to resolve Pigu external plugin directory".into(),
        })?;
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

/// Validates that a plugin manifest/bundle/catalog URL uses `https://` or loopback `http://`.
pub(crate) fn validate_plugin_url(raw: &str) -> DesktopResult<Url> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|err| {
        DesktopError::InvalidArgument(format!("invalid plugin URL `{trimmed}`: {err}"))
    })?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            let host = parsed.host_str().unwrap_or_default();
            if matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
                Ok(parsed)
            } else {
                Err(DesktopError::InvalidArgument(
                    "plugin URL must use https:// (or loopback http://127.0.0.1 for local dev)"
                        .into(),
                ))
            }
        }
        other => Err(DesktopError::InvalidArgument(format!(
            "unsupported plugin URL scheme `{other}`"
        ))),
    }
}

fn build_http_client() -> DesktopResult<Client> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(format!("PiguDesktop/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| DesktopError::Plugin {
            code: "http_client".into(),
            message: format!("failed initializing plugin HTTP client: {err}"),
        })
}

async fn fetch_bounded_bytes(
    client: &Client,
    url: &Url,
    max_bytes: usize,
) -> DesktopResult<Vec<u8>> {
    let response = client
        .get(url.as_str())
        .send()
        .await
        .map_err(|err| DesktopError::Plugin {
            code: "network".into(),
            message: format!("failed fetching {url}: {err}"),
        })?;
    if !response.status().is_success() {
        return Err(DesktopError::Plugin {
            code: "http_status".into(),
            message: format!("server returned HTTP {} for {url}", response.status()),
        });
    }
    let bytes = response.bytes().await.map_err(|err| DesktopError::Plugin {
        code: "network".into(),
        message: format!("failed reading response body from {url}: {err}"),
    })?;
    if bytes.len() > max_bytes {
        return Err(DesktopError::Plugin {
            code: "size_limit".into(),
            message: format!("download from {url} exceeds {max_bytes} byte limit"),
        });
    }
    Ok(bytes.to_vec())
}

#[derive(Debug, Clone, Deserialize)]
struct PluginCatalogDocument {
    plugins: Vec<PluginCatalogEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct PluginCatalogEntry {
    id: String,
    name: Option<String>,
    version: Option<String>,
    description: Option<String>,
    author: Option<String>,
    homepage: Option<String>,
    #[serde(rename = "manifestUrl")]
    manifest_url: String,
    sha256: Option<String>,
    os: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct InstalledPluginSummary {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) description: Option<String>,
    #[serde(rename = "manifestUrl")]
    pub(crate) manifest_url: Option<String>,
    pub(crate) sha256: String,
}

fn write_plugin_dir_atomically(
    root: &Path,
    id: &str,
    manifest_json: &str,
    bundle_bytes: &[u8],
    extra_files: &[(PathBuf, Vec<u8>)],
) -> DesktopResult<()> {
    std::fs::create_dir_all(root)?;
    let staging = root.join(format!(".staging-{id}-{}", Uuid::new_v4()));
    let target = root.join(id);
    let backup = root.join(format!(".backup-{id}-{}", Uuid::new_v4()));

    std::fs::create_dir_all(&staging)?;
    if let Err(err) = (|| -> DesktopResult<()> {
        std::fs::write(staging.join("plugin.json"), manifest_json)?;
        std::fs::write(staging.join("gui.js"), bundle_bytes)?;
        for (rel_path, bytes) in extra_files {
            let dest = staging.join(rel_path);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, bytes)?;
            #[cfg(unix)]
            if rel_path
                .components()
                .next()
                .is_some_and(|c| c.as_os_str() == "bin")
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
            }
        }
        Ok(())
    })() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    let had_existing = target.exists();
    if had_existing && let Err(err) = std::fs::rename(&target, &backup) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err.into());
    }

    if let Err(err) = std::fs::rename(&staging, &target) {
        let _ = std::fs::remove_dir_all(&staging);
        if had_existing {
            let _ = std::fs::rename(&backup, &target);
        }
        return Err(err.into());
    }

    if had_existing {
        let _ = std::fs::remove_dir_all(&backup);
    }
    Ok(())
}

fn collect_dir_bundled_skills(source_dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for root_name in ["skills", "skill"] {
        let root_path = source_dir.join(root_name);
        if !root_path.is_dir() {
            continue;
        }
        collect_skill_md_recursive(source_dir, &root_path, 0, &mut files);
    }
    let bin_dir = source_dir.join("bin");
    if bin_dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&bin_dir)
    {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        let mut bin_count = 0usize;
        for path in paths {
            if bin_count >= MAX_BUNDLED_BINS {
                break;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || !path.is_file() {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&path)
                && meta.len() <= MAX_BUNDLED_BIN_BYTES
                && let Ok(rel) = path.strip_prefix(source_dir)
                && let Ok(bytes) = std::fs::read(&path)
            {
                files.push((rel.to_path_buf(), bytes));
                bin_count += 1;
            }
        }
    }
    files
}

fn collect_skill_md_recursive(
    base_dir: &Path,
    current_dir: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, Vec<u8>)>,
) {
    if depth > 4 || out.len() >= MAX_BUNDLED_SKILLS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(current_dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_BUNDLED_SKILLS {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_skill_md_recursive(base_dir, &path, depth + 1, out);
            continue;
        }
        if path.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            && let Ok(meta) = std::fs::metadata(&path)
            && meta.len() <= MAX_SKILL_FILE_BYTES
            && let Ok(rel) = path.strip_prefix(base_dir)
            && let Ok(bytes) = std::fs::read(&path)
        {
            out.push((rel.to_path_buf(), bytes));
        }
    }
}

fn sanitize_archive_rel_path(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let path = Path::new(&normalized);
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(seg) => {
                let text = seg.to_string_lossy();
                if text.is_empty() || text == "__MACOSX" || text == ".DS_Store" {
                    return None;
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn install_from_archive_into(
    root: &Path,
    archive_path: &Path,
) -> DesktopResult<InstalledPluginSummary> {
    let canonical = std::fs::canonicalize(archive_path)
        .map_err(|err| DesktopError::InvalidArgument(format!("invalid plugin archive: {err}")))?;
    let meta = std::fs::metadata(&canonical)?;
    if !meta.is_file() {
        return Err(DesktopError::InvalidArgument(
            "plugin archive path is not a file".into(),
        ));
    }
    if meta.len() > MAX_ARCHIVE_BYTES {
        return Err(DesktopError::Plugin {
            code: "size_limit".into(),
            message: "plugin archive exceeds 64 MiB limit".into(),
        });
    }

    let file = std::fs::File::open(&canonical)?;
    let mut archive = ZipArchive::new(file).map_err(|err| {
        DesktopError::InvalidArgument(format!("invalid .zip/.p3 plugin archive: {err}"))
    })?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(DesktopError::Plugin {
            code: "archive_limit".into(),
            message: format!("plugin archive exceeds {MAX_ARCHIVE_ENTRIES} entry limit"),
        });
    }

    let mut entries: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
    let mut total_bytes: u64 = 0;

    for idx in 0..archive.len() {
        let entry = archive.by_index(idx).map_err(|err| {
            DesktopError::InvalidArgument(format!("failed reading archive entry: {err}"))
        })?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().to_owned();
        if raw_name.starts_with("__MACOSX/")
            || raw_name.contains("/__MACOSX/")
            || raw_name.ends_with("/.DS_Store")
            || raw_name == ".DS_Store"
        {
            continue;
        }
        let Some(rel_path) = sanitize_archive_rel_path(&raw_name) else {
            return Err(DesktopError::InvalidArgument(format!(
                "unsafe path in plugin archive: `{raw_name}`"
            )));
        };
        if entry.size() > MAX_BUNDLED_BIN_BYTES {
            return Err(DesktopError::Plugin {
                code: "size_limit".into(),
                message: format!("archive entry `{raw_name}` exceeds 64 MiB limit"),
            });
        }
        let max_remaining = MAX_ARCHIVE_UNCOMPRESSED_BYTES.saturating_sub(total_bytes);
        let mut buf = Vec::new();
        entry
            .take(max_remaining.saturating_add(1))
            .read_to_end(&mut buf)?;
        let read_len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
        total_bytes = total_bytes.saturating_add(read_len);
        if total_bytes > MAX_ARCHIVE_UNCOMPRESSED_BYTES {
            return Err(DesktopError::Plugin {
                code: "size_limit".into(),
                message: "plugin archive exceeds 128 MiB uncompressed limit".into(),
            });
        }
        entries.insert(rel_path, buf);
    }

    // Locate `plugin.json` or `manifest.json` either at archive root or inside a single top-level wrapper folder.
    let manifest_rel = ["plugin.json", "manifest.json"]
        .into_iter()
        .map(PathBuf::from)
        .find(|candidate| entries.contains_key(candidate))
        .or_else(|| {
            let top_dirs: HashSet<String> = entries
                .keys()
                .filter_map(|p| {
                    p.components()
                        .next()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                })
                .collect();
            if top_dirs.len() != 1 {
                return None;
            }
            let wrapper = top_dirs.into_iter().next()?;
            ["plugin.json", "manifest.json"]
                .into_iter()
                .map(|name| PathBuf::from(&wrapper).join(name))
                .find(|candidate| entries.contains_key(candidate))
        })
        .ok_or_else(|| {
            DesktopError::InvalidArgument(
                "archive must contain plugin.json or manifest.json at root (or inside a single top-level folder)"
                    .into(),
            )
        })?;

    let base_prefix = manifest_rel.parent().unwrap_or_else(|| Path::new(""));
    let manifest_bytes = entries.get(&manifest_rel).ok_or_else(|| {
        DesktopError::InvalidArgument("missing plugin manifest in archive".into())
    })?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(DesktopError::Plugin {
            code: "size_limit".into(),
            message: "plugin manifest exceeds 256 KiB limit".into(),
        });
    }

    let mut manifest: PluginManifest = serde_json::from_slice(manifest_bytes).map_err(|err| {
        DesktopError::InvalidArgument(format!("invalid plugin manifest JSON: {err}"))
    })?;

    let fallback_id = canonical
        .file_stem()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let id = manifest
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(fallback_id, str::to_owned);

    if !is_valid_plugin_id(&id) {
        return Err(DesktopError::InvalidArgument(
            "invalid plugin id in manifest".into(),
        ));
    }
    if !plugin_id_available(&id) {
        return Err(DesktopError::Plugin {
            code: "reserved".into(),
            message: format!("plugin id `{id}` is reserved by a built-in plugin"),
        });
    }
    if manifest.os.as_ref().is_some_and(|allowed| {
        !allowed
            .iter()
            .any(|os| os.eq_ignore_ascii_case(current_os()))
    }) {
        return Err(DesktopError::Plugin {
            code: "unsupported_os".into(),
            message: format!("plugin `{id}` does not support {}", current_os()),
        });
    }

    let entry_candidates: Vec<&str> = match manifest.entry.as_deref().or(manifest.gui.as_deref()) {
        Some(explicit) if !explicit.trim().is_empty() => vec![explicit.trim()],
        _ => vec!["gui.js", "dist/gui.js", "index.js"],
    };
    let bundle_bytes = entry_candidates
        .iter()
        .filter_map(|candidate| sanitize_archive_rel_path(candidate))
        .map(|rel| base_prefix.join(rel))
        .find_map(|full| entries.get(&full))
        .ok_or_else(|| {
            DesktopError::InvalidArgument(format!(
                "GUI bundle not found in archive (checked: {})",
                entry_candidates.join(", ")
            ))
        })?;

    if u64::try_from(bundle_bytes.len()).unwrap_or(u64::MAX) > MAX_BUNDLE_BYTES {
        return Err(DesktopError::Plugin {
            code: "size_limit".into(),
            message: "plugin bundle exceeds 16 MiB limit".into(),
        });
    }
    let _ = std::str::from_utf8(bundle_bytes).map_err(|_| {
        DesktopError::InvalidArgument("plugin GUI bundle must be valid UTF-8 JavaScript".into())
    })?;
    let actual_sha = verify_optional_sha256(bundle_bytes, manifest.sha256.as_deref())?;

    // Preserve optional bundled skills (`skills/**/*.md`) and helper binaries (`bin/*`).
    let mut bundled_extras = Vec::new();
    let mut skill_count = 0usize;
    let mut bin_count = 0usize;
    for (entry_path, bytes) in &entries {
        let Ok(rel) = entry_path.strip_prefix(base_prefix) else {
            continue;
        };
        let first_seg = rel
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        if (first_seg == "skills" || first_seg == "skill")
            && skill_count < MAX_BUNDLED_SKILLS
            && rel
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            && u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_SKILL_FILE_BYTES
        {
            bundled_extras.push((rel.to_path_buf(), bytes.clone()));
            skill_count += 1;
            continue;
        }
        if first_seg == "bin"
            && bin_count < MAX_BUNDLED_BINS
            && rel.components().count() == 2
            && u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_BUNDLED_BIN_BYTES
        {
            bundled_extras.push((rel.to_path_buf(), bytes.clone()));
            bin_count += 1;
        }
    }

    manifest.id = Some(id.clone());
    manifest.entry = Some("gui.js".to_owned());
    manifest.gui = None;
    manifest.sha256 = Some(actual_sha.clone());
    let serialized = serde_json::to_string_pretty(&manifest)?;
    write_plugin_dir_atomically(root, &id, &serialized, bundle_bytes, &bundled_extras)?;

    Ok(InstalledPluginSummary {
        id,
        name: clean_opt_str(manifest.name.as_deref()),
        version: clean_opt_str(manifest.version.as_deref()),
        description: clean_opt_str(manifest.description.as_deref()),
        manifest_url: clean_opt_str(manifest.manifest_url.as_deref()),
        sha256: actual_sha,
    })
}

fn install_from_path_into(root: &Path, source: &Path) -> DesktopResult<InstalledPluginSummary> {
    if source.is_dir() {
        return install_from_dir_into(root, source);
    }
    if source.is_file() {
        let is_archive = source
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip") || ext.eq_ignore_ascii_case("p3"));
        if is_archive {
            return install_from_archive_into(root, source);
        }
    }
    Err(DesktopError::InvalidArgument(
        "expected a plugin folder or a .zip / .p3 plugin archive".into(),
    ))
}

fn verify_optional_sha256(bundle: &[u8], expected: Option<&str>) -> DesktopResult<String> {
    let actual = sha256_hex(bundle);
    if let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty())
        && !actual.eq_ignore_ascii_case(exp)
    {
        return Err(DesktopError::Plugin {
            code: "sha256_mismatch".into(),
            message: format!("plugin bundle SHA-256 mismatch (expected {exp}, got {actual})"),
        });
    }
    Ok(actual)
}

fn install_from_dir_into(root: &Path, source_dir: &Path) -> DesktopResult<InstalledPluginSummary> {
    let canonical_src = std::fs::canonicalize(source_dir)
        .map_err(|err| DesktopError::InvalidArgument(format!("invalid plugin directory: {err}")))?;
    if !canonical_src.is_dir() {
        return Err(DesktopError::InvalidArgument(
            "selected plugin path is not a directory".into(),
        ));
    }
    let manifest_path = ["plugin.json", "manifest.json"]
        .into_iter()
        .map(|name| canonical_src.join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            DesktopError::InvalidArgument(
                "plugin directory must contain plugin.json or manifest.json".into(),
            )
        })?;
    let manifest_raw = std::fs::read_to_string(&manifest_path)?;
    let mut manifest: PluginManifest = serde_json::from_str(&manifest_raw).map_err(|err| {
        DesktopError::InvalidArgument(format!("invalid plugin manifest JSON: {err}"))
    })?;

    let dir_name = canonical_src
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned();
    let id = manifest
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(dir_name, str::to_owned);

    if !is_valid_plugin_id(&id) {
        return Err(DesktopError::InvalidArgument(
            "invalid plugin id in manifest".into(),
        ));
    }
    if !plugin_id_available(&id) {
        return Err(DesktopError::Plugin {
            code: "reserved".into(),
            message: format!("plugin id `{id}` is reserved by a built-in plugin"),
        });
    }

    let entry_candidates: Vec<&str> = match manifest.entry.as_deref().or(manifest.gui.as_deref()) {
        Some(explicit) if !explicit.trim().is_empty() => vec![explicit.trim()],
        _ => vec!["gui.js", "dist/gui.js", "index.js"],
    };
    let entry_path = resolve_entry_file(&canonical_src, &entry_candidates).ok_or_else(|| {
        DesktopError::InvalidArgument(format!(
            "GUI bundle not found (checked: {})",
            entry_candidates.join(", ")
        ))
    })?;
    let bundle_bytes = std::fs::read(&entry_path)?;
    if u64::try_from(bundle_bytes.len()).unwrap_or(u64::MAX) > MAX_BUNDLE_BYTES {
        return Err(DesktopError::Plugin {
            code: "size_limit".into(),
            message: "plugin bundle exceeds 16 MiB limit".into(),
        });
    }
    let _ = std::str::from_utf8(&bundle_bytes).map_err(|_| {
        DesktopError::InvalidArgument("plugin GUI bundle must be valid UTF-8 JavaScript".into())
    })?;
    let actual_sha = verify_optional_sha256(&bundle_bytes, manifest.sha256.as_deref())?;

    manifest.id = Some(id.clone());
    manifest.entry = Some("gui.js".to_owned());
    manifest.gui = None;
    manifest.sha256 = Some(actual_sha.clone());
    let serialized = serde_json::to_string_pretty(&manifest)?;
    let bundled_skills = collect_dir_bundled_skills(&canonical_src);
    write_plugin_dir_atomically(root, &id, &serialized, &bundle_bytes, &bundled_skills)?;

    Ok(InstalledPluginSummary {
        id,
        name: clean_opt_str(manifest.name.as_deref()),
        version: clean_opt_str(manifest.version.as_deref()),
        description: clean_opt_str(manifest.description.as_deref()),
        manifest_url: clean_opt_str(manifest.manifest_url.as_deref()),
        sha256: actual_sha,
    })
}

async fn install_from_url_into(
    root: &Path,
    manifest_url_raw: &str,
    expected_sha256: Option<&str>,
) -> DesktopResult<InstalledPluginSummary> {
    let manifest_url = validate_plugin_url(manifest_url_raw)?;
    let client = build_http_client()?;
    let manifest_bytes = fetch_bounded_bytes(&client, &manifest_url, MAX_MANIFEST_BYTES).await?;
    let mut manifest: PluginManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|err| DesktopError::Plugin {
            code: "invalid_manifest".into(),
            message: format!("invalid remote plugin manifest JSON: {err}"),
        })?;

    let id = manifest
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DesktopError::InvalidArgument("remote plugin manifest must specify `id`".into())
        })?
        .to_owned();

    if !is_valid_plugin_id(&id) {
        return Err(DesktopError::InvalidArgument(
            "invalid plugin id in remote manifest".into(),
        ));
    }
    if !plugin_id_available(&id) {
        return Err(DesktopError::Plugin {
            code: "reserved".into(),
            message: format!("plugin id `{id}` is reserved by a built-in plugin"),
        });
    }
    if manifest.os.as_ref().is_some_and(|allowed| {
        !allowed
            .iter()
            .any(|os| os.eq_ignore_ascii_case(current_os()))
    }) {
        return Err(DesktopError::Plugin {
            code: "unsupported_os".into(),
            message: format!("plugin `{id}` does not support {}", current_os()),
        });
    }

    let bundle_ref = clean_opt_str(manifest.bundle_url.as_deref())
        .or_else(|| clean_opt_str(manifest.entry.as_deref()))
        .or_else(|| clean_opt_str(manifest.gui.as_deref()))
        .unwrap_or_else(|| "gui.js".to_owned());
    let resolved_bundle_url = manifest_url.join(&bundle_ref).map_err(|err| {
        DesktopError::InvalidArgument(format!("invalid plugin bundle URL `{bundle_ref}`: {err}"))
    })?;
    let bundle_url = validate_plugin_url(resolved_bundle_url.as_str())?;

    let max_bundle = usize::try_from(MAX_BUNDLE_BYTES).unwrap_or(16 * 1024 * 1024);
    let bundle_bytes = fetch_bounded_bytes(&client, &bundle_url, max_bundle).await?;
    let _ = std::str::from_utf8(&bundle_bytes).map_err(|_| DesktopError::Plugin {
        code: "invalid_bundle".into(),
        message: "downloaded plugin bundle is not valid UTF-8 JavaScript".into(),
    })?;

    let expected = expected_sha256.or(manifest.sha256.as_deref());
    let actual_sha = verify_optional_sha256(&bundle_bytes, expected)?;

    manifest.id = Some(id.clone());
    manifest.entry = Some("gui.js".to_owned());
    manifest.gui = None;
    manifest.manifest_url = Some(manifest_url.as_str().to_owned());
    manifest.sha256 = Some(actual_sha.clone());
    let serialized = serde_json::to_string_pretty(&manifest)?;
    write_plugin_dir_atomically(root, &id, &serialized, &bundle_bytes, &[])?;

    Ok(InstalledPluginSummary {
        id,
        name: clean_opt_str(manifest.name.as_deref()),
        version: clean_opt_str(manifest.version.as_deref()),
        description: clean_opt_str(manifest.description.as_deref()),
        manifest_url: Some(manifest_url.as_str().to_owned()),
        sha256: actual_sha,
    })
}

fn uninstall_from_root(root: &Path, id: &str) -> DesktopResult<bool> {
    if !is_valid_plugin_id(id) {
        return Err(DesktopError::InvalidArgument("invalid plugin id".into()));
    }
    if !plugin_id_available(id) {
        return Err(DesktopError::Plugin {
            code: "builtin".into(),
            message: format!("built-in plugin `{id}` cannot be uninstalled"),
        });
    }
    if !root.is_dir() {
        return Ok(false);
    }
    let canonical_root = std::fs::canonicalize(root)?;
    let target = root.join(id);
    if !target.exists() {
        return Ok(false);
    }
    let canonical_target = std::fs::canonicalize(&target)?;
    if canonical_target.parent() != Some(canonical_root.as_path()) {
        return Err(DesktopError::InvalidArgument(
            "refusing to remove path outside external plugins root".into(),
        ));
    }
    std::fs::remove_dir_all(&canonical_target)?;
    Ok(true)
}

fn resolve_configured_catalog_url(storage: &DesktopStorage) -> Option<String> {
    if let Ok(snapshot) = storage.items(PLUGIN_SETTINGS_NS)
        && let Some(saved) = snapshot
            .items
            .get(CATALOG_URL_KEY)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    {
        return Some(saved.to_owned());
    }
    std::env::var("PIGU_PLUGIN_CATALOG_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Dispatches `"desktop.plugins"` RPC calls for installing, updating, uninstalling, and browsing
/// external desktop GUI plugins.
pub(crate) async fn handle_desktop_plugins_call(
    app: &AppHandle,
    state: &AppState,
    method: &str,
    input: Value,
) -> DesktopResult<Value> {
    match method {
        "install" => {
            let root = primary_install_root()?;
            let summary = if let Some(url) = input
                .get("manifestUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let sha = input.get("sha256").and_then(Value::as_str);
                install_from_url_into(&root, url, sha).await?
            } else if let Some(local_path) = input
                .get("localPath")
                .or_else(|| input.get("localDir"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                install_from_path_into(&root, Path::new(local_path))?
            } else {
                return Err(DesktopError::InvalidArgument(
                    "provide `manifestUrl`, `localPath`, or `localDir`".into(),
                ));
            };

            state.storage.set_plugin_enabled(&summary.id, true)?;
            state.plugins.record_current();
            emit_all_plugin_updates(app, &state.storage);
            Ok(serde_json::to_value(summary)?)
        }
        "pickArchive" => {
            #[cfg(not(target_os = "android"))]
            {
                let title = input
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Select P3 Plugin (.zip / .p3)");
                let (tx, rx) = tokio::sync::oneshot::channel();
                app.dialog()
                    .file()
                    .set_title(title)
                    .add_filter("P3 Plugin Archive", &["zip", "p3"])
                    .pick_file(move |picked| {
                        let _ = tx.send(picked);
                    });
                let path = rx
                    .await
                    .ok()
                    .flatten()
                    .and_then(|file| file.into_path().ok())
                    .map(|p| p.to_string_lossy().into_owned());
                Ok(json!({ "path": path }))
            }
            #[cfg(target_os = "android")]
            {
                Ok(json!({ "path": Value::Null }))
            }
        }
        "getDevSkill" => Ok(json!({
            "id": "p3-plugin-dev",
            "filename": "SKILL.md",
            "content": P3_DEV_SKILL_MARKDOWN,
        })),
        "uninstall" => {
            let id = input
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| DesktopError::InvalidArgument("missing `id`".into()))?
                .to_owned();
            let mut removed = false;
            for root in default_plugin_roots() {
                if uninstall_from_root(&root, &id)? {
                    removed = true;
                }
            }
            state.storage.remove_plugin_state(&id)?;
            state.plugins.record_current();
            emit_all_plugin_updates(app, &state.storage);
            Ok(json!({ "id": id, "uninstalled": removed }))
        }
        "update" => {
            let id = input
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| DesktopError::InvalidArgument("missing `id`".into()))?
                .to_owned();
            let installed = discover_plugins_in_roots(&default_plugin_roots())
                .into_iter()
                .find(|p| p.id == id)
                .ok_or_else(|| DesktopError::Plugin {
                    code: "notFound".into(),
                    message: format!("plugin `{id}` is not installed"),
                })?;
            let manifest_url = installed.manifest_url.ok_or_else(|| DesktopError::Plugin {
                code: "no_manifest_url".into(),
                message: format!("plugin `{id}` has no manifestUrl configured for online updates"),
            })?;
            let root = primary_install_root()?;
            let prev_version = installed.version.clone();
            let prev_sha = installed.bundle_sha256.clone();
            let summary = install_from_url_into(&root, &manifest_url, None).await?;
            let updated = prev_version.as_deref() != summary.version.as_deref()
                || prev_sha.as_deref() != Some(summary.sha256.as_str());
            if updated {
                state.plugins.record_current();
                emit_all_plugin_updates(app, &state.storage);
            }
            Ok(json!({
                "id": summary.id,
                "previousVersion": prev_version,
                "version": summary.version,
                "updated": updated,
            }))
        }
        "getCatalogUrl" => Ok(json!({
            "catalogUrl": resolve_configured_catalog_url(&state.storage),
        })),
        "setCatalogUrl" => {
            let raw = input
                .get("catalogUrl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if raw.is_empty() {
                let _ = state.storage.update(
                    PLUGIN_SETTINGS_NS,
                    &HashMap::new(),
                    &[CATALOG_URL_KEY.to_owned()],
                )?;
                return Ok(json!({ "catalogUrl": Value::Null }));
            }
            let validated = validate_plugin_url(raw)?;
            let mut insert = HashMap::new();
            insert.insert(CATALOG_URL_KEY.to_owned(), validated.as_str().to_owned());
            let _ = state.storage.update(PLUGIN_SETTINGS_NS, &insert, &[])?;
            Ok(json!({ "catalogUrl": validated.as_str() }))
        }
        "catalog" => {
            let override_url = input
                .get("catalogUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let Some(url_str) =
                override_url.or_else(|| resolve_configured_catalog_url(&state.storage))
            else {
                return Ok(json!({ "catalogUrl": Value::Null, "plugins": [] }));
            };
            let url = validate_plugin_url(&url_str)?;
            let client = build_http_client()?;
            let bytes = fetch_bounded_bytes(&client, &url, MAX_CATALOG_BYTES).await?;
            let doc: PluginCatalogDocument =
                serde_json::from_slice(&bytes).map_err(|err| DesktopError::Plugin {
                    code: "invalid_catalog".into(),
                    message: format!("invalid plugin catalog JSON: {err}"),
                })?;

            let installed_map: HashMap<String, DiscoveredPlugin> =
                discover_plugins_in_roots(&default_plugin_roots())
                    .into_iter()
                    .map(|p| (p.id.clone(), p))
                    .collect();

            let mut entries = Vec::new();
            for item in doc.plugins {
                if !is_valid_plugin_id(&item.id) || !plugin_id_available(&item.id) {
                    continue;
                }
                if item.os.as_ref().is_some_and(|allowed| {
                    !allowed
                        .iter()
                        .any(|os| os.eq_ignore_ascii_case(current_os()))
                }) {
                    continue;
                }
                let Ok(resolved_manifest) = url.join(item.manifest_url.trim()) else {
                    continue;
                };
                if validate_plugin_url(resolved_manifest.as_str()).is_err() {
                    continue;
                }
                let local = installed_map.get(&item.id);
                let installed = local.is_some();
                let installed_version = local.and_then(|p| p.version.clone());
                let update_available = match (local, item.version.as_deref()) {
                    (Some(existing), Some(remote_ver)) => {
                        existing.version.as_deref() != Some(remote_ver)
                    }
                    (Some(existing), None) => item
                        .sha256
                        .as_deref()
                        .is_some_and(|sha| existing.bundle_sha256.as_deref() != Some(sha)),
                    (None, _) => false,
                };
                entries.push(json!({
                    "id": item.id,
                    "name": item.name.unwrap_or_else(|| item.id.clone()),
                    "version": item.version,
                    "description": item.description.unwrap_or_default(),
                    "author": item.author,
                    "homepage": item.homepage,
                    "manifestUrl": resolved_manifest.as_str(),
                    "sha256": item.sha256,
                    "installed": installed,
                    "installedVersion": installed_version,
                    "updateAvailable": update_available,
                }));
            }

            Ok(json!({
                "catalogUrl": url.as_str(),
                "plugins": entries,
            }))
        }
        other => Err(DesktopError::Plugin {
            code: "unknown_method".into(),
            message: format!("unknown desktop.plugins method `{other}`"),
        }),
    }
}

/// Computes a deterministic fingerprint over all discovered external plugins in `roots`.
#[must_use]
pub(crate) fn plugin_snapshot_fingerprint(roots: &[PathBuf]) -> String {
    let discovered = discover_plugins_in_roots(roots);
    let mut hasher = Sha256::new();
    for item in discovered {
        hasher.update(item.id.as_bytes());
        hasher.update([0u8]);
        hasher.update(item.revision.as_bytes());
        hasher.update([u8::from(item.reserved), u8::from(item.unsupported)]);
        if let Some(err) = item.error {
            hasher.update(err.as_bytes());
        }
        hasher.update([1u8]);
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn discovers_valid_external_gui_plugin_and_updates_revision() {
        let root = temp_dir("pigu-plugins");
        let plugin_dir = root.join("acme.canvas");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"id":"acme.canvas","name":"Acme Canvas","entry":"gui.js","options":{"theme":"clean"}}"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("gui.js"),
            "module.exports = { setup() {} };",
        )
        .unwrap();

        let storage = DesktopStorage::open_in_memory().unwrap();
        let guis = build_plugin_guis_from_roots(std::slice::from_ref(&root));
        assert_eq!(guis.plugins.len(), 1);
        assert_eq!(guis.reserved, Vec::<String>::new());
        assert_eq!(guis.plugins[0].id, "acme.canvas");
        assert_eq!(guis.plugins[0].options.get("theme"), Some(&json!("clean")));
        let rev1 = guis.plugins[0].revision.clone();

        // Mutating bundle produces a new revision for live hot reload.
        std::fs::write(
            plugin_dir.join("gui.js"),
            "module.exports = { setup() { return () => {} } };",
        )
        .unwrap();
        let guis2 = build_plugin_guis_from_roots(std::slice::from_ref(&root));
        assert_ne!(guis2.plugins[0].revision, rev1);

        let list = build_plugin_list_from_roots(&storage, std::slice::from_ref(&root)).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["id"], "acme.canvas");
        assert_eq!(list[0]["builtin"], false);
        assert_eq!(list[0]["enabled"], true);

        storage.set_plugin_enabled("acme.canvas", false).unwrap();
        let list_disabled =
            build_plugin_list_from_roots(&storage, std::slice::from_ref(&root)).unwrap();
        assert_eq!(list_disabled[0]["enabled"], false);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn blocks_reserved_builtin_ids_and_path_traversal() {
        let root = temp_dir("pigu-plugins-guard");

        // 1. Reserved built-in collision (`browser.extra` nests under `browser`).
        let reserved_dir = root.join("browser-hack");
        std::fs::create_dir_all(&reserved_dir).unwrap();
        std::fs::write(
            reserved_dir.join("plugin.json"),
            r#"{"id":"browser.extra","entry":"gui.js"}"#,
        )
        .unwrap();
        std::fs::write(
            reserved_dir.join("gui.js"),
            "module.exports = { setup() {} };",
        )
        .unwrap();

        // 2. Path traversal outside plugin directory.
        let secret = root.join("outside.js");
        std::fs::write(&secret, "secret").unwrap();
        let traversal_dir = root.join("bad.escape");
        std::fs::create_dir_all(&traversal_dir).unwrap();
        std::fs::write(
            traversal_dir.join("plugin.json"),
            r#"{"id":"bad.escape","entry":"../outside.js"}"#,
        )
        .unwrap();

        let storage = DesktopStorage::open_in_memory().unwrap();
        let guis = build_plugin_guis_from_roots(std::slice::from_ref(&root));
        assert_eq!(guis.plugins.len(), 0);
        assert_eq!(guis.reserved, vec!["browser.extra".to_owned()]);

        let list = build_plugin_list_from_roots(&storage, std::slice::from_ref(&root)).unwrap();
        let escape = list.iter().find(|v| v["id"] == "bad.escape").unwrap();
        assert!(escape["error"].as_str().is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn filters_unsupported_os_plugins() {
        let root = temp_dir("pigu-plugins-os");
        let plugin_dir = root.join("other.os");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let other_os = if current_os() == "macos" {
            "linux"
        } else {
            "macos"
        };
        std::fs::write(
            plugin_dir.join("plugin.json"),
            format!(r#"{{"id":"other.os","os":["{other_os}"],"entry":"gui.js"}}"#),
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("gui.js"),
            "module.exports = { setup() {} };",
        )
        .unwrap();

        let storage = DesktopStorage::open_in_memory().unwrap();
        let guis = build_plugin_guis_from_roots(std::slice::from_ref(&root));
        assert_eq!(guis.plugins.len(), 0);

        let list = build_plugin_list_from_roots(&storage, std::slice::from_ref(&root)).unwrap();
        assert_eq!(list[0]["id"], "other.os");
        assert_eq!(list[0]["unsupported"], true);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_fingerprint_detects_plugin_add_edit_and_removal() {
        let root = temp_dir("pigu-plugins-watch");
        let empty_fp = plugin_snapshot_fingerprint(std::slice::from_ref(&root));

        let plugin_dir = root.join("acme.live");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("plugin.json"),
            r#"{"id":"acme.live","entry":"gui.js"}"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("gui.js"),
            "module.exports = { setup() {} };",
        )
        .unwrap();

        let added_fp = plugin_snapshot_fingerprint(std::slice::from_ref(&root));
        assert_ne!(added_fp, empty_fp);

        std::fs::write(
            plugin_dir.join("gui.js"),
            "module.exports = { setup() { return () => {} } };",
        )
        .unwrap();
        let edited_fp = plugin_snapshot_fingerprint(std::slice::from_ref(&root));
        assert_ne!(edited_fp, added_fp);

        std::fs::remove_dir_all(&plugin_dir).unwrap();
        let removed_fp = plugin_snapshot_fingerprint(std::slice::from_ref(&root));
        assert_eq!(removed_fp, empty_fp);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn installs_updates_and_uninstalls_local_plugin_with_sha256_check() {
        let root = temp_dir("pigu-plugins-install-root");
        let src = temp_dir("pigu-plugins-src");
        let bundle = "module.exports = { setup() {} };";
        let good_sha = sha256_hex(bundle.as_bytes());

        std::fs::write(
            src.join("plugin.json"),
            format!(
                r#"{{"id":"acme.chat","name":"Acme Chat","version":"1.0.0","description":"Team chat","entry":"gui.js","sha256":"{good_sha}"}}"#
            ),
        )
        .unwrap();
        std::fs::write(src.join("gui.js"), bundle).unwrap();

        let summary = install_from_dir_into(&root, &src).unwrap();
        assert_eq!(summary.id, "acme.chat");
        assert_eq!(summary.version.as_deref(), Some("1.0.0"));
        assert_eq!(summary.sha256, good_sha);

        // Verify list surfaces metadata fields.
        let storage = DesktopStorage::open_in_memory().unwrap();
        let list = build_plugin_list_from_roots(&storage, std::slice::from_ref(&root)).unwrap();
        assert_eq!(list[0]["name"], "Acme Chat");
        assert_eq!(list[0]["version"], "1.0.0");
        assert_eq!(list[0]["description"], "Team chat");

        // SHA-256 mismatch is rejected without clobbering existing install.
        std::fs::write(
            src.join("plugin.json"),
            r#"{"id":"acme.chat","version":"1.0.1","entry":"gui.js","sha256":"0000"}"#,
        )
        .unwrap();
        assert!(install_from_dir_into(&root, &src).is_err());

        // Built-in IDs cannot be uninstalled.
        assert!(uninstall_from_root(&root, "browser").is_err());

        // Valid external plugin uninstalls cleanly.
        assert!(uninstall_from_root(&root, "acme.chat").unwrap());
        assert!(!root.join("acme.chat").exists());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src);
    }

    #[test]
    fn validates_plugin_download_urls() {
        assert!(validate_plugin_url("https://example.com/plugins/meet/plugin.json").is_ok());
        assert!(validate_plugin_url("http://127.0.0.1:8080/plugin.json").is_ok());
        assert!(validate_plugin_url("http://localhost:3000/catalog.json").is_ok());
        assert!(validate_plugin_url("http://evil.example.com/plugin.json").is_err());
        assert!(validate_plugin_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn installs_flat_and_wrapped_zip_archives_with_bundled_skills() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let root = temp_dir("pigu-plugins-zip-root");
        let work = temp_dir("pigu-plugins-zip-src");

        // 1. Flat .zip archive with plugin.json + gui.js at root.
        let flat_zip = work.join("flat.zip");
        {
            let file = std::fs::File::create(&flat_zip).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            writer.start_file("plugin.json", opts).unwrap();
            writer
                .write_all(
                    br#"{"id":"acme.flat","name":"Flat Zip","version":"0.2.0","entry":"gui.js"}"#,
                )
                .unwrap();
            writer.start_file("gui.js", opts).unwrap();
            writer
                .write_all(b"module.exports = { setup() {} };")
                .unwrap();
            writer.finish().unwrap();
        }
        let flat_summary = install_from_path_into(&root, &flat_zip).unwrap();
        assert_eq!(flat_summary.id, "acme.flat");
        assert_eq!(flat_summary.version.as_deref(), Some("0.2.0"));
        assert!(root.join("acme.flat/gui.js").is_file());

        // 2. macOS Finder-wrapped .p3 archive with __MACOSX metadata and bundled skills/.
        let wrapped_p3 = work.join("notes.p3");
        {
            let file = std::fs::File::create(&wrapped_p3).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            writer.start_file("__MACOSX/._notes", opts).unwrap();
            writer.write_all(b"junk").unwrap();
            writer.start_file("notes/plugin.json", opts).unwrap();
            writer
                .write_all(br#"{"id":"acme.notes","name":"Acme Notes","version":"1.0.0","entry":"gui.js"}"#)
                .unwrap();
            writer.start_file("notes/gui.js", opts).unwrap();
            writer
                .write_all(b"module.exports = { setup() {} };")
                .unwrap();
            writer
                .start_file("notes/skills/note-helper/SKILL.md", opts)
                .unwrap();
            writer
                .write_all(b"---\nname: note-helper\ndescription: Helps\n---\nBody\n")
                .unwrap();
            writer.finish().unwrap();
        }
        let wrapped_summary = install_from_path_into(&root, &wrapped_p3).unwrap();
        assert_eq!(wrapped_summary.id, "acme.notes");
        assert!(root.join("acme.notes/gui.js").is_file());
        assert!(
            root.join("acme.notes/skills/note-helper/SKILL.md")
                .is_file()
        );

        // 3. Rejects unsupported file extensions.
        let txt_path = work.join("readme.txt");
        std::fs::write(&txt_path, "not a plugin").unwrap();
        assert!(install_from_path_into(&root, &txt_path).is_err());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&work);
    }
}
