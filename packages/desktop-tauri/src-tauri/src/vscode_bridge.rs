//! Native Rust VS Code Bridge Hub and `pigu.pigu-bridge` extension installer.
//!
//! Mirrors `packages/gui-plugins/src/vscode/{bridge,bridge-hub}.ts`:
//! - Manages `~/.pigu/vscode-web-server/data/{Machine,User}/settings.json`
//! - Installs `pigu.pigu-bridge` into `~/.pigu/vscode-web-server/extensions/`
//! - Writes `bridge.json` (mode `0600`) so both the VS Code extension and Pigu backend tools
//!   (`packages/core/src/plugin/vscode-bridge-client.ts`) can reach `/__pigu_bridge/*`.
//! - Serves `/__pigu_bridge/{poll,reply,state,rpc}` over the loopback VS Code proxy with
//!   token authentication and per-SSH-server scope isolation.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::error::DesktopResult;

pub(crate) const EXTENSION_ID: &str = "pigu.pigu-bridge";
pub(crate) const EXTENSION_VERSION: &str = "0.0.1";
pub(crate) const EXTENSION_DIR_NAME: &str = "pigu.pigu-bridge-0.0.1";

const POLL_TIMEOUT: Duration = Duration::from_secs(25);
const CONNECTION_FRESH_MS: i64 = 35_000;

pub(crate) const EXTENSION_PACKAGE_JSON: &str = r#"{
  "name": "pigu-bridge",
  "displayName": "Pigu Bridge",
  "description": "Connects embedded VS Code Web to Pigu Desktop for instant file navigation, layout sync, and AI control.",
  "publisher": "pigu",
  "version": "0.0.1",
  "engines": {
    "vscode": "^1.70.0"
  },
  "extensionKind": [
    "workspace"
  ],
  "activationEvents": [
    "onStartupFinished"
  ],
  "main": "./extension.js"
}
"#;

pub(crate) const EXTENSION_JS: &str = r#""use strict";
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const vscode = require("vscode");

function readBridgeConfig(dataDir) {
  try {
    const raw = fs.readFileSync(path.join(dataDir, "bridge.json"), "utf8");
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed.origin === "string" && typeof parsed.token === "string") return parsed;
  } catch {}
  return null;
}

function currentFolder() {
  const ws = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders[0];
  return ws ? ws.uri.fsPath : "";
}

function toUri(filePath) {
  const ws = vscode.workspace.workspaceFolders && vscode.workspace.workspaceFolders[0];
  if (ws && ws.uri.scheme !== "file") {
    const posix = String(filePath).replace(/\\/g, "/");
    const normalized = posix.startsWith("/") ? posix : "/" + posix;
    return ws.uri.with({ path: normalized });
  }
  return vscode.Uri.file(filePath);
}

function postJson(cfg, pathname, body, query) {
  return new Promise((resolve) => {
    try {
      const url = new URL(pathname, cfg.origin);
      url.searchParams.set("token", cfg.token);
      if (query) {
        for (const [k, v] of Object.entries(query)) {
          if (v !== undefined && v !== "") url.searchParams.set(k, String(v));
        }
      }
      const data = JSON.stringify(body);
      const req = http.request(
        url,
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "Content-Length": Buffer.byteLength(data),
          },
          timeout: 5000,
        },
        (res) => {
          res.resume();
          res.on("end", () => resolve(res.statusCode || 0));
        },
      );
      req.on("error", () => resolve(0));
      req.on("timeout", () => {
        req.destroy();
        resolve(0);
      });
      req.write(data);
      req.end();
    } catch {
      resolve(0);
    }
  });
}

function collectOpenTabs() {
  const seen = new Set();
  const tabs = [];
  const groups = vscode.window.tabGroups && vscode.window.tabGroups.all ? vscode.window.tabGroups.all : [];
  for (const group of groups) {
    for (const tab of group.tabs || []) {
      const input = tab.input;
      let uri = null;
      if (input && input.uri) uri = input.uri;
      else if (input && input.modified) uri = input.modified;
      const fsPath = uri && typeof uri.fsPath === "string" ? uri.fsPath : "";
      if (fsPath && !seen.has(fsPath)) {
        seen.add(fsPath);
        tabs.push(fsPath);
      }
    }
  }
  return tabs.slice(0, 30);
}

function collectDiagnostics() {
  const entries = vscode.languages.getDiagnostics();
  const items = [];
  for (const [uri, list] of entries) {
    const fsPath = uri && typeof uri.fsPath === "string" ? uri.fsPath : "";
    if (!fsPath) continue;
    for (const diag of list) {
      if (diag.severity !== vscode.DiagnosticSeverity.Error && diag.severity !== vscode.DiagnosticSeverity.Warning) {
        continue;
      }
      items.push({
        path: fsPath,
        line: diag.range.start.line + 1,
        column: diag.range.start.character + 1,
        severity: diag.severity === vscode.DiagnosticSeverity.Error ? "error" : "warning",
        message: String(diag.message || "").slice(0, 400),
        ...(diag.source ? { source: String(diag.source) } : {}),
      });
    }
  }
  items.sort((a, b) => {
    if (a.severity !== b.severity) return a.severity === "error" ? -1 : 1;
    if (a.path !== b.path) return a.path.localeCompare(b.path);
    return a.line - b.line;
  });
  return items.slice(0, 50);
}

