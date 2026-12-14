import fs from "node:fs"
import path from "node:path"
import { Option, Schema } from "effect"

export const EXTENSION_ID = "pigu.pigu-bridge"

export const EXTENSION_VERSION = "0.0.1"

export const EXTENSION_DIR_NAME = `${EXTENSION_ID}-${EXTENSION_VERSION}`

const ExtensionsRegistry = Schema.fromJsonString(Schema.Array(Schema.Record(Schema.String, Schema.Json)))

const decodeRegistry = Schema.decodeUnknownOption(ExtensionsRegistry)

const ExtensionIdentifier = Schema.Struct({ id: Schema.String })

const decodeIdentifier = Schema.decodeUnknownOption(ExtensionIdentifier)

export const EXTENSION_PACKAGE_JSON = {
  name: "pigu-bridge",
  displayName: "Pigu Bridge",
  description: "Connects embedded VS Code Web to Pigu Desktop for instant file navigation, layout sync, and AI control.",
  publisher: "pigu",
  version: EXTENSION_VERSION,
  engines: { vscode: "^1.70.0" },
  extensionKind: ["workspace"],
  activationEvents: ["onStartupFinished"],
  main: "./extension.js",
}

export const EXTENSION_JS = `"use strict";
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
    const posix = String(filePath).replace(/\\\\/g, "/");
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
    if (/\\.ipynb$/i.test(cmd.path)) {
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
          : path.basename(cmd.comparePath) + " ↔ " + path.basename(cmd.path);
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
`

export type OpenFileBridgeCommand = {
  type: "openFile"
  path: string
  line?: number
  endLine?: number
  preserveFocus?: boolean
  reveal?: boolean
}

export type OpenDiffBridgeCommand = {
  type: "openDiff"
  path: string
  comparePath?: string
  title?: string
}

export type SetSidebarBridgeCommand = {
  type: "setSidebar"
  visible: boolean
  revealPath?: string
}

export type SetTerminalBridgeCommand = {
  type: "setTerminal"
  visible: boolean
}

export type RunInTerminalBridgeCommand = {
  type: "runInTerminal"
  command: string
  name?: string
  cwd?: string
  show?: boolean
}

export type CloseActiveEditorBridgeCommand = {
  type: "closeActiveEditor"
}

export type SetThemeBridgeCommand = {
  type: "setTheme"
  theme: "dark" | "light"
}

export type GetStateBridgeCommand = {
  type: "getState"
}

export type BridgeCommandPayload =
  | OpenFileBridgeCommand
  | OpenDiffBridgeCommand
  | SetSidebarBridgeCommand
  | SetTerminalBridgeCommand
  | RunInTerminalBridgeCommand
  | CloseActiveEditorBridgeCommand
  | SetThemeBridgeCommand
  | GetStateBridgeCommand

export type BridgeCommand = BridgeCommandPayload & { readonly id?: string }

export const VsCodeSelectionSchema = Schema.Struct({
  startLine: Schema.Number,
  endLine: Schema.Number,
  text: Schema.String,
})

export const VsCodeActiveFileSchema = Schema.Struct({
  path: Schema.String,
  languageId: Schema.optionalKey(Schema.String),
  line: Schema.Number,
  column: Schema.Number,
  selection: Schema.optionalKey(VsCodeSelectionSchema),
})

export const VsCodeDiagnosticSchema = Schema.Struct({
  path: Schema.String,
  line: Schema.Number,
  column: Schema.Number,
  severity: Schema.Literals(["error", "warning"]),
  message: Schema.String,
  source: Schema.optionalKey(Schema.String),
})

export const VsCodeTerminalSchema = Schema.Struct({
  name: Schema.String,
  active: Schema.Boolean,
})

export const VsCodeSnapshotSchema = Schema.Struct({
  folder: Schema.String,
  activeFile: Schema.optionalKey(VsCodeActiveFileSchema),
  openTabs: Schema.Array(Schema.String),
  diagnostics: Schema.Array(VsCodeDiagnosticSchema),
  terminals: Schema.Array(VsCodeTerminalSchema),
  updatedAt: Schema.Number,
})

export type VsCodeSnapshot = typeof VsCodeSnapshotSchema.Type

export function writeBridgeConfig(
  dataDir: string,
  config: { readonly origin: string; readonly token: string; readonly serverID?: string },
): void {
  fs.mkdirSync(dataDir, { recursive: true, mode: 0o700 })
  const configPath = path.join(dataDir, "bridge.json")
  fs.writeFileSync(configPath, `${JSON.stringify(config, null, 2)}\n`, { encoding: "utf8", mode: 0o600 })

  if (process.platform !== "win32") {
    Option.liftThrowable(() => fs.chmodSync(dataDir, 0o700))()
    Option.liftThrowable(() => fs.chmodSync(configPath, 0o600))()
  }
}

export function ensureBridgeExtension(dataDir: string): void {
  const extensionsDir = path.join(dataDir, "extensions")
  const extDir = path.join(extensionsDir, EXTENSION_DIR_NAME)
  fs.mkdirSync(extDir, { recursive: true })
  fs.writeFileSync(path.join(extDir, "package.json"), `${JSON.stringify(EXTENSION_PACKAGE_JSON, null, 2)}\n`, "utf8")
  fs.writeFileSync(path.join(extDir, "extension.js"), EXTENSION_JS, "utf8")

  const registryPath = path.join(extensionsDir, "extensions.json")

  const raw = fs.existsSync(registryPath)
    ? Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(registryPath, "utf8"))())
    : undefined

  const decoded = raw?.trim() ? decodeRegistry(raw) : Option.none()
  const existing = Option.isSome(decoded) ? decoded.value : []

  const filtered = existing.filter((entry) => {
    const idObj = decodeIdentifier(entry.identifier)

    return Option.isNone(idObj) || idObj.value.id !== EXTENSION_ID
  })

  const normalizedPath = extDir.replaceAll("\\", "/")
  const uriPath = normalizedPath.startsWith("/") ? normalizedPath : `/${normalizedPath}`

  const nextEntry = {
    identifier: { id: EXTENSION_ID },
    version: EXTENSION_VERSION,
    location: {
      $mid: 1,
      path: uriPath,
      scheme: "file",
    },
    relativeLocation: EXTENSION_DIR_NAME,
    metadata: {
      installedTimestamp: Date.now(),
      pinned: false,
      source: "vsix",
    },
  }

  fs.writeFileSync(registryPath, `${JSON.stringify([...filtered, nextEntry], null, 2)}\n`, "utf8")
}
