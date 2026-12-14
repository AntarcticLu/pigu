export * as VsCodeBridgeClient from "./vscode-bridge-client.js"

import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { Option, Schema } from "effect"
import { RemoteServer } from "../remote-server.js"

const BridgeConfigSchema = Schema.fromJsonString(
  Schema.Struct({
    origin: Schema.String,
    token: Schema.String,
    serverID: Schema.optionalKey(Schema.String),
  }),
)

const SelectionSchema = Schema.Struct({
  startLine: Schema.Number,
  endLine: Schema.Number,
  text: Schema.String,
})

const ActiveFileSchema = Schema.Struct({
  path: Schema.String,
  languageId: Schema.optionalKey(Schema.String),
  line: Schema.Number,
  column: Schema.Number,
  selection: Schema.optionalKey(SelectionSchema),
})

const DiagnosticSchema = Schema.Struct({
  path: Schema.String,
  line: Schema.Number,
  column: Schema.Number,
  severity: Schema.Literals(["error", "warning"]),
  message: Schema.String,
  source: Schema.optionalKey(Schema.String),
})

const TerminalSchema = Schema.Struct({
  name: Schema.String,
  active: Schema.Boolean,
})

export const SnapshotSchema = Schema.Struct({
  folder: Schema.String,
  activeFile: Schema.optionalKey(ActiveFileSchema),
  openTabs: Schema.Array(Schema.String),
  diagnostics: Schema.Array(DiagnosticSchema),
  terminals: Schema.Array(TerminalSchema),
  updatedAt: Schema.Number,
})

export type Snapshot = typeof SnapshotSchema.Type

const StateResponseSchema = Schema.Struct({
  active: Schema.Boolean,
  connected: Schema.Boolean,
  state: Schema.NullOr(SnapshotSchema),
})

export type StateResponse = typeof StateResponseSchema.Type

const RpcResponseSchema = Schema.Union([
  Schema.Struct({
    ok: Schema.Literal(true),
    result: Schema.optionalKey(Schema.Json),
  }),
  Schema.Struct({
    ok: Schema.Literal(false),
    error: Schema.String,
  }),
])

export type RpcResponse =
  | { readonly ok: true; readonly result: Schema.Json }
  | { readonly ok: false; readonly error: string }

export type RpcCommand =
  | { readonly type: "openFile"; readonly path: string; readonly line?: number; readonly endLine?: number; readonly preserveFocus?: boolean; readonly reveal?: boolean }
  | { readonly type: "openDiff"; readonly path: string; readonly comparePath?: string; readonly title?: string }
  | { readonly type: "setSidebar"; readonly visible: boolean; readonly revealPath?: string }
  | { readonly type: "setTerminal"; readonly visible: boolean }
  | { readonly type: "runInTerminal"; readonly command: string; readonly name?: string; readonly cwd?: string; readonly show?: boolean }
  | { readonly type: "closeActiveEditor" }
  | { readonly type: "getState" }

const decodeBridgeConfig = Schema.decodeUnknownOption(BridgeConfigSchema)

const decodeStateResponse = Schema.decodeUnknownOption(StateResponseSchema)

const decodeRpcResponse = Schema.decodeUnknownOption(RpcResponseSchema)

export function defaultBridgeConfigPath(): string {
  const home = process.env.OPENCODE_TEST_HOME?.trim() || os.homedir()

  return path.join(home, ".pigu", "vscode-web-server", "bridge.json")
}

function isValidLoopbackOrigin(origin: string): boolean {
  const parsed = Option.getOrUndefined(Option.liftThrowable(() => new URL(origin))())

  if (!parsed) return false

  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return false

  const host = parsed.hostname.toLowerCase()

  return host === "127.0.0.1" || host === "localhost" || host === "::1" || host === "[::1]"
}

export type BridgeConfig = {
  readonly origin: string
  readonly token: string
  readonly serverID?: string
}

export function readBridgeConfig(configPath = defaultBridgeConfigPath()): BridgeConfig | undefined {
  if (!fs.existsSync(configPath)) return undefined

  const raw = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(configPath, "utf8"))())

  if (!raw?.trim()) return undefined

  const decoded = decodeBridgeConfig(raw)

  if (Option.isNone(decoded)) return undefined

  if (!decoded.value.origin || !decoded.value.token || !isValidLoopbackOrigin(decoded.value.origin)) return undefined

  return decoded.value
}

export async function fetchVsCodeState(
  directory: string,
  options?: { readonly configPath?: string; readonly timeoutMs?: number },
): Promise<StateResponse | undefined> {
  const cfg = readBridgeConfig(options?.configPath)

  if (!cfg) return undefined

  RemoteServer.ensureLoopbackNoProxy()
  const url = new URL("/__pigu_bridge/state", cfg.origin)
  url.searchParams.set("folder", directory)

  if (cfg.serverID) {
    url.searchParams.set("serverID", cfg.serverID)
  }

  const response = await fetch(url, {
    method: "GET",
    headers: { Authorization: `Bearer ${cfg.token}` },
    signal: AbortSignal.timeout(options?.timeoutMs ?? 600),
  }).catch(() => undefined)

  if (!response || !response.ok) return undefined

  const json = await response.json().catch(() => undefined)
  const decoded = decodeStateResponse(json)

  return Option.isSome(decoded) ? decoded.value : undefined
}