function collectState() {
  const editor = vscode.window.activeTextEditor;
  let activeFile;
  if (editor && editor.document && editor.document.uri) {
    const doc = editor.document;
    const sel = editor.selection;
    const rawSelection = !sel.isEmpty ? doc.getText(sel) : "";
    activeFile = {
      path: doc.uri.fsPath,
      languageId: doc.languageId,
      line: sel.active.line + 1,
      column: sel.active.character + 1,
      ...(rawSelection
        ? {
            selection: {
              startLine: sel.start.line + 1,
              endLine: sel.end.line + 1,
              text: rawSelection.slice(0, 2000),
            },
          }
        : {}),
    };
  }

  const terminals = (vscode.window.terminals || []).map((term) => ({
    name: term.name,
    active: term === vscode.window.activeTerminal,
  }));

  return {
    folder: currentFolder(),
    ...(activeFile ? { activeFile } : {}),
    openTabs: collectOpenTabs(),
    diagnostics: collectDiagnostics(),
    terminals,
    updatedAt: Date.now(),
  };
}

const managedTerminalCwds = new WeakMap();

async function handleCommand(cmd) {
  if (!cmd || typeof cmd !== "object") return { ok: true };

  if (cmd.type === "openFile" && typeof cmd.path === "string" && cmd.path) {
    const uri = toUri(cmd.path);
    if (/\.ipynb$/i.test(cmd.path)) {
      await vscode.commands.executeCommand("vscode.open", uri);
      if (cmd.reveal) {
        try {
          await vscode.commands.executeCommand("revealInExplorer", uri);
        } catch {}
      }
      return { path: cmd.path, kind: "notebook" };
    }

    const doc = await vscode.workspace.openTextDocument(uri);
    const startLine = typeof cmd.line === "number" && cmd.line > 0 ? Math.max(0, Math.floor(cmd.line) - 1) : undefined;
    const endLine =
      typeof cmd.endLine === "number" && cmd.endLine > 0 ? Math.max(startLine ?? 0, Math.floor(cmd.endLine) - 1) : startLine;
    const selection = startLine !== undefined ? new vscode.Range(startLine, 0, endLine ?? startLine, 0) : undefined;

    await vscode.window.showTextDocument(doc, {
      preview: false,
      preserveFocus: Boolean(cmd.preserveFocus),
      ...(selection ? { selection } : {}),
    });

    if (cmd.reveal) {
      try {
        await vscode.commands.executeCommand("revealInExplorer", uri);
      } catch {}
    }

    return {
      path: cmd.path,
      ...(startLine !== undefined ? { line: startLine + 1 } : {}),
      ...(endLine !== undefined ? { endLine: endLine + 1 } : {}),
    };
  }

  if (cmd.type === "openDiff" && typeof cmd.path === "string" && cmd.path) {
    const targetUri = toUri(cmd.path);
    if (typeof cmd.comparePath === "string" && cmd.comparePath) {
      const compareUri = toUri(cmd.comparePath);
      const title =
        typeof cmd.title === "string" && cmd.title
          ? cmd.title
          : path.basename(cmd.comparePath) + " \u2194 " + path.basename(cmd.path);
      await vscode.commands.executeCommand("vscode.diff", compareUri, targetUri, title);
      return { opened: "diff", path: cmd.path, comparePath: cmd.comparePath };
    }

    try {
      await vscode.commands.executeCommand("git.openChange", targetUri);
      return { opened: "git-diff", path: cmd.path };
    } catch {
      const doc = await vscode.workspace.openTextDocument(targetUri);
      await vscode.window.showTextDocument(doc, { preview: false, preserveFocus: false });
      return { opened: "file", path: cmd.path };
    }
  }

  if (cmd.type === "setSidebar") {
    if (cmd.visible) {
      await vscode.commands.executeCommand("workbench.view.explorer");
      if (typeof cmd.revealPath === "string" && cmd.revealPath) {
        try {
          await vscode.commands.executeCommand("revealInExplorer", toUri(cmd.revealPath));
        } catch {}
      }
      return { visible: true, ...(cmd.revealPath ? { revealed: cmd.revealPath } : {}) };
    }
    await vscode.commands.executeCommand("workbench.action.closeSidebar");
    return { visible: false };
  }

  if (cmd.type === "setTerminal") {
    if (cmd.visible) {
      const term = vscode.window.activeTerminal || vscode.window.terminals[0] || vscode.window.createTerminal();
      term.show(true);
      return { visible: true, terminal: term.name };
    }
    await vscode.commands.executeCommand("workbench.action.closePanel");
    return { visible: false };
  }

  if (cmd.type === "runInTerminal" && typeof cmd.command === "string" && cmd.command.trim()) {
    const requestedName = typeof cmd.name === "string" && cmd.name.trim() ? cmd.name.trim() : "";
    const desiredCwd = typeof cmd.cwd === "string" && cmd.cwd ? cmd.cwd : currentFolder() || "";
    const allTerminals = vscode.window.terminals || [];
    let existing = null;
    if (requestedName) {
      existing = allTerminals.find((t) => t.name === requestedName) || null;
    } else {
      existing =
        allTerminals.find((t) => {
          if (t.name !== "Pigu" && !managedTerminalCwds.has(t)) return false;
          const recordedCwd = managedTerminalCwds.get(t);
          return !desiredCwd || !recordedCwd || recordedCwd === desiredCwd;
        }) || null;
    }
    const term =
      existing ||
      vscode.window.createTerminal({
        name: requestedName || "Pigu",
        ...(desiredCwd ? { cwd: desiredCwd } : {}),
      });
    if (!existing && desiredCwd) {
      managedTerminalCwds.set(term, desiredCwd);
    }
    const shown = cmd.show !== false;
    if (shown) term.show(true);
    term.sendText(cmd.command, true);
    return { terminal: term.name, command: cmd.command, shown };
  }

  if (cmd.type === "setTheme" && (cmd.theme === "dark" || cmd.theme === "light")) {
    const nextTheme = cmd.theme === "light" ? "Default Light Modern" : "Default Dark Modern";
    await vscode.workspace
      .getConfiguration("workbench")
      .update("colorTheme", nextTheme, vscode.ConfigurationTarget.Global);
    return { theme: cmd.theme, colorTheme: nextTheme };
  }

  if (cmd.type === "closeActiveEditor") {
    await vscode.commands.executeCommand("workbench.action.closeActiveEditor");
    return { closed: true };
  }

  if (cmd.type === "getState") {
    return collectState();
  }

  return { ok: true };
}

function activate(context) {
  const dataDir = path.resolve(__dirname, "..", "..");
  const clientId = crypto.randomUUID();
  const activatedAtMs = Date.now();
  const activatedAt = String(activatedAtMs);
  const buildClientQuery = (cfg) => {
    const query = { clientId, activatedAt, ageMs: String(Math.max(0, Date.now() - activatedAtMs)) };
    if (cfg && typeof cfg.serverID === "string" && cfg.serverID) {
      query.serverID = cfg.serverID;
    }
    return query;
  };
  let stopped = false;
  let activeReq = null;
  let retryTimer = null;
  let stateTimer = null;

  const stop = () => {
    stopped = true;
    if (retryTimer) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
    if (stateTimer) {
      clearTimeout(stateTimer);
      stateTimer = null;
    }
    if (activeReq) {
      activeReq.destroy();
      activeReq = null;
    }
  };

  const pushStateNow = () => {
    if (stopped) return;
    const cfg = readBridgeConfig(dataDir);
    if (!cfg) return;
    void postJson(cfg, "/__pigu_bridge/state", collectState(), buildClientQuery(cfg)).then((status) => {
      if (status === 410) stop();
    });
  };

  const pushStateDebounced = (delayMs = 300) => {
    if (stopped) return;
    if (stateTimer) clearTimeout(stateTimer);
    stateTimer = setTimeout(() => {
      stateTimer = null;
      pushStateNow();
    }, delayMs);
  };

  const schedule = (delayMs) => {
    if (stopped) return;
    if (retryTimer) clearTimeout(retryTimer);
    retryTimer = setTimeout(poll, delayMs);
  };

  const poll = () => {
    if (stopped) return;
    const cfg = readBridgeConfig(dataDir);
    if (!cfg) {
      schedule(1000);
      return;
    }

    const folder = currentFolder();
    let url;
    try {
      url = new URL("/__pigu_bridge/poll", cfg.origin);
      url.searchParams.set("token", cfg.token);
      url.searchParams.set("clientId", clientId);
      url.searchParams.set("activatedAt", activatedAt);
      url.searchParams.set("ageMs", String(Math.max(0, Date.now() - activatedAtMs)));
      if (typeof cfg.serverID === "string" && cfg.serverID) url.searchParams.set("serverID", cfg.serverID);
      if (folder) url.searchParams.set("folder", folder);
    } catch {
      schedule(1500);
      return;
    }

    const req = http.get(url, (res) => {
      activeReq = null;
      if (stopped) return;
      const chunks = [];
      res.on("data", (chunk) => chunks.push(chunk));
      res.on("end", async () => {
        if (stopped) return;
        if (res.statusCode === 410) {
          stop();
          return;
        }
        if (res.statusCode === 200) {
          try {
            const payload = JSON.parse(Buffer.concat(chunks).toString("utf8"));
            const commands = Array.isArray(payload.commands) ? payload.commands : [];
            for (const cmd of commands) {
              try {
                const result = await handleCommand(cmd);
                if (cmd && typeof cmd.id === "string" && cmd.id) {
                  await postJson(cfg, "/__pigu_bridge/reply", { id: cmd.id, ok: true, result }, buildClientQuery(cfg));
                }
              } catch (err) {
                if (cmd && typeof cmd.id === "string" && cmd.id) {
                  const message = err instanceof Error ? err.message : String(err);
                  await postJson(cfg, "/__pigu_bridge/reply", { id: cmd.id, ok: false, error: message }, buildClientQuery(cfg));
                }
              }
            }
            pushStateDebounced(150);
          } catch {}
          schedule(50);
          return;
        }
        schedule(res.statusCode === 204 ? 120 : 1200);
      });
    });

    activeReq = req;
    req.setTimeout(35000, () => {
      req.destroy();
    });
    req.on("error", () => {
      activeReq = null;
      schedule(1200);
    });
  };

  context.subscriptions.push(
    vscode.window.onDidChangeActiveTextEditor(() => pushStateDebounced(250)),
    vscode.window.onDidChangeTextEditorSelection(() => pushStateDebounced(450)),
    vscode.languages.onDidChangeDiagnostics(() => pushStateDebounced(450)),
    vscode.window.onDidOpenTerminal(() => pushStateDebounced(200)),
    vscode.window.onDidCloseTerminal(() => pushStateDebounced(200)),
    vscode.window.onDidChangeActiveTerminal(() => pushStateDebounced(200)),
  );

  if (vscode.window.tabGroups && typeof vscode.window.tabGroups.onDidChangeTabs === "function") {
    context.subscriptions.push(vscode.window.tabGroups.onDidChangeTabs(() => pushStateDebounced(250)));
  }

  poll();
  pushStateDebounced(400);

  context.subscriptions.push({
    dispose() {
      stop();
    },
  });
}

function deactivate() {}

module.exports = { activate, deactivate };
"#;