export async function callVsCodeRpc(
  directory: string,
  command: RpcCommand,
  options?: { readonly configPath?: string; readonly autoOpen?: boolean; readonly timeoutMs?: number },
): Promise<RpcResponse> {
  const cfg = readBridgeConfig(options?.configPath)

  if (!cfg) {
    return {
      ok: false,
      error: "Pigu Desktop VS Code bridge is not available (bridge.json not found).",
    }
  }

  RemoteServer.ensureLoopbackNoProxy()
  const url = new URL("/__pigu_bridge/rpc", cfg.origin)
  const requestTimeout = options?.timeoutMs ?? (options?.autoOpen ? 26_000 : 10_000)

  const body: {
    directory: string
    serverID?: string
    command: RpcCommand
    autoOpen?: boolean
    timeoutMs?: number
  } = {
    directory,
    command,
  }

  if (cfg.serverID) body.serverID = cfg.serverID

  if (options?.autoOpen !== undefined) body.autoOpen = options.autoOpen

  if (options?.timeoutMs !== undefined) body.timeoutMs = options.timeoutMs

  const response = await fetch(url, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${cfg.token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify(body),
    signal: AbortSignal.timeout(requestTimeout + 1_500),
  }).catch((err: unknown) => {
    const message = err instanceof Error ? err.message : String(err)

    return new Error(message)
  })

  if (response instanceof Error) {
    return { ok: false, error: `Failed to reach VS Code bridge: ${response.message}` }
  }

  if (!response.ok) {
    return { ok: false, error: `VS Code bridge returned HTTP ${response.status}` }
  }

  const json = await response.json().catch(() => undefined)
  const decoded = decodeRpcResponse(json)

  if (Option.isNone(decoded)) {
    return { ok: false, error: "VS Code bridge returned malformed response" }
  }

  if (!decoded.value.ok) {
    return { ok: false, error: decoded.value.error }
  }

  return { ok: true, result: decoded.value.result ?? null }
}

function toDisplayPath(filePath: string, workspaceDir: string): string {
  const normFile = filePath.replaceAll("\\", "/")
  const normRoot = workspaceDir.replaceAll("\\", "/").replace(/\/+$/, "")

  if (normRoot && normFile.startsWith(`${normRoot}/`)) {
    return normFile.slice(normRoot.length + 1)
  }

  const stripPrivate = (p: string) => p.replace(/^\/private(?=\/(?:tmp|var|etc)(?:\/|$))/, "")
  const strippedFile = stripPrivate(normFile)
  const strippedRoot = stripPrivate(normRoot)

  if (strippedRoot && strippedFile.startsWith(`${strippedRoot}/`)) {
    return strippedFile.slice(strippedRoot.length + 1)
  }

  return filePath
}

export function formatVsCodeContext(state: Snapshot, workspaceDir: string): string {
  const lines: string[] = ["# Active VS Code Editor Context"]

  if (state.activeFile) {
    const rel = toDisplayPath(state.activeFile.path, workspaceDir)
    const lang = state.activeFile.languageId ? `, ${state.activeFile.languageId}` : ""
    lines.push(`- Active file: \`${rel}\` (line ${state.activeFile.line}, col ${state.activeFile.column}${lang})`)

    if (state.activeFile.selection?.text.trim()) {
      const sel = state.activeFile.selection
      const fenceLang = state.activeFile.languageId ?? ""
      const snippet = sel.text.length > 1500 ? `${sel.text.slice(0, 1500)}\n... (truncated)` : sel.text
      lines.push(`- Selected code (lines ${sel.startLine}-${sel.endLine}):`)
      lines.push(`\`\`\`${fenceLang}\n${snippet}\n\`\`\``)
    }
  }

  if (state.openTabs.length > 0) {
    const shown = state.openTabs.slice(0, 12).map((tab) => `\`${toDisplayPath(tab, workspaceDir)}\``)
    const suffix = state.openTabs.length > 12 ? ` (+${state.openTabs.length - 12} more)` : ""
    lines.push(`- Open tabs: ${shown.join(", ")}${suffix}`)
  }

  if (state.diagnostics.length > 0) {
    const errors = state.diagnostics.filter((d) => d.severity === "error").length
    const warnings = state.diagnostics.length - errors
    lines.push(`- Diagnostics (${errors} errors, ${warnings} warnings):`)

    for (const diag of state.diagnostics.slice(0, 15)) {
      const rel = toDisplayPath(diag.path, workspaceDir)
      const source = diag.source ? ` (${diag.source})` : ""
      lines.push(`  - \`${rel}:${diag.line}\` [${diag.severity}]${source}: ${diag.message}`)
    }
  }

  if (state.terminals.length > 0) {
    const terms = state.terminals.map((t) => (t.active ? `\`${t.name}\` (active)` : `\`${t.name}\``))
    lines.push(`- Open terminals: ${terms.join(", ")}`)
  }

  lines.push(
    "- This editor is primarily for the user to inspect or edit code; use regular file/shell tools for normal work, and only call `vscode.*` tools when the user wants to view, navigate, diff, or watch a command inside VS Code.",
  )

  return lines.join("\n")
}