/// Resolves the active user's home directory safely across Unix and Windows (`USERPROFILE` first
/// on Windows so Git Bash / MSYS POSIX `HOME` values do not break native paths).
pub(crate) fn resolve_user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(strip_windows_extended_prefix(
                &profile.to_string_lossy(),
            )));
        }
        if let (Some(drive), Some(path)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(PathBuf::from(strip_windows_extended_prefix(
                &combined.to_string_lossy(),
            )));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir() || !p.to_string_lossy().starts_with('/'))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
    }
}

/// Returns `~/.pigu/vscode-web-server`.
pub(crate) fn server_data_dir() -> PathBuf {
    let home = resolve_user_home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".pigu").join("vscode-web-server")
}

/// Builds the minimal VS Code workbench settings JSON object.
pub(crate) fn build_minimal_settings_value(theme: Option<&str>) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    map.insert("workbench.activityBar.location".into(), json!("hidden"));
    map.insert("workbench.sideBar.location".into(), json!("right"));
    map.insert("workbench.layoutControl.enabled".into(), json!(false));
    map.insert("window.commandCenter".into(), json!(false));
    map.insert("window.menuBarVisibility".into(), json!("hidden"));
    map.insert("workbench.startupEditor".into(), json!("none"));
    map.insert(
        "workbench.secondarySideBar.defaultVisibility".into(),
        json!("hidden"),
    );
    map.insert("editor.minimap.enabled".into(), json!(false));
    map.insert("security.workspace.trust.enabled".into(), json!(false));
    map.insert("window.confirmBeforeClose".into(), json!("never"));
    map.insert("chat.disableAIFeatures".into(), json!(true));
    map.insert("telemetry.telemetryLevel".into(), json!("off"));
    if let Some(t) = theme {
        let color_theme = if t == "light" {
            "Default Light Modern"
        } else {
            "Default Dark Modern"
        };
        map.insert("workbench.colorTheme".into(), json!(color_theme));
    }
    map
}

/// Writes minimal VS Code editor settings into both `data/Machine/settings.json` and `data/User/settings.json`.
pub(crate) fn write_minimal_editor_settings(data_dir: &Path, theme: Option<&str>) {
    let machine = data_dir.join("data").join("Machine").join("settings.json");
    let user = data_dir.join("data").join("User").join("settings.json");
    write_merged_settings(&machine, theme);
    write_merged_settings(&user, theme);
}

fn write_merged_settings(path: &Path, theme: Option<&str>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut existing = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    for (k, v) in build_minimal_settings_value(theme) {
        existing.insert(k, v);
    }
    if let Ok(serialized) = serde_json::to_string_pretty(&Value::Object(existing)) {
        let _ = std::fs::write(path, format!("{serialized}\n"));
    }
}

/// Writes `~/.pigu/vscode-web-server/bridge.json` with restrictive Unix permissions (`0600`).
pub(crate) fn write_bridge_config(
    data_dir: &Path,
    origin: &str,
    token: &str,
    server_id: Option<&str>,
) -> DesktopResult<()> {
    std::fs::create_dir_all(data_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700));
    }

    let mut obj = serde_json::Map::new();
    obj.insert("origin".into(), Value::String(origin.to_owned()));
    obj.insert("token".into(), Value::String(token.to_owned()));
    if let Some(sid) = server_id {
        obj.insert("serverID".into(), Value::String(sid.to_owned()));
    }

    let config_path = data_dir.join("bridge.json");
    let content = format!("{}\n", serde_json::to_string_pretty(&Value::Object(obj))?);
    std::fs::write(&config_path, content)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Installs `pigu.pigu-bridge` into `data_dir/extensions/` and registers it in `extensions.json`.
pub(crate) fn ensure_bridge_extension(data_dir: &Path) -> DesktopResult<()> {
    let extensions_dir = data_dir.join("extensions");
    let ext_dir = extensions_dir.join(EXTENSION_DIR_NAME);
    std::fs::create_dir_all(&ext_dir)?;
    std::fs::write(ext_dir.join("package.json"), EXTENSION_PACKAGE_JSON)?;
    std::fs::write(ext_dir.join("extension.js"), EXTENSION_JS)?;

    let registry_path = extensions_dir.join("extensions.json");
    let existing = std::fs::read_to_string(&registry_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
        .unwrap_or_default();

    let mut filtered: Vec<Value> = existing
        .into_iter()
        .filter(|entry| {
            entry
                .get("identifier")
                .and_then(|id| id.get("id"))
                .and_then(Value::as_str)
                != Some(EXTENSION_ID)
        })
        .collect();

    let normalized_path = ext_dir.to_string_lossy().replace('\\', "/");
    let uri_path = if normalized_path.starts_with('/') {
        normalized_path
    } else {
        format!("/{normalized_path}")
    };

    filtered.push(json!({
        "identifier": { "id": EXTENSION_ID },
        "version": EXTENSION_VERSION,
        "location": {
            "$mid": 1,
            "path": uri_path,
            "scheme": "file"
        },
        "relativeLocation": EXTENSION_DIR_NAME,
        "metadata": {
            "installedTimestamp": now_millis(),
            "pinned": false,
            "source": "vsix"
        }
    }));

    let serialized = serde_json::to_string_pretty(&filtered)?;
    std::fs::write(&registry_path, format!("{serialized}\n"))?;
    Ok(())
}

/// Normalizes a local folder path (resolving symlinks if present and stripping Windows `\\?\` prefixes).
pub(crate) fn normalize_bridge_folder(folder: &str) -> String {
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = Path::new(trimmed);
    if let Ok(canon) = std::fs::canonicalize(path) {
        return strip_windows_extended_prefix(&canon.to_string_lossy());
    }
    strip_windows_extended_prefix(trimmed)
        .trim_end_matches(['/', '\\'])
        .to_owned()
}

fn strip_windows_extended_prefix(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
}

/// Normalizes a `(folder, server_id)` pair into a canonical Bridge Hub scope key.
pub(crate) fn normalize_bridge_scope(folder: &str, server_id: Option<&str>) -> String {
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let server = server_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "local");
    let Some(server) = server else {
        return normalize_bridge_folder(trimmed);
    };

    let posix_raw = trimmed.replace('\\', "/");
    if posix_raw == "~" || posix_raw.starts_with("~/") {
        let clean = if posix_raw.len() > 1 {
            posix_raw.trim_end_matches('/')
        } else {
            &posix_raw
        };
        return format!("{server}\0{clean}");
    }

    let clean = normalize_posix_path(&posix_raw);
    format!("{server}\0{clean}")
}

fn normalize_posix_path(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg);
        }
    }
    if parts.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", parts.join("/"))
    }
}

#[derive(Debug, Clone)]
enum BridgeAuth {
    Local,
    Remote { server_id: String },
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
enum BridgeRpcResult {
    Ok { ok: bool, result: Value },
    Err { ok: bool, error: String },
}

struct PendingWaiter {
    id: u64,
    tx: oneshot::Sender<(Vec<Value>, bool)>,
}

struct PendingReply {
    server_id: Option<String>,
    tx: oneshot::Sender<BridgeRpcResult>,
}

type ActivateCallback = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;
type FolderOpenCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

struct BridgeHubInner {
    next_waiter_id: u64,
    queues: HashMap<String, Vec<Value>>,
    waiters: HashMap<String, HashMap<String, PendingWaiter>>,
    pending_replies: HashMap<String, PendingReply>,
    snapshots: HashMap<String, Value>,
    last_seen_at: HashMap<String, i64>,
    active_clients: HashMap<String, HashSet<String>>,
    revoked_clients: HashSet<String>,
    min_activated_at: HashMap<String, i64>,
    remote_tokens: HashMap<String, String>,
    server_to_token: HashMap<String, String>,
}

/// Long-polling command & editor-state hub bridging Pigu Desktop, AI tools, and VS Code extensions.
#[derive(Clone)]
pub(crate) struct BridgeHub {
    local_token: String,
    inner: Arc<Mutex<BridgeHubInner>>,
    on_activate: ActivateCallback,
    is_folder_open: FolderOpenCheck,
}

impl BridgeHub {
    /// Creates a new Bridge Hub with a local auth token and host callbacks.
    pub(crate) fn new(
        local_token: String,
        on_activate: ActivateCallback,
        is_folder_open: FolderOpenCheck,
    ) -> Self {
        Self {
            local_token,
            inner: Arc::new(Mutex::new(BridgeHubInner {
                next_waiter_id: 1,
                queues: HashMap::new(),
                waiters: HashMap::new(),
                pending_replies: HashMap::new(),
                snapshots: HashMap::new(),
                last_seen_at: HashMap::new(),
                active_clients: HashMap::new(),
                revoked_clients: HashSet::new(),
                min_activated_at: HashMap::new(),
                remote_tokens: HashMap::new(),
                server_to_token: HashMap::new(),
            })),
            on_activate,
            is_folder_open,
        }
    }

    /// Returns the local bridge authentication token.
    pub(crate) fn local_token(&self) -> &str {
        &self.local_token
    }

    /// Registers a server-scoped token for a remote SSH VS Code instance.
    pub(crate) fn register_server_token(&self, server_id: &str, token: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(prev) = guard.server_to_token.remove(server_id) {
                guard.remote_tokens.remove(&prev);
            }
            guard
                .server_to_token
                .insert(server_id.to_owned(), token.to_owned());
            guard
                .remote_tokens
                .insert(token.to_owned(), server_id.to_owned());
        }
    }

    /// Revokes any registered bridge token for `server_id`.
    pub(crate) fn revoke_server_token(&self, server_id: &str) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(prev) = guard.server_to_token.remove(server_id)
        {
            guard.remote_tokens.remove(&prev);
        }
    }

    /// Enqueues commands for `(directory, server_id)`, delivering immediately if a poll waiter is live.
    pub(crate) fn enqueue(
        &self,
        directory: &str,
        commands: Vec<Value>,
        server_id: Option<&str>,
    ) -> bool {
        if commands.is_empty() {
            return false;
        }
        let key = normalize_bridge_scope(directory, server_id);
        if key.is_empty() {
            return false;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return false;
        };
        if self.deliver_to_live_waiter_locked(&mut guard, &key, &commands) {
            return true;
        }
        guard.queues.entry(key).or_default().extend(commands);
        false
    }

    /// Broadcasts a theme update (`"dark"` or `"light"`) to all connected VS Code extensions.
    pub(crate) fn broadcast_theme(&self, theme: &str) {
        let cmd = json!({ "type": "setTheme", "theme": theme });
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let keys: Vec<String> = guard.waiters.keys().cloned().collect();
        for key in keys {
            if !(self.is_folder_open)(&key) {
                continue;
            }
            if let Some(folder_waiters) = guard.waiters.remove(&key) {
                for (_, waiter) in folder_waiters {
                    let _ = waiter.tx.send((vec![cmd.clone()], false));
                }
            }
        }
    }

    /// Marks a folder as opening/reloading, revoking stale extension clients so only the fresh view polls.
    pub(crate) fn mark_folder_opening(&self, directory: &str, server_id: Option<&str>) {
        let key = normalize_bridge_scope(directory, server_id);
        if key.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            revoke_folder_clients_locked(&mut guard, &key);
        }
    }

    /// Marks a folder as closed, revoking active extension clients and clearing queued commands.
    pub(crate) fn mark_folder_closed(&self, directory: &str, server_id: Option<&str>) {
        let key = normalize_bridge_scope(directory, server_id);
        if key.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            revoke_folder_clients_locked(&mut guard, &key);
            guard.queues.remove(&key);
        }
    }

    /// Disposes all pending waiters and replies cleanly on shutdown.
    pub(crate) fn dispose(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            for (_, folder_waiters) in guard.waiters.drain() {
                for (_, waiter) in folder_waiters {
                    let _ = waiter.tx.send((Vec::new(), false));
                }
            }
            for (_, pending) in guard.pending_replies.drain() {
                let _ = pending.tx.send(BridgeRpcResult::Err {
                    ok: false,
                    error: "VS Code bridge closed".into(),
                });
            }
            guard.queues.clear();
            guard.snapshots.clear();
            guard.last_seen_at.clear();
            guard.active_clients.clear();
            guard.revoked_clients.clear();
            guard.min_activated_at.clear();
            guard.remote_tokens.clear();
            guard.server_to_token.clear();
        }
    }

    /// Builds the `axum::Router` serving `/__pigu_bridge/*`.
    pub(crate) fn router(&self) -> Router {
        Router::new()
            .route("/__pigu_bridge/poll", get(handle_poll))
            .route("/__pigu_bridge/reply", post(handle_reply))
            .route(
                "/__pigu_bridge/state",
                get(handle_state_get).post(handle_state_post),
            )
            .route("/__pigu_bridge/rpc", post(handle_rpc))
            .with_state(self.clone())
    }

    fn resolve_auth(&self, headers: &HeaderMap, query_token: Option<&str>) -> Option<BridgeAuth> {
        let token = query_token.filter(|t| !t.is_empty()).or_else(|| {
            headers
                .get(AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
        })?;

        if token == self.local_token {
            return Some(BridgeAuth::Local);
        }

        let guard = self.inner.lock().ok()?;
        guard
            .remote_tokens
            .get(token)
            .map(|sid| BridgeAuth::Remote {
                server_id: sid.clone(),
            })
    }

    fn has_open_view(&self, folder_key: &str) -> bool {
        !folder_key.is_empty() && (self.is_folder_open)(folder_key)
    }

    fn is_connected_locked(&self, guard: &BridgeHubInner, folder_key: &str) -> bool {
        if !self.has_open_view(folder_key) {
            return false;
        }
        if guard.waiters.get(folder_key).is_some_and(|m| !m.is_empty()) {
            return true;
        }
        guard
            .last_seen_at
            .get(folder_key)
            .is_some_and(|seen| now_millis() - *seen <= CONNECTION_FRESH_MS)
    }

    fn deliver_to_live_waiter_locked(
        &self,
        guard: &mut BridgeHubInner,
        key: &str,
        commands: &[Value],
    ) -> bool {
        if !self.has_open_view(key) {
            return false;
        }
        let Some(folder_waiters) = guard.waiters.get_mut(key) else {
            return false;
        };
        let Some(latest_client_key) = folder_waiters
            .iter()
            .max_by_key(|(_, w)| w.id)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        let Some(waiter) = folder_waiters.remove(&latest_client_key) else {
            return false;
        };
        if folder_waiters.is_empty() {
            guard.waiters.remove(key);
        }
        waiter.tx.send((commands.to_vec(), false)).is_ok()
    }

    fn validate_client_locked(
        &self,
        guard: &mut BridgeHubInner,
        folder_key: &str,
        client_id: Option<&str>,
        age_ms: Option<i64>,
        activated_at: Option<i64>,
    ) -> ClientVerdict {
        let client_id = client_id.unwrap_or("");
        if !client_id.is_empty() && guard.revoked_clients.contains(client_id) {
            return ClientVerdict::Gone;
        }
        if folder_key.is_empty() {
            return ClientVerdict::Closed;
        }
        if let Some(&min_ts) = guard.min_activated_at.get(folder_key) {
            let is_stale = if let Some(age) = age_ms.filter(|&a| a >= 0) {
                now_millis() - age + 1_500 < min_ts
            } else {
                activated_at.is_some_and(|ts| ts < min_ts)
            };
            if is_stale {
                if !client_id.is_empty() {
                    guard.revoked_clients.insert(client_id.to_owned());
                }
                return ClientVerdict::Gone;
            }
        }
        if !self.has_open_view(folder_key) {
            if !client_id.is_empty() {
                guard.revoked_clients.insert(client_id.to_owned());
                return ClientVerdict::Gone;
            }
            return ClientVerdict::Closed;
        }
        if !client_id.is_empty() {
            guard
                .active_clients
                .entry(folder_key.to_owned())
                .or_default()
                .insert(client_id.to_owned());
        }
        ClientVerdict::Ok
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientVerdict {
    Ok,
    Closed,
    Gone,
}

fn revoke_folder_clients_locked(guard: &mut BridgeHubInner, folder_key: &str) {
    if let Some(clients) = guard.active_clients.remove(folder_key) {
        for id in clients {
            guard.revoked_clients.insert(id);
        }
    }
    guard
        .min_activated_at
        .insert(folder_key.to_owned(), now_millis());
    if let Some(folder_waiters) = guard.waiters.remove(folder_key) {
        for (_, waiter) in folder_waiters {
            let _ = waiter.tx.send((Vec::new(), true));
        }
    }
    guard.snapshots.remove(folder_key);
    guard.last_seen_at.remove(folder_key);
}

#[derive(Debug, Deserialize)]
struct BridgeQuery {
    token: Option<String>,
    folder: Option<String>,
    #[serde(rename = "serverID")]
    server_id: Option<String>,
    #[serde(rename = "clientId")]
    client_id: Option<String>,
    #[serde(rename = "activatedAt")]
    activated_at: Option<String>,
    #[serde(rename = "ageMs")]
    age_ms: Option<String>,
}

async fn handle_poll(
    State(hub): State<BridgeHub>,
    headers: HeaderMap,
    Query(query): Query<BridgeQuery>,
) -> Response {
    let Some(auth) = hub.resolve_auth(&headers, query.token.as_deref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if let BridgeAuth::Remote { ref server_id } = auth
        && query.server_id.as_deref() != Some(server_id.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }

    let folder_key = normalize_bridge_scope(
        query.folder.as_deref().unwrap_or(""),
        query.server_id.as_deref(),
    );
    let age_ms = query.age_ms.as_deref().and_then(|s| s.parse::<i64>().ok());
    let activated_at = query
        .activated_at
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok());
    let client_key = query
        .client_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("__anon__")
        .to_owned();

    let (waiter_id, rx) = {
        let Ok(mut guard) = hub.inner.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        match hub.validate_client_locked(
            &mut guard,
            &folder_key,
            query.client_id.as_deref(),
            age_ms,
            activated_at,
        ) {
            ClientVerdict::Gone => return StatusCode::GONE.into_response(),
            ClientVerdict::Closed => return StatusCode::NO_CONTENT.into_response(),
            ClientVerdict::Ok => {}
        }

        guard.last_seen_at.insert(folder_key.clone(), now_millis());

        if let Some(queued) = guard.queues.remove(&folder_key)
            && !queued.is_empty()
        {
            return (StatusCode::OK, axum::Json(json!({ "commands": queued }))).into_response();
        }

        let waiter_id = guard.next_waiter_id;
        guard.next_waiter_id += 1;
        let (tx, rx) = oneshot::channel();
        let folder_waiters = guard.waiters.entry(folder_key.clone()).or_default();
        if let Some(prev) =
            folder_waiters.insert(client_key.clone(), PendingWaiter { id: waiter_id, tx })
        {
            let _ = prev.tx.send((Vec::new(), false));
        }
        (waiter_id, rx)
    };

    let result = tokio::time::timeout(POLL_TIMEOUT, rx).await;

    if let Ok(mut guard) = hub.inner.lock()
        && let Some(folder_waiters) = guard.waiters.get_mut(&folder_key)
        && folder_waiters
            .get(&client_key)
            .is_some_and(|w| w.id == waiter_id)
    {
        folder_waiters.remove(&client_key);
        if folder_waiters.is_empty() {
            guard.waiters.remove(&folder_key);
        }
    }

    match result {
        Ok(Ok((_, true))) => StatusCode::GONE.into_response(),
        Ok(Ok((commands, false))) if !commands.is_empty() => {
            (StatusCode::OK, axum::Json(json!({ "commands": commands }))).into_response()
        }
        _ => StatusCode::NO_CONTENT.into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct ReplyPayload {
    id: String,
    ok: bool,
    result: Option<Value>,
    error: Option<String>,
}

async fn handle_reply(
    State(hub): State<BridgeHub>,
    headers: HeaderMap,
    Query(query): Query<BridgeQuery>,
    body: String,
) -> Response {
    let Some(auth) = hub.resolve_auth(&headers, query.token.as_deref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(payload) = serde_json::from_str::<ReplyPayload>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({ "ok": false, "error": "Malformed reply payload" })),
        )
            .into_response();
    };

    let Ok(mut guard) = hub.inner.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if let Some(pending) = guard.pending_replies.get(&payload.id)
        && let BridgeAuth::Remote { ref server_id } = auth
        && pending.server_id.as_deref() != Some(server_id.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(pending) = guard.pending_replies.remove(&payload.id) {
        let reply = if payload.ok {
            BridgeRpcResult::Ok {
                ok: true,
                result: payload.result.unwrap_or(Value::Null),
            }
        } else {
            BridgeRpcResult::Err {
                ok: false,
                error: payload
                    .error
                    .unwrap_or_else(|| "VS Code command failed".into()),
            }
        };
        let _ = pending.tx.send(reply);
    }

    (StatusCode::OK, axum::Json(json!({ "ok": true }))).into_response()
}

async fn handle_state_post(
    State(hub): State<BridgeHub>,
    headers: HeaderMap,
    Query(query): Query<BridgeQuery>,
    body: String,
) -> Response {
    let Some(auth) = hub.resolve_auth(&headers, query.token.as_deref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if let BridgeAuth::Remote { ref server_id } = auth
        && query.server_id.as_deref() != Some(server_id.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }

    let Ok(snapshot) = serde_json::from_str::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({ "ok": false, "error": "Malformed state payload" })),
        )
            .into_response();
    };

    let folder = snapshot.get("folder").and_then(Value::as_str).unwrap_or("");
    let key = normalize_bridge_scope(folder, query.server_id.as_deref());
    let age_ms = query.age_ms.as_deref().and_then(|s| s.parse::<i64>().ok());
    let activated_at = query
        .activated_at
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok());

    let Ok(mut guard) = hub.inner.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let verdict = hub.validate_client_locked(
        &mut guard,
        &key,
        query.client_id.as_deref(),
        age_ms,
        activated_at,
    );
    if verdict == ClientVerdict::Gone {
        return StatusCode::GONE.into_response();
    }
    if !key.is_empty() && verdict == ClientVerdict::Ok {
        guard.snapshots.insert(key.clone(), snapshot);
        guard.last_seen_at.insert(key, now_millis());
    }

    (StatusCode::OK, axum::Json(json!({ "ok": true }))).into_response()
}

async fn handle_state_get(
    State(hub): State<BridgeHub>,
    headers: HeaderMap,
    Query(query): Query<BridgeQuery>,
) -> Response {
    let Some(auth) = hub.resolve_auth(&headers, query.token.as_deref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if let BridgeAuth::Remote { ref server_id } = auth
        && query.server_id.as_deref() != Some(server_id.as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }

    let key = normalize_bridge_scope(
        query.folder.as_deref().unwrap_or(""),
        query.server_id.as_deref(),
    );
    let Ok(guard) = hub.inner.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let connected = hub.is_connected_locked(&guard, &key);
    let snapshot = if connected && !key.is_empty() {
        guard.snapshots.get(&key).cloned()
    } else {
        None
    };

    (
        StatusCode::OK,
        axum::Json(json!({
            "active": connected && snapshot.is_some(),
            "connected": connected,
            "state": snapshot,
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct RpcRequest {
    directory: String,
    #[serde(rename = "serverID")]
    server_id: Option<String>,
    command: Value,
    #[serde(rename = "autoOpen")]
    auto_open: Option<bool>,
    #[serde(rename = "timeoutMs")]
    timeout_ms: Option<u64>,
}

async fn handle_rpc(
    State(hub): State<BridgeHub>,
    headers: HeaderMap,
    Query(query): Query<BridgeQuery>,
    body: String,
) -> Response {
    let Some(auth) = hub.resolve_auth(&headers, query.token.as_deref()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(req) = serde_json::from_str::<RpcRequest>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({ "ok": false, "error": "Malformed RPC request" })),
        )
            .into_response();
    };

    if let BridgeAuth::Remote { ref server_id } = auth
        && req.server_id.as_deref() != Some(server_id.as_str())
    {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({
                "ok": false,
                "error": "Bridge token is not authorized for the requested server scope"
            })),
        )
            .into_response();
    }

    let key = normalize_bridge_scope(&req.directory, req.server_id.as_deref());
    if key.is_empty() {
        return (
            StatusCode::OK,
            axum::Json(json!({ "ok": false, "error": "Workspace directory is required" })),
        )
            .into_response();
    }

    let cmd_type = req
        .command
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();

    let connected = {
        let Ok(guard) = hub.inner.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        hub.is_connected_locked(&guard, &key)
    };

    let auto_open = req.auto_open.unwrap_or(false);
    if !connected && !auto_open {
        return (
            StatusCode::OK,
            axum::Json(json!({
                "ok": false,
                "error": "VS Code is not connected for this workspace"
            })),
        )
            .into_response();
    }

    if !connected && auto_open {
        (hub.on_activate)(&req.directory, req.server_id.as_deref());
    }

    let id = Uuid::new_v4().to_string();
    let timeout_ms = req
        .timeout_ms
        .unwrap_or(if connected { 8_000 } else { 25_000 });
    let mut tagged_cmd = req.command;
    if let Some(obj) = tagged_cmd.as_object_mut() {
        obj.insert("id".into(), Value::String(id.clone()));
    }

    let (tx, rx) = oneshot::channel();
    {
        let Ok(mut guard) = hub.inner.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        guard.pending_replies.insert(
            id.clone(),
            PendingReply {
                server_id: req.server_id.clone(),
                tx,
            },
        );
        if !hub.deliver_to_live_waiter_locked(&mut guard, &key, std::slice::from_ref(&tagged_cmd)) {
            guard
                .queues
                .entry(key.clone())
                .or_default()
                .push(tagged_cmd);
        }
    }

    let outcome =
        if let Ok(Ok(reply)) = tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            reply
        } else {
            if let Ok(mut guard) = hub.inner.lock() {
                guard.pending_replies.remove(&id);
                if let Some(q) = guard.queues.get_mut(&key) {
                    q.retain(|item| item.get("id").and_then(Value::as_str) != Some(id.as_str()));
                    if q.is_empty() {
                        guard.queues.remove(&key);
                    }
                }
            }
            BridgeRpcResult::Err {
                ok: false,
                error: format!("Timed out waiting for VS Code ({cmd_type})"),
            }
        };

    (StatusCode::OK, axum::Json(outcome)).into_response()
}

fn now_millis() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    i64::try_from(millis).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_local_and_remote_bridge_scopes() {
        assert_eq!(normalize_bridge_scope("  ", None), "");
        assert_eq!(
            normalize_bridge_scope("/opt/app/../repo/", Some("ssh:gpu-1")),
            "ssh:gpu-1\0/opt/repo"
        );
        assert_eq!(
            normalize_bridge_scope("~/proj/", Some("ssh:gpu-1")),
            "ssh:gpu-1\0~/proj"
        );
        assert_eq!(
            normalize_bridge_scope("~", Some("ssh:gpu-1")),
            "ssh:gpu-1\0~"
        );
    }

    #[test]
    fn strips_windows_extended_length_prefix() {
        assert_eq!(
            strip_windows_extended_prefix(r"\\?\C:\Users\al\pigu"),
            r"C:\Users\al\pigu"
        );
        assert_eq!(
            strip_windows_extended_prefix(r"\\?\UNC\server\share\repo"),
            r"\\server\share\repo"
        );
        assert_eq!(
            strip_windows_extended_prefix("/Volumes/AntL/pigu"),
            "/Volumes/AntL/pigu"
        );
    }
}
