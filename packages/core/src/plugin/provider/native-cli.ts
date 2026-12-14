export * as NativeCliProvider from "./native-cli.js"

import { Database } from "bun:sqlite"
import childProcess from "node:child_process"
import nodeCrypto from "node:crypto"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { fileURLToPath } from "node:url"
import zlib from "node:zlib"
import type {
  LanguageModelV3,
  LanguageModelV3CallOptions,
  LanguageModelV3Prompt,
  LanguageModelV3StreamPart,
  LanguageModelV3StreamResult,
  LanguageModelV3Usage,
} from "@ai-sdk/provider"
import { define } from "@opencode/plugin/effect/plugin"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Global } from "@opencode/util/global"
import { Subagent } from "@opencode/schema/subagent"
import { Swarm } from "@opencode/schema/swarm"
import { Effect, Option, Schema, Stream } from "effect"
import { Agent } from "../../agent.js"
import { Bus } from "../../bus.js"
import { Credential } from "../../credential.js"
import { Mcp } from "../../mcp/index.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { Tool } from "../../tool.js"
import type { PluginInternal } from "../internal.js"
import { loadActiveMemoriesPromptSync } from "../memory.js"
import { isReadOnlySubagentPermissions } from "../subagent-config.js"
import { SwarmRuntime } from "../swarm-runtime.js"
import { VsCodeBridgeClient } from "../vscode-bridge-client.js"
import {
  createBridgeServer,
  ensureAgyMcpConfig,
  type BridgeLease,
  type BridgeServer,
} from "./mcp-bridge.js"
import {
  buildCatalogLimitMap,
  buildMultimodalProcessEnv,
  detectModelModality,
  detectModelProtocol,
  isNonChatUtilityModel,
  protocolBaseURL,
  resolveDefaultConfigDir,
  resolveModelLimit,
  type ResolvedModelLimit,
} from "./multimodal.js"

export const LOCAL_PROVIDER_ID = Provider.ID.make("local")
export const NATIVE_CLI_PROVIDER_ID = LOCAL_PROVIDER_ID
export const LOCAL_PACKAGE = "@opencode/local"

export const CLAUDE_LOCAL_MODEL_ID = Model.ID.make("claude")
export const CODEX_LOCAL_MODEL_ID = Model.ID.make("codex")
export const AGY_LOCAL_MODEL_ID = Model.ID.make("agy")
export const PI_LOCAL_MODEL_ID = Model.ID.make("pi")
export const OPENCODE_LOCAL_MODEL_ID = Model.ID.make("opencode")
export const CURSOR_LOCAL_MODEL_ID = Model.ID.make("cursor")
export const GROK_LOCAL_MODEL_ID = Model.ID.make("grok")
export const DEEPSEEK_HARNESS_LOCAL_MODEL_ID = Model.ID.make("deepseek-harness")
export const WORKBUDDY_LOCAL_MODEL_ID = Model.ID.make("workbuddy")

export type LocalEngine =
  | "claude"
  | "codex"
  | "agy"
  | "pi"
  | "opencode"
  | "cursor"
  | "grok"
  | "deepseek-harness"
  | "workbuddy"

const HEADER_REQUEST_KIND = "x-opencode-request-kind"
const HEADER_SESSION_ID = "x-opencode-session-id"
const HEADER_SESSION_CWD = "x-pigu-session-cwd"
const HEADER_SESSION_METADATA = "x-pigu-session-metadata"
const HEADER_MODEL_VARIANT = "x-pigu-model-variant"
const HEADER_COLLABORATION_MODE = "x-pigu-collaboration-mode"
const HEADER_SUBAGENT_PARENT_ID = "x-pigu-subagent-parent-id"
const HEADER_SUBAGENT_READONLY = "x-pigu-subagent-readonly"
const HEADER_SUBAGENT_SYSTEM = "x-pigu-subagent-system"
const HEADER_SWARM_SYSTEM = "x-pigu-swarm-system"

const EngineRecordSchema = Schema.Struct({
  sessionId: Schema.optional(Schema.String),
  filePath: Schema.optional(Schema.String),
  syncedFileSize: Schema.optional(Schema.Number),
})

const SessionCliStateSchema = Schema.Struct({
  lastEngine: Schema.optional(
    Schema.Literals([
      "claude",
      "codex",
      "agy",
      "pi",
      "opencode",
      "cursor",
      "grok",
      "deepseek-harness",
      "workbuddy",
    ]),
  ),
  lastPromptCount: Schema.optional(Schema.Number),
  lastCheckpointHead: Schema.optional(Schema.String),
  nativelyCompactedEngine: Schema.optional(Schema.String),
  claudeSessionId: Schema.optional(Schema.String),
  claudeFilePath: Schema.optional(Schema.String),
  codexSessionId: Schema.optional(Schema.String),
  codexFilePath: Schema.optional(Schema.String),
  engines: Schema.optional(Schema.Record(Schema.String, EngineRecordSchema)),
  retiredChildSessions: Schema.optional(
    Schema.Array(
      Schema.Struct({
        source: Schema.String,
        sessionId: Schema.optional(Schema.String),
        filePath: Schema.optional(Schema.String),
      }),
    ),
  ),
})
type SessionCliState = typeof SessionCliStateSchema.Type
const decodeSessionCliState = Schema.decodeUnknownOption(SessionCliStateSchema)

const SessionMetadataSchema = Schema.Struct({
  source: Schema.optional(Schema.String),
  externalID: Schema.optional(Schema.String),
  filePath: Schema.optional(Schema.String),
  piguRemoteSubagent: Schema.optional(Schema.Boolean),
  piguRemoteTeamWorker: Schema.optional(Schema.Boolean),
  [Swarm.SWARM_ROLE_METADATA_KEY]: Schema.optional(Schema.String),
})
const decodeSessionMetadata = Schema.decodeUnknownOption(Schema.fromJsonString(SessionMetadataSchema))
const decodeJsonUnknown = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function nvmNodeBinDirs(home: string) {
  const nvmRoots = [
    ...(process.env.NVM_DIR ? [path.resolve(process.env.NVM_DIR)] : []),
    path.join(home, ".nvm"),
    "/usr/local/nvm",
  ]
  return [...new Set(nvmRoots)].flatMap((root) => {
    const versionsDir = path.join(root, "versions", "node")
    if (!fs.existsSync(versionsDir)) return []
    return fs
      .readdirSync(versionsDir, { withFileTypes: true })
      .filter((entry) => entry.isDirectory())
      .map((entry) => entry.name)
      .sort((a, b) => b.localeCompare(a, undefined, { numeric: true }))
      .map((ver) => path.join(versionsDir, ver, "bin"))
  })
}

function globalBinDirs() {
  const home = process.env.OPENCODE_TEST_HOME || os.homedir()
  const appData = process.env.APPDATA ?? path.join(home, "AppData", "Roaming")
  const localAppData = process.env.LOCALAPPDATA ?? path.join(home, "AppData", "Local")

  const winDirs =
    process.platform === "win32"
      ? [
          path.join(appData, "npm"),
          path.join(localAppData, "pnpm"),
          path.join(localAppData, "Microsoft", "WinGet", "Links"),
          path.join(home, "scoop", "shims"),
          path.join(localAppData, "Programs", "claude-code"),
          path.join(localAppData, "Programs", "Claude"),
          path.join(localAppData, "Programs", "Codex"),
          path.join(localAppData, "Programs", "Antigravity", "bin"),
          path.join(localAppData, "Programs", "cursor", "resources", "app", "bin"),
          path.join(localAppData, "Programs", "OpenCode", "bin"),
          path.join(localAppData, "Programs", "DeepSeek Harness", "resources", "runtime", "cli", "bin"),
          path.join(localAppData, "Programs", "WorkBuddy", "resources", "runtime", "cli", "bin"),
          path.join(localAppData, "Programs", "CodeBuddy", "resources", "runtime", "cli", "bin"),
        ]
      : []

  return [
    ...winDirs,
    ...nvmNodeBinDirs(home),
    path.join(home, ".mounty", "AL", "node", "bin"),
    path.join(home, ".local", "bin"),
    path.join(home, ".pigu", "bin"),
    path.join(home, ".pigu", "bun", "bin"),
    path.join(home, ".opencode", "bin"),
    path.join(home, ".claude", "local"),
    path.join(home, ".claude", "bin"),
    path.join(home, ".codex", "bin"),
    path.join(home, ".bun", "bin"),
    path.join(home, ".npm-global", "bin"),
    path.join(home, ".volta", "bin"),
    path.join(home, ".fnm", "aliases", "default", "bin"),
    path.join(home, ".local", "share", "fnm", "aliases", "default", "bin"),
    path.join(home, ".local", "share", "pnpm"),
    path.join(home, ".local", "share", "mise", "shims"),
    path.join(home, ".asdf", "shims"),
    path.join(home, ".cargo", "bin"),
    path.join(home, "miniconda3", "bin"),
    path.join(home, "anaconda3", "bin"),
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
  ]
}

function appBundleRuntimeDirs() {
  const home = os.homedir()
  const localAppData = process.env.LOCALAPPDATA ?? path.join(home, "AppData", "Local")
  const programFiles = process.env.ProgramFiles ?? "C:\\Program Files"
  const appRoots = ["/Applications", path.join(home, "Applications")]
  const winRoots =
    process.platform === "win32" ? [path.join(localAppData, "Programs"), programFiles] : []

  const macDirs = appRoots.flatMap((root) => [
    path.join(root, "Codex.app", "Contents", "Resources", "bin"),
    path.join(root, "Codex.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "Claude.app", "Contents", "Resources", "bin"),
    path.join(root, "Claude.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "Antigravity.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "Cursor.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "OpenCode.app", "Contents", "Resources", "bin"),
    path.join(root, "OpenCode.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "Pi.app", "Contents", "Resources", "bin"),
    path.join(root, "Pi.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "Grok.app", "Contents", "Resources", "bin"),
    path.join(root, "Grok.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "DeepSeek Harness.app", "Contents", "Resources", "runtime", "cli", "bin"),
    path.join(root, "DeepSeek Harness.app", "Contents", "Resources", "runtime", "bin"),
    path.join(root, "WorkBuddy.app", "Contents", "Resources", "runtime", "cli", "bin"),
    path.join(root, "WorkBuddy.app", "Contents", "Resources", "app", "bin"),
    path.join(root, "CodeBuddy.app", "Contents", "Resources", "runtime", "cli", "bin"),
    path.join(root, "CodeBuddy.app", "Contents", "Resources", "app", "bin"),
  ])

  const winDirs = winRoots.flatMap((root) => [
    path.join(root, "Codex", "resources", "bin"),
    path.join(root, "Codex", "resources", "app", "bin"),
    path.join(root, "Claude", "resources", "bin"),
    path.join(root, "Claude", "resources", "app", "bin"),
    path.join(root, "Antigravity", "bin"),
    path.join(root, "Antigravity", "resources", "app", "bin"),
    path.join(root, "cursor", "resources", "app", "bin"),
    path.join(root, "OpenCode", "resources", "bin"),
    path.join(root, "DeepSeek Harness", "resources", "runtime", "cli", "bin"),
    path.join(root, "DeepSeek Harness", "resources", "runtime", "bin"),
    path.join(root, "WorkBuddy", "resources", "runtime", "cli", "bin"),
    path.join(root, "CodeBuddy", "resources", "runtime", "cli", "bin"),
  ])

  return [...winDirs, ...macDirs]
}

function buildAugmentedPath() {
  const existing = (process.env.PATH ?? "").split(path.delimiter).filter(Boolean)
  const combined = [...new Set([...globalBinDirs(), ...appBundleRuntimeDirs(), ...existing])]

  return combined.join(path.delimiter)
}

function expandPlatformExecutableNames(names: ReadonlyArray<string>) {
  if (process.platform !== "win32") return names
  return names.flatMap((name) =>
    /\.(exe|cmd|bat|ps1)$/i.test(name) ? [name] : [`${name}.exe`, `${name}.cmd`, `${name}.bat`, name],
  )
}

function resolveGlobalExecutable(names: ReadonlyArray<string>) {
  const existing = (process.env.PATH ?? "").split(path.delimiter).filter(Boolean)
  const dirs = [...new Set([...globalBinDirs(), ...appBundleRuntimeDirs(), ...existing])]
  const expandedNames = expandPlatformExecutableNames(names)
  const candidates = expandedNames.flatMap((name) => dirs.map((dir) => path.join(dir, name)))

  return candidates.find((candidate) => fs.existsSync(candidate))
}

function appBundledCliCandidates(engine: LocalEngine) {
  const home = os.homedir()
  const appRoots = ["/Applications", path.join(home, "Applications")]

  if (engine === "claude") {
    return appRoots.flatMap((root) => [
      path.join(root, "Claude.app", "Contents", "Resources", "claude"),
      path.join(root, "Claude.app", "Contents", "Resources", "bin", "claude"),
      path.join(root, "Claude.app", "Contents", "Resources", "app", "bin", "claude"),
      path.join(root, "Claude.app", "Contents", "Resources", "runtime", "cli", "bin", "claude"),
    ])
  }

  if (engine === "codex") {
    return appRoots.flatMap((root) => [
      path.join(root, "Codex.app", "Contents", "Resources", "codex"),
      path.join(root, "Codex.app", "Contents", "Resources", "bin", "codex"),
      path.join(root, "Codex.app", "Contents", "Resources", "app", "bin", "codex"),
      path.join(root, "Codex.app", "Contents", "Resources", "runtime", "cli", "bin", "codex"),
      path.join(root, "Codex.app", "Contents", "MacOS", "codex"),
    ])
  }

  if (engine === "agy") {
    return appRoots.flatMap((root) => [
      path.join(root, "Antigravity.app", "Contents", "Resources", "app", "bin", "agy"),
      path.join(root, "Antigravity.app", "Contents", "Resources", "app", "bin", "antigravity"),
      path.join(root, "Antigravity.app", "Contents", "Resources", "bin", "agy"),
    ])
  }

  if (engine === "pi") {
    return appRoots.flatMap((root) => [
      path.join(root, "Pi.app", "Contents", "Resources", "bin", "pi"),
      path.join(root, "Pi.app", "Contents", "Resources", "app", "bin", "pi"),
      path.join(root, "Pi.app", "Contents", "MacOS", "pi"),
    ])
  }

  if (engine === "opencode") {
    return appRoots.flatMap((root) => [
      path.join(root, "OpenCode.app", "Contents", "MacOS", "opencode-cli"),
      path.join(root, "OpenCode.app", "Contents", "Resources", "bin", "opencode"),
      path.join(root, "OpenCode.app", "Contents", "Resources", "app", "bin", "opencode"),
    ])
  }

  if (engine === "cursor") {
    return appRoots.flatMap((root) => [
      path.join(root, "Cursor.app", "Contents", "Resources", "app", "bin", "cursor-agent"),
      path.join(root, "Cursor.app", "Contents", "Resources", "app", "bin", "cursor"),
      path.join(root, "Cursor.app", "Contents", "Resources", "bin", "cursor-agent"),
      path.join(root, "Cursor.app", "Contents", "Resources", "bin", "cursor"),
    ])
  }

  if (engine === "grok") {
    return appRoots.flatMap((root) => [
      path.join(root, "Grok.app", "Contents", "Resources", "bin", "grok"),
      path.join(root, "Grok.app", "Contents", "Resources", "app", "bin", "grok"),
      path.join(root, "Grok.app", "Contents", "MacOS", "grok"),
    ])
  }

  if (engine === "deepseek-harness") {
    return appRoots.flatMap((root) => [
      path.join(root, "DeepSeek Harness.app", "Contents", "Resources", "runtime", "cli", "bin", "dsh"),
    ])
  }

  return appRoots.flatMap((root) => [
    path.join(root, "WorkBuddy.app", "Contents", "Resources", "runtime", "cli", "bin", "workbuddy"),
    path.join(root, "WorkBuddy.app", "Contents", "Resources", "app", "bin", "workbuddy"),
    path.join(root, "CodeBuddy.app", "Contents", "Resources", "runtime", "cli", "bin", "codebuddy"),
    path.join(root, "CodeBuddy.app", "Contents", "Resources", "app", "bin", "codebuddy"),
  ])
}

function resolveAppBundledCli(engine: LocalEngine) {
  const candidates = expandPlatformExecutableNames(appBundledCliCandidates(engine))
  return candidates.find((candidate) => fs.existsSync(candidate))
}

function shouldUseWindowsShell(binary: string) {
  return process.platform === "win32" && /\.(cmd|bat)$/i.test(binary)
}

function killLocalChildProcess(child: childProcess.ChildProcess) {
  if (process.platform === "win32" && child.pid) {
    childProcess.execFile("taskkill", ["/pid", String(child.pid), "/T", "/F"], { windowsHide: true }, () => {})
    return
  }
  child.kill("SIGTERM")
}

export function unwrapWindowsCodexBinary(
  candidate: string,
  platform: NodeJS.Platform = process.platform,
  arch: string = process.arch,
): string {
  if (platform !== "win32" || !/\.(cmd|bat)$/i.test(candidate)) return candidate

  const binDir = path.dirname(candidate)
  const archPkg = arch === "arm64" ? "codex-win32-arm64" : "codex-win32-x64"
  const triple = arch === "arm64" ? "aarch64-pc-windows-msvc" : "x86_64-pc-windows-msvc"
  const vendorTail = path.join("vendor", triple, "bin", "codex.exe")

  const directCandidates = [
    path.join(binDir, "node_modules", "@openai", "codex", "node_modules", "@openai", archPkg, vendorTail),
    path.join(binDir, "node_modules", "@openai", archPkg, vendorTail),
    path.join(binDir, "node_modules", "@openai", "codex", vendorTail),
    path.join(binDir, "global", "5", "node_modules", "@openai", archPkg, vendorTail),
  ]
  const directHit = directCandidates.find((file) => fs.existsSync(file))
  if (directHit) return directHit

  const stat = fs.statSync(candidate, { throwIfNoEntry: false })
  if (!stat || !stat.isFile() || stat.size <= 0 || stat.size > 16_384) return candidate

  const scriptText = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(candidate, "utf8"))())
  if (!scriptText) return candidate

  const normalizeShimRef = (rawRef: string) => {
    const expanded = rawRef.replace(/^%(?:~dp0|dp0%)[\\/]*/i, `${binDir}${path.sep}`)
    const normalized = expanded.replace(/[\\/]+/g, path.sep)
    return path.resolve(binDir, normalized)
  }

  const exeMatch = /"([^"]*?codex\.exe)"/i.exec(scriptText)
  if (exeMatch?.[1]) {
    const resolvedExe = normalizeShimRef(exeMatch[1])
    if (fs.existsSync(resolvedExe)) return resolvedExe
  }

  const jsMatch = /"([^"]*?codex\.js)"/i.exec(scriptText) ?? /(\S*?codex\.js)/i.exec(scriptText)
  if (!jsMatch?.[1]) return candidate

  const codexPkgDir = path.dirname(path.dirname(normalizeShimRef(jsMatch[1])))
  const shimCandidates = [
    path.join(codexPkgDir, "node_modules", "@openai", archPkg, vendorTail),
    path.join(codexPkgDir, "..", archPkg, vendorTail),
    path.join(codexPkgDir, vendorTail),
  ]
  return shimCandidates.find((file) => fs.existsSync(file)) ?? candidate
}

function resolveEngineBinary(engine: LocalEngine) {
  if (engine === "claude") {
    return resolveGlobalExecutable(["claude"]) ?? resolveAppBundledCli("claude")
  }

  if (engine === "codex") {
    const resolved = resolveGlobalExecutable(["codex"]) ?? resolveAppBundledCli("codex")
    return resolved ? unwrapWindowsCodexBinary(resolved) : undefined
  }

  if (engine === "agy") {
    return resolveGlobalExecutable(["agy", "antigravity"]) ?? resolveAppBundledCli("agy")
  }

  if (engine === "pi") {
    return resolveGlobalExecutable(["pi"]) ?? resolveAppBundledCli("pi")
  }

  if (engine === "opencode") {
    return resolveGlobalExecutable(["opencode"]) ?? resolveAppBundledCli("opencode")
  }

  if (engine === "cursor") {
    return resolveGlobalExecutable(["cursor-agent", "cursor"]) ?? resolveAppBundledCli("cursor")
  }

  if (engine === "grok") {
    return resolveGlobalExecutable(["grok", "grok-cli"]) ?? resolveAppBundledCli("grok")
  }

  if (engine === "deepseek-harness") {
    return resolveGlobalExecutable(["dsh", "deepseek-harness"]) ?? resolveAppBundledCli("deepseek-harness")
  }

  return resolveGlobalExecutable(["workbuddy", "codebuddy"]) ?? resolveAppBundledCli("workbuddy")
}

export function normalizeEngine(modelId: string): LocalEngine {
  const slashIndex = modelId.indexOf("/")
  const baseId = slashIndex >= 0 ? modelId.slice(0, slashIndex) : modelId

  if (baseId === "codex" || baseId === "codex-native") return "codex"

  if (baseId === "agy" || baseId === "agy-native") return "agy"

  if (baseId === "pi" || baseId === "pi-native") return "pi"

  if (baseId === "opencode" || baseId === "opencode-native") return "opencode"

  if (baseId === "cursor" || baseId === "cursor-agent" || baseId === "cursor-native") return "cursor"

  if (baseId === "grok" || baseId === "grok-cli" || baseId === "grok-native") return "grok"

  if (baseId === "deepseek-harness" || baseId === "dsh") return "deepseek-harness"

  if (baseId === "workbuddy" || baseId === "codebuddy") return "workbuddy"

  return "claude"
}

export function supportsNativeSlashCommand(
  engine: LocalEngine,
  command: "init" | "review" | "goal",
  home = os.homedir(),
  projectDir?: string,
): boolean {
  if (command === "init") {
    return engine === "claude" || engine === "opencode"
  }

  if (command === "goal") {
    return engine === "agy" || engine === "claude"
  }

  if (engine === "codex" || engine === "claude" || engine === "opencode") {
    return true
  }

  if (engine === "agy") {
    const skillCandidates = [
      path.join(home, ".gemini", "antigravity", "skills", "review", "SKILL.md"),
      ...(projectDir
        ? [
            path.join(projectDir, ".agents", "skills", "review", "SKILL.md"),
            path.join(projectDir, ".claude", "skills", "review", "SKILL.md"),
          ]
        : []),
    ]
    return skillCandidates.some((candidate) => fs.existsSync(candidate))
  }

  return false
}

function extractSubModel(modelId: string): string | undefined {
  const slashIndex = modelId.indexOf("/")
  if (slashIndex === -1) return undefined
  const sub = modelId.slice(slashIndex + 1).trim()
  return sub.length > 0 ? sub : undefined
}

function findClaudeSessionFile(home: string, sessionId: string) {
  const claudeRoot = process.env.CLAUDE_CONFIG_DIR
    ? path.resolve(process.env.CLAUDE_CONFIG_DIR)
    : path.join(home, ".claude")
  const projectsRoot = path.join(claudeRoot, "projects")

  if (!fs.existsSync(projectsRoot)) return undefined
  const projectDirs = fs.readdirSync(projectsRoot, { withFileTypes: true }).filter((entry) => entry.isDirectory())
  const candidates = projectDirs.map((dir) => path.join(projectsRoot, dir.name, `${sessionId}.jsonl`))

  return candidates.find((candidate) => fs.existsSync(candidate))
}

function findCodexSessionFile(home: string, sessionId: string) {
  const codexRoot = process.env.CODEX_HOME ? path.resolve(process.env.CODEX_HOME) : path.join(home, ".codex")
  const searchRoots = [path.join(codexRoot, "sessions"), path.join(codexRoot, "archived_sessions")]

  for (const sessionsRoot of searchRoots) {
    if (!fs.existsSync(sessionsRoot)) continue
    const years = fs
      .readdirSync(sessionsRoot, { withFileTypes: true })
      .filter((entry) => entry.isDirectory())
      .toSorted((a, b) => b.name.localeCompare(a.name))

    const dayDirs = years.flatMap((year) => {
      const yearDir = path.join(sessionsRoot, year.name)
      const months = fs
        .readdirSync(yearDir, { withFileTypes: true })
        .filter((entry) => entry.isDirectory())
        .toSorted((a, b) => b.name.localeCompare(a.name))

      return months.flatMap((month) => {
        const monthDir = path.join(yearDir, month.name)

        return fs
          .readdirSync(monthDir, { withFileTypes: true })
          .filter((entry) => entry.isDirectory())
          .toSorted((a, b) => b.name.localeCompare(a.name))
          .map((day) => path.join(monthDir, day.name))
      })
    })

    const matched = dayDirs
      .flatMap((dayDir) =>
        fs
          .readdirSync(dayDir)
          .filter((file) => file.endsWith(".jsonl") && file.includes(sessionId))
          .map((file) => path.join(dayDir, file)),
      )
      .at(0)
    if (matched) return matched
  }

  return undefined
}

function findAgyTranscriptInBase(baseDir: string, sessionId: string) {
  const logsDir = path.join(baseDir, "brain", sessionId, ".system_generated", "logs")
  const full = path.join(logsDir, "transcript_full.jsonl")
  if (fs.existsSync(full)) return full
  const compact = path.join(logsDir, "transcript.jsonl")
  return fs.existsSync(compact) ? compact : undefined
}

export function isAgyCliSession(home: string, sessionId: string) {
  const cliBase = path.join(home, ".gemini", "antigravity-cli")
  if (findAgyTranscriptInBase(cliBase, sessionId)) return true
  if (fs.existsSync(path.join(cliBase, "conversations", `${sessionId}.pb`))) return true
  return fs.existsSync(path.join(cliBase, "conversations", `${sessionId}.db`))
}

function findAgySessionFile(home: string, sessionId: string) {
  return (
    findAgyTranscriptInBase(path.join(home, ".gemini", "antigravity-cli"), sessionId) ??
    findAgyTranscriptInBase(path.join(home, ".gemini", "antigravity"), sessionId)
  )
}

function findPiSessionFile(home: string, sessionId: string) {
  const piRoot = path.join(home, ".pi", "agent", "sessions")

  if (!fs.existsSync(piRoot)) return undefined
  const direct = path.join(piRoot, sessionId)

  if (fs.existsSync(direct)) return direct
  const directJsonl = path.join(piRoot, `${sessionId}.jsonl`)

  return fs.existsSync(directJsonl) ? directJsonl : undefined
}

function findCursorSessionFile(home: string, sessionId: string) {
  const projectsRoot = path.join(home, ".cursor", "projects")

  if (!fs.existsSync(projectsRoot)) return undefined
  const projectDirs = fs.readdirSync(projectsRoot, { withFileTypes: true }).filter((entry) => entry.isDirectory())
  const candidates = projectDirs.map((dir) =>
    path.join(projectsRoot, dir.name, "agent-transcripts", `${sessionId}.jsonl`),
  )

  return candidates.find((candidate) => fs.existsSync(candidate))
}

function findGrokSessionFile(home: string, sessionId: string) {
  const grokRoot = path.join(home, ".grok", "sessions")

  if (!fs.existsSync(grokRoot)) return undefined
  const direct = path.join(grokRoot, `${sessionId}.jsonl`)

  if (fs.existsSync(direct)) return direct
  const directJson = path.join(grokRoot, `${sessionId}.json`)

  return fs.existsSync(directJson) ? directJson : undefined
}

function resolveDshRoot(home: string) {
  return process.env.DSH_HOME ? path.resolve(process.env.DSH_HOME) : path.join(home, ".dsh")
}

function findDshSessionFile(home: string, sessionId: string) {
  const dshRoot = resolveDshRoot(home)
  const sessionsDir = path.join(dshRoot, "sessions")

  if (fs.existsSync(sessionsDir)) {
    const workspaceDirs = fs
      .readdirSync(sessionsDir, { withFileTypes: true })
      .filter((entry) => entry.isDirectory())
      .map((entry) => path.join(sessionsDir, entry.name, sessionId))
      .filter((dir) => fs.existsSync(dir))

    for (const sessionDir of workspaceDirs) {
      const files = fs
        .readdirSync(sessionDir)
        .filter((name) => name.endsWith(".jsonl.zstd") || name.endsWith(".jsonl.zst") || name.endsWith(".jsonl"))
        .toSorted((a, b) => b.localeCompare(a))
      if (files[0]) return path.join(sessionDir, files[0])
    }

    const directCandidates = [
      path.join(sessionsDir, `${sessionId}.jsonl.zstd`),
      path.join(sessionsDir, `${sessionId}.jsonl`),
      path.join(sessionsDir, `${sessionId}.json`),
    ]
    const directHit = directCandidates.find((candidate) => fs.existsSync(candidate))
    if (directHit) return directHit
  }

  const projCacheFile = path.join(dshRoot, "storages", "session_projcache", "sessions", `${sessionId}.json`)
  return fs.existsSync(projCacheFile) ? projCacheFile : undefined
}

function isDshHeadlessAdoptableSession(
  home: string,
  sessionId: string,
  filePath: string | undefined,
  cwd: string,
): boolean {
  const candidate =
    filePath &&
    (filePath.endsWith(".jsonl.zstd") || filePath.endsWith(".jsonl.zst") || filePath.endsWith(".jsonl")) &&
    fs.existsSync(filePath)
      ? filePath
      : findDshSessionFile(home, sessionId)

  if (!candidate || candidate.endsWith(".json") || !fs.existsSync(candidate)) return false
  const stat = fs.statSync(candidate, { throwIfNoEntry: false })
  if (!stat || !stat.isFile() || stat.size <= 0 || stat.size > 32 * 1024 * 1024) return false

  const firstLine = Option.getOrUndefined(
    Option.liftThrowable(() => {
      const rawText =
        candidate.endsWith(".zstd") || candidate.endsWith(".zst")
          ? zlib.zstdDecompressSync(fs.readFileSync(candidate)).toString("utf8")
          : fs.readFileSync(candidate, "utf8")
      return rawText
        .split(/\r?\n/)
        .map((line) => line.trim())
        .find((line) => line.length > 0)
    })(),
  )
  if (!firstLine) return false

  const header = Option.getOrUndefined(decodeJsonUnknown(firstLine))
  if (!isRecord(header)) return false
  if (header.agentPreset !== undefined && header.agentPreset !== null) return false

  const headerCwd = typeof header.cwd === "string" ? header.cwd.trim() : ""
  if (!headerCwd) return false

  const canonicalize = (target: string) =>
    Option.getOrElse(
      Option.liftThrowable(() => fs.realpathSync.native(target))(),
      () => path.resolve(target),
    )

  return canonicalize(headerCwd) === canonicalize(cwd)
}

function findOpencodeSessionFile(home: string, sessionId: string) {
  const dbFile = path.join(home, ".local", "share", "opencode", "opencode.db")

  if (fs.existsSync(dbFile)) return dbFile
  const jsonlFile = path.join(home, ".opencode", "sessions", `${sessionId}.jsonl`)

  return fs.existsSync(jsonlFile) ? jsonlFile : undefined
}

function findEngineSessionFile(home: string, engine: LocalEngine, sessionId: string | undefined) {
  if (!sessionId) return undefined

  if (engine === "claude") return findClaudeSessionFile(home, sessionId)

  if (engine === "codex") return findCodexSessionFile(home, sessionId)

  if (engine === "agy") return findAgySessionFile(home, sessionId)

  if (engine === "pi") return findPiSessionFile(home, sessionId)

  if (engine === "opencode") return findOpencodeSessionFile(home, sessionId)

  if (engine === "cursor") return findCursorSessionFile(home, sessionId)

  if (engine === "grok") return findGrokSessionFile(home, sessionId)

  if (engine === "deepseek-harness") return findDshSessionFile(home, sessionId)

  return undefined
}

export type MaterializedAttachment = {
  readonly filePath: string
  readonly mediaType: string
  readonly filename: string
  readonly isImage: boolean
}

function sanitizeFileComponent(raw: string): string {
  const cleaned = raw
    .trim()
    .replace(/[^a-zA-Z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "")
  return cleaned.slice(0, 64) || "attachment"
}

export function extensionForMediaType(mediaType: string, filename?: string): string {
  if (filename) {
    const ext = path.extname(filename).toLowerCase()
    if (/^\.[a-z0-9]{1,8}$/.test(ext)) return ext
  }
  const normalized = mediaType.toLowerCase().split(";")[0]?.trim() ?? ""
  if (normalized === "image/png") return ".png"
  if (normalized === "image/jpeg" || normalized === "image/jpg") return ".jpg"
  if (normalized === "image/webp") return ".webp"
  if (normalized === "image/gif") return ".gif"
  if (normalized === "image/svg+xml") return ".svg"
  if (normalized === "image/bmp") return ".bmp"
  if (normalized === "application/pdf") return ".pdf"
  if (normalized === "text/plain") return ".txt"
  if (normalized === "text/markdown") return ".md"
  if (normalized === "text/csv") return ".csv"
  if (normalized === "application/json") return ".json"
  return ".bin"
}

function decodeFilePartBytes(data: string | Uint8Array | URL): Buffer | undefined {
  if (data instanceof Uint8Array) return Buffer.from(data)
  const raw = data instanceof URL ? data.toString() : data
  const dataUriMatch = /^data:[^;,]+(?:;[^,]*)*;base64,(.*)$/s.exec(raw)
  if (dataUriMatch?.[1] !== undefined) {
    return Buffer.from(dataUriMatch[1], "base64")
  }
  if (/^https?:\/\//i.test(raw) || raw.startsWith("file://")) return undefined
  return Buffer.from(raw, "base64")
}

export function materializeMessageAttachments(
  message: LanguageModelV3Prompt[number],
  attachmentsDir: string,
): readonly MaterializedAttachment[] {
  if (message.role === "system") return []

  return message.content.flatMap((part, index): MaterializedAttachment[] => {
    if (part.type !== "file") return []
    const mediaType = (part.mediaType || "application/octet-stream").toLowerCase()
    const isImage = mediaType.startsWith("image/")

    if (part.data instanceof URL && part.data.protocol === "file:") {
      const localPath = fileURLToPath(part.data)
      if (fs.existsSync(localPath)) {
        return [
          {
            filePath: localPath,
            mediaType,
            filename: part.filename || path.basename(localPath),
            isImage,
          },
        ]
      }
    }

    if (typeof part.data === "string" && part.data.startsWith("file://") && URL.canParse(part.data)) {
      const localPath = fileURLToPath(new URL(part.data))
      if (fs.existsSync(localPath)) {
        return [
          {
            filePath: localPath,
            mediaType,
            filename: part.filename || path.basename(localPath),
            isImage,
          },
        ]
      }
    }

    const bytes = decodeFilePartBytes(part.data)
    if (!bytes || bytes.byteLength === 0) return []

    const ext = extensionForMediaType(mediaType, part.filename)
    const rawStem = part.filename ? path.basename(part.filename, path.extname(part.filename)) : `part-${index + 1}`
    const safeStem = sanitizeFileComponent(rawStem)
    const digest = nodeCrypto.createHash("sha256").update(bytes).digest("hex").slice(0, 12)
    const finalName = `${safeStem}-${digest}${ext}`
    fs.mkdirSync(attachmentsDir, { recursive: true })
    const filePath = path.join(attachmentsDir, finalName)
    if (!fs.existsSync(filePath)) {
      fs.writeFileSync(filePath, bytes)
    }

    return [
      {
        filePath,
        mediaType,
        filename: part.filename || finalName,
        isImage,
      },
    ]
  })
}

function messageHasFileParts(message: LanguageModelV3Prompt[number]): boolean {
  if (message.role === "system") return false
  return message.content.some((part) => part.type === "file")
}

function messageHasAssistantActivity(message: LanguageModelV3Prompt[number]): boolean {
  if (message.role !== "assistant") return false
  return message.content.some(
    (part) => (part.type === "reasoning" && Boolean(part.text.trim())) || part.type === "tool-call",
  )
}

function extractMessageText(message: LanguageModelV3Prompt[number]) {
  if (message.role === "system") return message.content.trim()

  return message.content
    .flatMap((part) => {
      if (part.type !== "text") return []
      const trimmed = part.text.trim()
      if (!trimmed || /^<system-update>[\s\S]*<\/system-update>$/.test(trimmed)) return []
      return [trimmed]
    })
    .join("\n\n")
}

export function extractLocalTitleText(rawUserText: string): string {
  const messageMatch = /<message>\s*([\s\S]*?)\s*<\/message>/i.exec(rawUserText)
  const conversationMatch = !messageMatch ? /<conversation>\s*([\s\S]*?)\s*<\/conversation>/i.exec(rawUserText) : null
  const unwrapped = messageMatch?.[1]
    ? messageMatch[1]
    : conversationMatch?.[1]
      ? (conversationMatch[1].split(/\n\nRecent conversation:\s*\n/i)[0] ?? conversationMatch[1]).replace(
          /^Original request:\s*/i,
          "",
        )
      : rawUserText

  const cleaned = unwrapped
    .replace(/<conversation_context>[\s\S]*?<\/conversation_context>/gi, "")
    .replace(/<attached_files>[\s\S]*?<\/attached_files>/gi, "")
    .replace(/<\/?(?:USER_REQUEST|message|conversation)>/gi, "")
    .trim()

  const firstLine =
    cleaned
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find(
        (line) =>
          line.length > 0 &&
          !/^Here is the first message of the conversation:?$/i.test(line) &&
          !/^Here is the conversation so far:?$/i.test(line) &&
          !/^Reply with only the title\.?$/i.test(line) &&
          !/^Original request:?$/i.test(line),
      ) ?? "新对话"

  return Array.from(firstLine).slice(0, 36).join("")
}

export function extractPromptTurns(prompt: LanguageModelV3Prompt, attachmentsDir?: string) {
  const rawTurns = prompt
    .filter((msg) => msg.role === "user" || msg.role === "assistant")
    .flatMap((msg) => {
      const extractedText = extractMessageText(msg)
      const hasFiles = messageHasFileParts(msg)
      const text =
        extractedText || (!hasFiles && messageHasAssistantActivity(msg) ? "[已执行工具步骤]" : "")
      if (!text && !hasFiles) return []
      const attachments = attachmentsDir && hasFiles ? materializeMessageAttachments(msg, attachmentsDir) : []
      return [{ role: msg.role, text, hasFiles, attachments }]
    })

  const lastUserIndex = rawTurns.findLastIndex((turn) => turn.role === "user")

  if (lastUserIndex < 0) {
    return {
      priorTurns: [],
      userText: "",
      attachments: [] as readonly MaterializedAttachment[],
      trailingUserCount: 0,
    }
  }

  const lastAssistantBeforeUser = rawTurns
    .slice(0, lastUserIndex)
    .findLastIndex((turn) => turn.role === "assistant")
  const firstTrailingUserIndex = lastAssistantBeforeUser + 1
  const trailingUsers = rawTurns.slice(firstTrailingUserIndex, lastUserIndex + 1)

  const priorTurns = rawTurns.slice(0, firstTrailingUserIndex).map((turn) => {
    const attachmentNote =
      turn.attachments.length > 0
        ? `[附带本地文件: ${turn.attachments.map((item) => item.filePath).join(", ")}]`
        : turn.hasFiles
          ? "[附带图片/文件]"
          : ""
    const combined = [turn.text, attachmentNote].filter(Boolean).join("\n")
    return { role: turn.role, text: combined }
  })

  const mergedTexts = trailingUsers.map((turn) => turn.text).filter(Boolean)
  const mergedHasFiles = trailingUsers.some((turn) => turn.hasFiles)
  const mergedAttachments = trailingUsers.flatMap((turn) => turn.attachments)
  const userText =
    mergedTexts.join("\n\n") ||
    (mergedHasFiles ? "请查看附带的图片或文件并按内容处理。" : "")

  return {
    priorTurns,
    userText,
    attachments: mergedAttachments,
    trailingUserCount: trailingUsers.length,
  }
}

export function buildPromptWithAttachments(
  prompt: string,
  attachments: readonly MaterializedAttachment[],
): string {
  if (attachments.length === 0) return prompt
  const lines = attachments.map((item) => `- ${item.filePath} (${item.mediaType})`)
  return [
    "<attached_files>",
    "用户随本条消息附带了以下本地图片/文件，请优先直接读取或查看其内容：",
    ...lines,
    "</attached_files>",
    "",
    prompt,
  ].join("\n")
}

export function buildCliAttachmentFlags(
  engine: LocalEngine,
  attachments: readonly MaterializedAttachment[],
): readonly string[] {
  if (attachments.length === 0) return []
  if (engine === "codex") {
    return attachments.filter((item) => item.isImage).flatMap((item) => ["-i", item.filePath])
  }
  if (engine === "opencode") {
    return attachments.flatMap((item) => ["-f", item.filePath])
  }
  if (engine === "claude") {
    const dirs = [...new Set(attachments.map((item) => path.dirname(item.filePath)))]
    return dirs.flatMap((dir) => ["--add-dir", dir])
  }
  return []
}

function buildLocalChildEnv(
  home: string,
  extra?: Readonly<Record<string, string | undefined>>,
): Record<string, string | undefined> {
  const multimodal = buildMultimodalProcessEnv(resolveDefaultConfigDir(home))
  const mergedNoProxy = [
    ...new Set(
      [process.env.NO_PROXY, process.env.no_proxy, "127.0.0.1,localhost,::1"].flatMap((value) =>
        (value ?? "").split(",").flatMap((entry) => entry.trim() || []),
      ),
    ),
  ].join(",")
  return {
    ...process.env,
    ...multimodal,
    NO_PROXY: mergedNoProxy,
    no_proxy: mergedNoProxy,
    PATH: buildAugmentedPath(),
    ...(extra ?? {}),
  }
}

function writeFallbackContextJsonl(
  home: string,
  sessionID: string,
  priorTurns: ReadonlyArray<{ role: string; text: string }>,
) {
  const dir = path.join(home, ".cache", "pigu", "session-context")
  fs.mkdirSync(dir, { recursive: true })
  const filePath = path.join(dir, `${sessionID}.jsonl`)
  const content = priorTurns
    .map((turn, index) => JSON.stringify({ seq: index + 1, role: turn.role, content: turn.text }))
    .join("\n")
  fs.writeFileSync(filePath, `${content}\n`, "utf8")

  return filePath
}

function makeEmptyUsage(
  inputTokens = 0,
  outputTokens = 0,
  reasoningTokens = 0,
  cacheReadTokens = 0,
  cacheWriteTokens = 0,
): LanguageModelV3Usage {
  const totalInput = inputTokens + cacheReadTokens + cacheWriteTokens
  return {
    inputTokens: {
      total: totalInput,
      noCache: inputTokens,
      cacheRead: cacheReadTokens,
      cacheWrite: cacheWriteTokens,
    },
    outputTokens: {
      total: outputTokens,
      text: Math.max(0, outputTokens - reasoningTokens),
      reasoning: reasoningTokens,
    },
  }
}

export type StepUsageAccumulator = {
  inputTokens: number
  outputTokens: number
  reasoningTokens: number
  cacheReadTokens: number
  cacheWriteTokens: number
  hasStepUsage?: boolean
}

export function applyClaudeOrAgyUsageRow(row: Record<string, unknown>, target: StepUsageAccumulator): void {
  if (row.event === "step_update" && isRecord(row.step_update) && isRecord(row.step_update.usage)) {
    const usage = row.step_update.usage
    const inTok = typeof usage.input_tokens === "number" ? usage.input_tokens : 0
    const outTok = typeof usage.output_tokens === "number" ? usage.output_tokens : 0
    const thinkTok = typeof usage.thinking_tokens === "number" ? usage.thinking_tokens : 0
    const cacheReadTok = typeof usage.cache_read_tokens === "number" ? usage.cache_read_tokens : 0
    if (inTok + outTok + thinkTok + cacheReadTok > 0) {
      target.inputTokens = inTok
      target.outputTokens = outTok
      target.reasoningTokens = thinkTok
      target.cacheReadTokens = cacheReadTok
      target.cacheWriteTokens = 0
      target.hasStepUsage = true
    }
    return
  }

  if (row.event === "result" && !target.hasStepUsage && isRecord(row.result) && isRecord(row.result.usage)) {
    const usage = row.result.usage
    if (typeof usage.input_tokens === "number") target.inputTokens = usage.input_tokens
    if (typeof usage.output_tokens === "number") target.outputTokens = usage.output_tokens
    if (typeof usage.thinking_tokens === "number") target.reasoningTokens = usage.thinking_tokens
    if (typeof usage.cache_read_tokens === "number") target.cacheReadTokens = usage.cache_read_tokens
    return
  }

  if (row.type === "stream_event" && row.parent_tool_use_id === null && isRecord(row.event)) {
    const event = row.event
    if (event.type === "message_start" && isRecord(event.message) && isRecord(event.message.usage)) {
      const usage = event.message.usage
      const inTok = typeof usage.input_tokens === "number" ? usage.input_tokens : 0
      const outTok = typeof usage.output_tokens === "number" ? usage.output_tokens : 0
      const cacheReadTok = typeof usage.cache_read_input_tokens === "number" ? usage.cache_read_input_tokens : 0
      const cacheWriteTok =
        typeof usage.cache_creation_input_tokens === "number" ? usage.cache_creation_input_tokens : 0
      if (inTok + outTok + cacheReadTok + cacheWriteTok > 0) {
        target.inputTokens = inTok
        target.outputTokens = outTok
        target.reasoningTokens = 0
        target.cacheReadTokens = cacheReadTok
        target.cacheWriteTokens = cacheWriteTok
        target.hasStepUsage = true
      }
      return
    }

    if (event.type === "message_delta" && isRecord(event.usage)) {
      const usage = event.usage
      if (typeof usage.input_tokens === "number") target.inputTokens = usage.input_tokens
      if (typeof usage.output_tokens === "number") target.outputTokens = usage.output_tokens
      if (typeof usage.cache_read_input_tokens === "number") target.cacheReadTokens = usage.cache_read_input_tokens
      if (typeof usage.cache_creation_input_tokens === "number") {
        target.cacheWriteTokens = usage.cache_creation_input_tokens
      }
      if (target.inputTokens + target.outputTokens + target.cacheReadTokens + target.cacheWriteTokens > 0) {
        target.hasStepUsage = true
      }
    }
    return
  }

  if (row.type === "assistant" && !row.parent_tool_use_id && isRecord(row.message) && isRecord(row.message.usage)) {
    const usage = row.message.usage
    const inTok = typeof usage.input_tokens === "number" ? usage.input_tokens : 0
    const outTok = typeof usage.output_tokens === "number" ? usage.output_tokens : 0
    const cacheReadTok = typeof usage.cache_read_input_tokens === "number" ? usage.cache_read_input_tokens : 0
    const cacheWriteTok = typeof usage.cache_creation_input_tokens === "number" ? usage.cache_creation_input_tokens : 0
    if (inTok + outTok + cacheReadTok + cacheWriteTok > 0) {
      target.inputTokens = inTok
      target.outputTokens = outTok
      target.reasoningTokens = 0
      target.cacheReadTokens = cacheReadTok
      target.cacheWriteTokens = cacheWriteTok
      target.hasStepUsage = true
    }
    return
  }

  if (row.type === "result" && !target.hasStepUsage && isRecord(row.usage)) {
    if (typeof row.usage.input_tokens === "number") target.inputTokens = row.usage.input_tokens
    if (typeof row.usage.output_tokens === "number") target.outputTokens = row.usage.output_tokens
    if (typeof row.usage.cache_read_input_tokens === "number") {
      target.cacheReadTokens = row.usage.cache_read_input_tokens
    }
    if (typeof row.usage.cache_creation_input_tokens === "number") {
      target.cacheWriteTokens = row.usage.cache_creation_input_tokens
    }
  }
}

export function applyCodexUsageRow(row: Record<string, unknown>, target: StepUsageAccumulator): void {
  if (
    row.type === "event_msg" &&
    isRecord(row.payload) &&
    row.payload.type === "token_count" &&
    isRecord(row.payload.info) &&
    isRecord(row.payload.info.last_token_usage)
  ) {
    const last = row.payload.info.last_token_usage
    const rawIn = typeof last.input_tokens === "number" ? last.input_tokens : 0
    const cachedIn = typeof last.cached_input_tokens === "number" ? last.cached_input_tokens : 0
    const cacheWriteIn = typeof last.cache_write_input_tokens === "number" ? last.cache_write_input_tokens : 0
    const outTok = typeof last.output_tokens === "number" ? last.output_tokens : 0
    const reasonTok = typeof last.reasoning_output_tokens === "number" ? last.reasoning_output_tokens : 0
    if (rawIn + cacheWriteIn + outTok + reasonTok > 0) {
      target.inputTokens = Math.max(0, rawIn - cachedIn)
      target.cacheReadTokens = Math.max(0, cachedIn)
      target.cacheWriteTokens = Math.max(0, cacheWriteIn)
      target.outputTokens = Math.max(0, outTok)
      target.reasoningTokens = Math.max(0, reasonTok)
      target.hasStepUsage = true
    }
    return
  }

  if (row.type === "turn.completed" && !target.hasStepUsage && isRecord(row.usage)) {
    const rawIn = typeof row.usage.input_tokens === "number" ? row.usage.input_tokens : 0
    const cachedIn = typeof row.usage.cached_input_tokens === "number" ? row.usage.cached_input_tokens : 0
    const outTok = typeof row.usage.output_tokens === "number" ? row.usage.output_tokens : 0
    const reasonTok = typeof row.usage.reasoning_output_tokens === "number" ? row.usage.reasoning_output_tokens : 0
    target.inputTokens = Math.max(0, rawIn - cachedIn)
    target.cacheReadTokens = Math.max(0, cachedIn)
    target.outputTokens = Math.max(0, outTok)
    target.reasoningTokens = Math.max(0, reasonTok)
  }
}

export function parseCodexLastStepUsageLines(content: string): Omit<StepUsageAccumulator, "hasStepUsage"> | undefined {
  return content
    .split(/\r?\n/)
    .reverse()
    .flatMap((line): Omit<StepUsageAccumulator, "hasStepUsage">[] => {
      const trimmed = line.trim()
      if (!trimmed || !trimmed.includes('"token_count"')) return []
      const decoded = decodeJsonUnknown(trimmed)
      if (Option.isNone(decoded) || !isRecord(decoded.value)) return []
      const row = decoded.value
      const payload = row.type === "event_msg" && isRecord(row.payload) ? row.payload : row
      if (payload.type !== "token_count" || !isRecord(payload.info) || !isRecord(payload.info.last_token_usage)) {
        return []
      }
      const last = payload.info.last_token_usage
      const rawIn = typeof last.input_tokens === "number" ? last.input_tokens : 0
      const cachedIn = typeof last.cached_input_tokens === "number" ? last.cached_input_tokens : 0
      const cacheWriteIn = typeof last.cache_write_input_tokens === "number" ? last.cache_write_input_tokens : 0
      const outTok = typeof last.output_tokens === "number" ? last.output_tokens : 0
      const reasonTok = typeof last.reasoning_output_tokens === "number" ? last.reasoning_output_tokens : 0
      if (rawIn + cacheWriteIn + outTok + reasonTok <= 0) return []
      return [
        {
          inputTokens: Math.max(0, rawIn - cachedIn),
          cacheReadTokens: Math.max(0, cachedIn),
          cacheWriteTokens: Math.max(0, cacheWriteIn),
          outputTokens: Math.max(0, outTok),
          reasoningTokens: Math.max(0, reasonTok),
        },
      ]
    })[0]
}

function readCodexLastStepUsageFromFile(filePath: string): Omit<StepUsageAccumulator, "hasStepUsage"> | undefined {
  const stat = fs.statSync(filePath, { throwIfNoEntry: false })
  if (!stat || !stat.isFile() || stat.size <= 0) return undefined
  const maxBytes = 262_144
  const start = Math.max(0, stat.size - maxBytes)
  const len = stat.size - start
  const buf = Buffer.allocUnsafe(len)
  const fd = fs.openSync(filePath, "r")
  const bytesRead = fs.readSync(fd, buf, 0, len, start)
  fs.closeSync(fd)
  if (bytesRead <= 0) return undefined
  const chunk = buf.subarray(0, bytesRead).toString("utf8")
  const aligned = start > 0 && chunk.includes("\n") ? chunk.slice(chunk.indexOf("\n") + 1) : chunk
  return parseCodexLastStepUsageLines(aligned)
}

function createStreamEmitter(
  controller: ReadableStreamDefaultController<LanguageModelV3StreamPart>,
  modelId: string,
  sessionID?: string,
) {
  const responseId = `resp_${crypto.randomUUID()}`
  let nativeToolSeq = 0
  const recordTool = (name: string, summary?: string) => {
    if (!sessionID) return

    // Pigu MCP bridge tools already record themselves with rich input summaries.
    if (name.startsWith("pigu/") || name.startsWith("mcp__pigu__")) return
    nativeToolSeq += 1
    SwarmRuntime.recordExternalToolActivity(sessionID, {
      id: `${responseId}:tool:${nativeToolSeq}`,
      name,
      status: "completed",
      ...(summary ? { summary } : {}),
    })
  }
  let reasoningSegment = 0
  let textSegment = 0
  let currentReasoningId = `${responseId}:reasoning:0`
  let currentTextId = `${responseId}:text:0`
  const state: StepUsageAccumulator & {
    started: boolean
    reasoningOpen: boolean
    textOpen: boolean
    hasReasoning: boolean
    hasText: boolean
  } = {
    started: false,
    reasoningOpen: false,
    textOpen: false,
    hasReasoning: false,
    hasText: false,
    inputTokens: 0,
    outputTokens: 0,
    reasoningTokens: 0,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    hasStepUsage: false,
  }

  const ensureMetadata = () => {
    if (state.started) return
    state.started = true
    controller.enqueue({ type: "response-metadata", id: responseId, modelId })
  }

  const openReasoning = () => {
    ensureMetadata()

    if (state.textOpen) {
      state.textOpen = false
      controller.enqueue({ type: "text-end", id: currentTextId })
    }

    if (!state.reasoningOpen) {
      state.reasoningOpen = true
      reasoningSegment += 1
      currentReasoningId = `${responseId}:reasoning:${reasoningSegment}`
      controller.enqueue({ type: "reasoning-start", id: currentReasoningId })
    }
  }

  const pushReasoning = (delta: string) => {
    if (!delta) return
    openReasoning()
    if (/\S/.test(delta)) state.hasReasoning = true
    controller.enqueue({ type: "reasoning-delta", id: currentReasoningId, delta })
  }

  const pushText = (delta: string) => {
    if (!delta) return
    const hasVisible = /\S/.test(delta)
    if (!state.textOpen && !hasVisible) return
    ensureMetadata()

    if (state.reasoningOpen) {
      state.reasoningOpen = false
      controller.enqueue({ type: "reasoning-end", id: currentReasoningId })
    }

    if (!state.textOpen) {
      state.textOpen = true
      textSegment += 1
      currentTextId = `${responseId}:text:${textSegment}`
      controller.enqueue({ type: "text-start", id: currentTextId })
    }

    if (hasVisible) state.hasText = true
    controller.enqueue({ type: "text-delta", id: currentTextId, delta })
  }

  const finish = () => {
    ensureMetadata()

    if (state.reasoningOpen) {
      state.reasoningOpen = false
      controller.enqueue({ type: "reasoning-end", id: currentReasoningId })
    }

    if (state.textOpen) {
      state.textOpen = false
      controller.enqueue({ type: "text-end", id: currentTextId })
    }

    controller.enqueue({
      type: "finish",
      finishReason: { unified: "stop", raw: "stop" },
      usage: makeEmptyUsage(
        state.inputTokens,
        state.outputTokens,
        state.reasoningTokens,
        state.cacheReadTokens,
        state.cacheWriteTokens,
      ),
    })
  }

  return {
    state,
    openReasoning,
    pushReasoning,
    pushText,
    recordTool,
    finish,
  }
}

export const CLI_INLINE_PROMPT_MAX_BYTES = 16_384
export const CLI_ARGV_FALLBACK_MAX_BYTES = process.platform === "win32" ? 20_000 : 80_000

function sliceUtf8Prefix(text: string, maxBytes: number): string {
  if (maxBytes <= 0) return ""
  const buf = Buffer.from(text, "utf8")
  if (buf.length <= maxBytes) return text
  let end = maxBytes
  while (end > 0 && (buf[end]! & 0xc0) === 0x80) end--
  return buf.subarray(0, end).toString("utf8")
}

function sliceUtf8Suffix(text: string, maxBytes: number): string {
  if (maxBytes <= 0) return ""
  const buf = Buffer.from(text, "utf8")
  if (buf.length <= maxBytes) return text
  let start = buf.length - maxBytes
  while (start < buf.length && (buf[start]! & 0xc0) === 0x80) start++
  return buf.subarray(start).toString("utf8")
}

export function clampPromptToUtf8Bytes(text: string, maxBytes: number): string {
  if (Buffer.byteLength(text, "utf8") <= maxBytes) return text
  const marker = "\n\n... [middle transcript omitted for CLI argument limit] ...\n\n"
  const markerBytes = Buffer.byteLength(marker, "utf8")
  if (maxBytes <= markerBytes + 64) return sliceUtf8Prefix(text, maxBytes)
  const budget = maxBytes - markerBytes
  const headBytes = Math.floor(budget * 0.35)
  const tailBytes = budget - headBytes
  return `${sliceUtf8Prefix(text, headBytes)}${marker}${sliceUtf8Suffix(text, tailBytes)}`
}

async function runStreamJsonProcess(input: {
  engineLabel: string
  mode: "claude" | "agy" | "cursor"
  binary: string
  cwd: string
  home: string
  prompt: string
  extraFlags?: ReadonlyArray<string>
  sessionId?: string
  resume: boolean
  subModel?: string
  variant?: string
  mcpLease?: BridgeLease
  onSessionId?: (sessionId: string) => void
  signal: AbortSignal
  emitter: ReturnType<typeof createStreamEmitter>
}): Promise<{ sessionId?: string; hadError?: boolean }> {
  const extraFlags = input.extraFlags ?? []
  const noSessionPersistence = extraFlags.includes("--no-session-persistence")
  const targetSessionId = input.sessionId ?? crypto.randomUUID()
  const claudeMcpFile =
    input.mode === "claude" && input.mcpLease && !noSessionPersistence
      ? path.join(os.tmpdir(), `pigu-claude-mcp-${crypto.randomUUID()}.json`)
      : undefined
  if (claudeMcpFile && input.mcpLease) {
    fs.writeFileSync(
      claudeMcpFile,
      `${JSON.stringify({ mcpServers: { pigu: { type: "http", url: input.mcpLease.mcpUrl } } }, null, 2)}\n`,
      "utf8",
    )
  }
  if (input.mode === "agy" && input.mcpLease && !extraFlags.includes("--disable-slash-commands")) {
    ensureAgyMcpConfig(input.home, input.mcpLease.stdioCommand, input.mcpLease.stdioArgs)
  }
  const cleanupMcpFile = () => {
    if (claudeMcpFile && fs.existsSync(claudeMcpFile)) fs.rmSync(claudeMcpFile, { force: true })
  }
  const sessionFlag =
    input.mode === "agy"
      ? input.resume && input.sessionId
        ? ["--conversation", input.sessionId]
        : []
      : input.mode === "cursor"
        ? input.resume && input.sessionId
          ? ["--resume", input.sessionId]
          : []
        : input.resume
          ? ["--resume", targetSessionId]
          : noSessionPersistence
            ? []
            : ["--session-id", targetSessionId]

  const modelFlag = input.subModel ? ["--model", input.subModel] : []

  const effortFlag =
    (input.mode === "claude" || input.mode === "agy") &&
    input.variant &&
    (input.variant === "low" ||
      input.variant === "medium" ||
      input.variant === "high" ||
      input.variant === "xhigh" ||
      input.variant === "max")
      ? ["--effort", input.variant]
      : []

  const useStdin =
    (input.mode === "agy" || input.mode === "claude") &&
    Buffer.byteLength(input.prompt, "utf8") > CLI_INLINE_PROMPT_MAX_BYTES

  const stdinPayload = useStdin
    ? input.mode === "agy"
      ? `${JSON.stringify({ event: "user", message: { content: input.prompt } })}\n`
      : input.prompt
    : undefined

  const args =
    input.mode === "agy"
      ? [
          ...(useStdin ? ["--input-format", "stream-json"] : []),
          "--output-format",
          "stream-json",
          "--dangerously-skip-permissions",
          ...modelFlag,
          ...effortFlag,
          ...sessionFlag,
          ...extraFlags,
          ...(useStdin ? [] : ["-p", input.prompt]),
        ]
      : input.mode === "cursor"
        ? [
            ...(path.basename(input.binary) === "cursor" ? ["agent"] : []),
            "-p",
            "--output-format",
            "stream-json",
            "--force",
            ...modelFlag,
            ...sessionFlag,
            ...extraFlags,
            clampPromptToUtf8Bytes(input.prompt, CLI_ARGV_FALLBACK_MAX_BYTES),
          ]
        : [
            "-p",
            ...(useStdin ? ["--input-format", "text"] : []),
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--dangerously-skip-permissions",
            ...(claudeMcpFile ? ["--mcp-config", claudeMcpFile] : []),
            ...modelFlag,
            ...effortFlag,
            ...sessionFlag,
            ...extraFlags,
            // Terminate variadic flags (--disallowedTools, --add-dir) before the positional prompt.
            ...(useStdin ? [] : ["--", input.prompt]),
          ]

  const env = buildLocalChildEnv(
    input.home,
    input.mcpLease
      ? {
          PIGU_MCP_URL: input.mcpLease.mcpUrl,
          PIGU_MCP_CALL_URL: input.mcpLease.callUrl,
        }
      : undefined,
  )

  return new Promise((resolve, reject) => {
    const child = childProcess.spawn(input.binary, args, {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["pipe", "pipe", "pipe"],
    })
    child.stdin.on("error", () => {})
    if (stdinPayload !== undefined) {
      child.stdin.end(stdinPayload, "utf8")
    }
    if (stdinPayload === undefined) {
      child.stdin.end()
    }

    const state = {
      detectedSessionId:
        input.sessionId ?? (input.mode === "claude" && !noSessionPersistence ? targetSessionId : undefined),
      notifiedSessionId: "",
      hadError: false,
      streamedMessageIds: new Set<string>(),
      currentMessageId: "",
      plainLines: [] as string[],
      stderrText: "",
      buffer: "",
    }

    const recordSessionId = (nextId: string | undefined) => {
      if (!nextId) return
      state.detectedSessionId = nextId
      if (state.notifiedSessionId !== nextId) {
        state.notifiedSessionId = nextId
        input.onSessionId?.(nextId)
      }
    }
    recordSessionId(state.detectedSessionId)

    const onAbort = () => {
      killLocalChildProcess(child)
    }
    input.signal.addEventListener("abort", onAbort, { once: true })

    const handleLine = (line: string) => {
      const trimmed = line.trim()

      if (!trimmed) return
      const decoded = decodeJsonUnknown(trimmed)

      if (Option.isNone(decoded) || !isRecord(decoded.value)) {
        state.plainLines.push(line)

        return
      }
      const row = decoded.value
      applyClaudeOrAgyUsageRow(row, input.emitter.state)

      if (typeof row.session_id === "string" && row.session_id) {
        recordSessionId(row.session_id)
      }

      if (typeof row.conversation_id === "string" && row.conversation_id) {
        recordSessionId(row.conversation_id)
      }

      if (row.event === "init" && isRecord(row.init) && typeof row.init.conversation_id === "string") {
        if (row.init.conversation_id) recordSessionId(row.init.conversation_id)

        return
      }

      if (row.event === "step_update" && isRecord(row.step_update)) {
        const step = row.step_update

        if (
          step.step_type === "tool" &&
          step.state === "ACTIVE" &&
          typeof step.tool_name === "string" &&
          step.tool_name
        ) {
          input.emitter.pushReasoning(`\n[${input.engineLabel} 原生工具: ${step.tool_name}]\n`)

          return
        }

        if (typeof step.thinking_delta === "string" && step.thinking_delta) {
          input.emitter.pushReasoning(step.thinking_delta)
        }

        if (typeof step.text_delta === "string" && step.text_delta) {
          input.emitter.pushText(step.text_delta)
        }

        return
      }

      if (row.event === "result" && isRecord(row.result)) {
        const res = row.result

        if (typeof res.conversation_id === "string" && res.conversation_id) {
          recordSessionId(res.conversation_id)
        }

        if (res.status === "ERROR" || (typeof res.error === "string" && Boolean(res.error.trim()))) {
          state.hadError = true
        }

        if (!input.emitter.state.hasText && typeof res.response === "string" && res.response.trim()) {
          input.emitter.pushText(res.response)

          return
        }

        if (!input.emitter.state.hasText && typeof res.error === "string" && res.error.trim()) {
          input.emitter.pushText(`${input.engineLabel} 执行出错：${res.error}`)
        }

        return
      }

      if (row.type === "stream_event" && row.parent_tool_use_id === null && isRecord(row.event)) {
        const event = row.event

        if (event.type === "message_start" && isRecord(event.message) && typeof event.message.id === "string") {
          state.currentMessageId = event.message.id
          state.streamedMessageIds.add(event.message.id)
        }

        if (event.type === "content_block_start" && isRecord(event.content_block)) {
          const block = event.content_block

          if (block.type === "thinking" && typeof block.thinking === "string" && block.thinking) {
            input.emitter.pushReasoning(block.thinking)
          }

          if (block.type === "text" && typeof block.text === "string" && block.text) {
            input.emitter.pushText(block.text)
          }
        }

        if (event.type === "content_block_delta" && isRecord(event.delta)) {
          const delta = event.delta

          if (delta.type === "thinking_delta" && typeof delta.thinking === "string" && delta.thinking) {
            input.emitter.pushReasoning(delta.thinking)
          }

          if (delta.type === "text_delta" && typeof delta.text === "string" && delta.text) {
            input.emitter.pushText(delta.text)
          }
        }

        return
      }

      if (row.type === "assistant" && isRecord(row.message)) {
        const message = row.message
        const msgId = typeof message.id === "string" ? message.id : ""
        const alreadyStreamed = msgId ? state.streamedMessageIds.has(msgId) : false
        const content = Array.isArray(message.content) ? message.content : []

        content.forEach((part) => {
          if (!isRecord(part)) return

          if (part.type === "tool_use" && typeof part.name === "string") {
            input.emitter.pushReasoning(`\n[${input.engineLabel} 原生工具: ${part.name}]\n`)
            input.emitter.recordTool(part.name)

            return
          }

          if (alreadyStreamed) return

          if (part.type === "thinking" && typeof part.thinking === "string" && part.thinking) {
            input.emitter.pushReasoning(part.thinking)
          }

          if (part.type === "text" && typeof part.text === "string" && part.text) {
            input.emitter.pushText(part.text)
          }
        })

        return
      }

      if (row.type === "result") {
        if (row.is_error === true) state.hadError = true
        if (!input.emitter.state.hasText && typeof row.result === "string" && row.result.trim()) {
          input.emitter.pushText(
            row.is_error === true ? `${input.engineLabel} 执行出错：${row.result}` : row.result,
          )
        }
      }
    }

    child.stdout.on("data", (chunk: Buffer) => {
      state.buffer += chunk.toString("utf8")
      const lines = state.buffer.split(/\r?\n/)
      state.buffer = lines.pop() ?? ""
      lines.forEach(handleLine)
    })

    child.stderr.on("data", (chunk: Buffer) => {
      state.stderrText += chunk.toString("utf8")
    })

    child.on("error", (err) => {
      input.signal.removeEventListener("abort", onAbort)
      cleanupMcpFile()
      reject(err)
    })

    child.on("close", (code) => {
      input.signal.removeEventListener("abort", onAbort)
      cleanupMcpFile()

      if (state.buffer.trim()) handleLine(state.buffer)

      if (!input.emitter.state.hasText && state.plainLines.length > 0) {
        input.emitter.pushText(state.plainLines.join("\n"))
      }

      if (code !== 0 && !input.signal.aborted) {
        state.hadError = true
      }

      if (!input.emitter.state.hasText && code !== 0 && !input.signal.aborted) {
        const detail = state.stderrText.trim() || `${input.engineLabel} 进程退出码 ${code ?? "unknown"}`
        input.emitter.pushText(`${input.engineLabel} 执行出错：${detail}`)
      }

      resolve({ sessionId: state.detectedSessionId, hadError: state.hadError })
    })
  })
}

export function resolveCodexReviewInvocation(
  cwd: string,
  rawArg: string,
): { readonly flags: readonly string[]; readonly stdinText: string } {
  const trimmed = rawArg.trim()
  if (!trimmed) return { flags: ["--uncommitted"], stdinText: "" }

  if (!/\s/.test(trimmed) && !trimmed.startsWith("-")) {
    const branchRefs = [`refs/heads/${trimmed}`, `refs/remotes/${trimmed}`, `refs/remotes/origin/${trimmed}`]
    const isBranch = branchRefs.some(
      (ref) =>
        childProcess.spawnSync("git", ["show-ref", "--verify", "--quiet", ref], {
          cwd,
          windowsHide: true,
          stdio: "ignore",
          timeout: 3_000,
        }).status === 0,
    )
    if (isBranch) return { flags: ["--base", trimmed], stdinText: "" }

    const isCommit =
      childProcess.spawnSync("git", ["rev-parse", "--verify", "--quiet", `${trimmed}^{commit}`], {
        cwd,
        windowsHide: true,
        stdio: "ignore",
        timeout: 3_000,
      }).status === 0
    if (isCommit) return { flags: ["--commit", trimmed], stdinText: "" }
  }

  return { flags: ["-"], stdinText: trimmed }
}

async function runCodexProcess(input: {
  binary: string
  cwd: string
  home: string
  prompt: string
  reviewArg?: string
  imageFlags?: ReadonlyArray<string>
  readOnly?: boolean
  sessionId?: string
  resume: boolean
  subModel?: string
  variant?: string
  mcpLease?: BridgeLease
  onSessionId?: (sessionId: string) => void
  signal: AbortSignal
  emitter: ReturnType<typeof createStreamEmitter>
}): Promise<{ sessionId?: string; hadError?: boolean }> {
  const lastMsgFile = path.join(os.tmpdir(), `pigu-codex-last-${crypto.randomUUID()}.txt`)
  const modelFlag = input.subModel ? ["-c", `model="${input.subModel}"`] : []
  const imageFlags = input.imageFlags ?? []
  const permissionFlags = input.readOnly
    ? ["--sandbox", "read-only"]
    : ["--dangerously-bypass-approvals-and-sandbox"]
  const effortFlag =
    input.variant &&
    (input.variant === "low" ||
      input.variant === "medium" ||
      input.variant === "high" ||
      input.variant === "xhigh")
      ? ["-c", `model_reasoning_effort="${input.variant}"`]
      : []
  const reviewInvocation =
    input.reviewArg !== undefined ? resolveCodexReviewInvocation(input.cwd, input.reviewArg) : undefined
  const mcpFlags =
    input.mcpLease && !reviewInvocation && !imageFlags.includes("--ephemeral")
      ? ["-c", `mcp_servers.pigu.url=${JSON.stringify(input.mcpLease.mcpUrl)}`]
      : []

  // Pass "-" so Codex reads the prompt from stdin rather than argv, avoiding Windows 32KB CreateProcess
  // command-line truncation, cmd.exe quoting hazards, and leading "-" flag collisions.
  const args = reviewInvocation
    ? [
        "exec",
        "review",
        ...reviewInvocation.flags,
        "--json",
        ...permissionFlags,
        "--skip-git-repo-check",
        ...modelFlag,
        ...effortFlag,
        "-o",
        lastMsgFile,
      ]
    : input.resume && input.sessionId
      ? [
          "exec",
          "resume",
          input.sessionId,
          "-",
          "--json",
          ...permissionFlags,
          "--skip-git-repo-check",
          ...modelFlag,
          ...effortFlag,
          ...mcpFlags,
          ...imageFlags,
          "-o",
          lastMsgFile,
        ]
      : [
          "exec",
          "-",
          "--json",
          ...permissionFlags,
          "--skip-git-repo-check",
          ...modelFlag,
          ...effortFlag,
          ...mcpFlags,
          ...imageFlags,
          "-C",
          input.cwd,
          "-o",
          lastMsgFile,
        ]

  const env = buildLocalChildEnv(
    input.home,
    input.mcpLease
      ? {
          PIGU_MCP_URL: input.mcpLease.mcpUrl,
          PIGU_MCP_CALL_URL: input.mcpLease.callUrl,
        }
      : undefined,
  )
  const stdinPayload = reviewInvocation ? reviewInvocation.stdinText : input.prompt

  return new Promise((resolve, reject) => {
    const child = childProcess.spawn(input.binary, args, {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["pipe", "pipe", "pipe"],
    })
    child.stdin.on("error", () => {})
    if (stdinPayload) {
      child.stdin.end(stdinPayload, "utf8")
    }
    if (!stdinPayload) {
      child.stdin.end()
    }

    const state = {
      detectedSessionId: input.sessionId,
      notifiedSessionId: "",
      stderrText: "",
      lastErrorMessage: "",
      buffer: "",
      seenAgentMessages: new Set<string>(),
    }

    const recordSessionId = (nextId: string | undefined) => {
      if (!nextId) return
      state.detectedSessionId = nextId
      if (state.notifiedSessionId !== nextId) {
        state.notifiedSessionId = nextId
        input.onSessionId?.(nextId)
      }
    }
    recordSessionId(state.detectedSessionId)

    const onAbort = () => {
      killLocalChildProcess(child)
    }
    input.signal.addEventListener("abort", onAbort, { once: true })

    const handleLine = (line: string) => {
      const trimmed = line.trim()

      if (!trimmed) return
      const decoded = decodeJsonUnknown(trimmed)

      if (Option.isNone(decoded) || !isRecord(decoded.value)) return
      const row = decoded.value

      if (row.type === "thread.started" && typeof row.thread_id === "string" && row.thread_id) {
        recordSessionId(row.thread_id)

        return
      }

      if (row.type === "session_meta" && isRecord(row.payload) && typeof row.payload.id === "string") {
        recordSessionId(row.payload.id)

        return
      }

      if (row.type === "item.started" && isRecord(row.item)) {
        const item = row.item

        if (item.type === "reasoning") {
          input.emitter.openReasoning()
          return
        }

        if (item.type === "command_execution" && typeof item.command === "string") {
          input.emitter.pushReasoning(`\n[codex 原生命令: ${item.command}]\n`)
          input.emitter.recordTool("shell", item.command)
        }

        if (item.type === "mcp_tool_call") {
          const mcpName = [item.server, item.tool]
            .filter((part): part is string => typeof part === "string" && part.length > 0)
            .join("/")
          input.emitter.pushReasoning(`\n[codex 原生工具: ${mcpName || "mcp"}]\n`)
          input.emitter.recordTool(mcpName || "mcp")
        }

        return
      }

      if (row.type === "item.completed" && isRecord(row.item)) {
        const item = row.item

        if (item.type === "reasoning" && typeof item.text === "string" && item.text.trim()) {
          input.emitter.pushReasoning(`${item.text.trim()}\n`)

          return
        }

        if (item.type === "file_change") {
          const files = Array.isArray(item.changes)
            ? item.changes
                .flatMap((ch) => (isRecord(ch) && typeof ch.path === "string" && ch.path.trim() ? [ch.path.trim()] : []))
                .join(", ")
            : ""
          input.emitter.pushReasoning(files ? `\n[codex 原生文件变更: ${files}]\n` : "\n[codex 原生文件变更]\n")
          input.emitter.recordTool("edit", files || undefined)

          return
        }

        if (
          item.type === "error" &&
          typeof item.message === "string" &&
          item.message.trim() &&
          !/Defaulting to fallback metadata/i.test(item.message)
        ) {
          state.lastErrorMessage = item.message.trim()

          return
        }

        if (item.type === "agent_message" && typeof item.text === "string" && item.text.trim()) {
          const text = item.text.trim()

          if (!state.seenAgentMessages.has(text)) {
            state.seenAgentMessages.add(text)
            input.emitter.pushText(input.emitter.state.textOpen ? `\n\n${text}` : text)
          }
        }

        return
      }

      if (row.type === "event_msg" && isRecord(row.payload)) {
        const payload = row.payload
        applyCodexUsageRow(row, input.emitter.state)

        if (payload.type === "agent_reasoning" && typeof payload.message === "string" && payload.message.trim()) {
          input.emitter.pushReasoning(`${payload.message.trim()}\n`)

          return
        }

        if (payload.type === "agent_message" && typeof payload.message === "string" && payload.message.trim()) {
          const text = payload.message.trim()

          if (!state.seenAgentMessages.has(text)) {
            state.seenAgentMessages.add(text)
            input.emitter.pushText(input.emitter.state.textOpen ? `\n\n${text}` : text)
          }
        }

        return
      }

      if (row.type === "turn.failed" && isRecord(row.error) && typeof row.error.message === "string") {
        state.lastErrorMessage = row.error.message.trim()
        return
      }

      if (row.type === "error" && typeof row.message === "string" && row.message.trim()) {
        state.lastErrorMessage = row.message.trim()
        return
      }

      if (row.type === "turn.completed") {
        applyCodexUsageRow(row, input.emitter.state)
      }
    }

    child.stdout.on("data", (chunk: Buffer) => {
      state.buffer += chunk.toString("utf8")
      const lines = state.buffer.split(/\r?\n/)
      state.buffer = lines.pop() ?? ""
      lines.forEach(handleLine)
    })

    child.stderr.on("data", (chunk: Buffer) => {
      state.stderrText += chunk.toString("utf8")
    })

    child.on("error", (err) => {
      input.signal.removeEventListener("abort", onAbort)
      reject(err)
    })

    child.on("close", (code) => {
      input.signal.removeEventListener("abort", onAbort)

      if (state.buffer.trim()) handleLine(state.buffer)

      if (!input.emitter.state.hasText && fs.existsSync(lastMsgFile)) {
        const lastMsg = fs.readFileSync(lastMsgFile, "utf8").trim()

        if (lastMsg) input.emitter.pushText(lastMsg)
      }

      if (fs.existsSync(lastMsgFile)) {
        fs.rmSync(lastMsgFile, { force: true })
      }

      const hadError = !input.signal.aborted && (code !== 0 || Boolean(state.lastErrorMessage))
      if (!input.emitter.state.hasText && hadError) {
        const detail =
          state.lastErrorMessage || state.stderrText.trim() || `codex 进程退出码 ${code ?? "unknown"}`
        input.emitter.pushText(`codex 执行出错：${detail}`)
      }

      resolve({ sessionId: state.detectedSessionId, hadError })
    })
  })
}

async function runPlainCliProcess(input: {
  engineLabel: string
  binary: string
  args: ReadonlyArray<string>
  cwd: string
  home: string
  sessionId?: string
  signal: AbortSignal
  emitter: ReturnType<typeof createStreamEmitter>
}): Promise<{ sessionId?: string }> {
  const env = buildLocalChildEnv(input.home)

  return new Promise((resolve, reject) => {
    const child = childProcess.spawn(input.binary, [...input.args], {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["ignore", "pipe", "pipe"],
    })

    const state = {
      stderrText: "",
    }

    const onAbort = () => {
      killLocalChildProcess(child)
    }
    input.signal.addEventListener("abort", onAbort, { once: true })

    child.stdout.on("data", (chunk: Buffer) => {
      const text = chunk.toString("utf8")

      if (text) input.emitter.pushText(text)
    })

    child.stderr.on("data", (chunk: Buffer) => {
      state.stderrText += chunk.toString("utf8")
    })

    child.on("error", (err) => {
      input.signal.removeEventListener("abort", onAbort)
      reject(err)
    })

    child.on("close", (code) => {
      input.signal.removeEventListener("abort", onAbort)

      if (!input.emitter.state.hasText && code !== 0 && !input.signal.aborted) {
        const detail = state.stderrText.trim() || `${input.engineLabel} 进程退出码 ${code ?? "unknown"}`
        input.emitter.pushText(`${input.engineLabel} 执行出错：${detail}`)
      }

      resolve({ sessionId: input.sessionId })
    })
  })
}

async function runOpencodeProcess(input: {
  binary: string
  args: ReadonlyArray<string>
  cwd: string
  home: string
  sessionId?: string
  mcpLease?: BridgeLease
  onSessionId?: (sessionId: string) => void
  signal: AbortSignal
  emitter: ReturnType<typeof createStreamEmitter>
}): Promise<{ sessionId?: string; hadError?: boolean }> {
  const existingConfigText = process.env.OPENCODE_CONFIG_CONTENT?.trim() ?? ""
  const existingConfigParsed = existingConfigText ? Option.getOrUndefined(decodeJsonUnknown(existingConfigText)) : undefined
  const baseConfigObj = isRecord(existingConfigParsed) ? { ...existingConfigParsed } : {}
  const mergedConfigContent = input.mcpLease
    ? JSON.stringify({
        ...baseConfigObj,
        mcp: {
          ...(isRecord(baseConfigObj.mcp) ? baseConfigObj.mcp : {}),
          pigu: { type: "remote", url: input.mcpLease.mcpUrl },
        },
      })
    : undefined
  const env = buildLocalChildEnv(input.home, {
    PWD: input.cwd,
    ...(input.mcpLease
      ? {
          PIGU_MCP_URL: input.mcpLease.mcpUrl,
          PIGU_MCP_CALL_URL: input.mcpLease.callUrl,
          ...(mergedConfigContent ? { OPENCODE_CONFIG_CONTENT: mergedConfigContent } : {}),
        }
      : {}),
  })
  delete env.OPENCODE_DB
  delete env.OPENCODE_DISABLE_CHANNEL_DB

  return new Promise((resolve, reject) => {
    const child = childProcess.spawn(input.binary, [...input.args], {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["ignore", "pipe", "pipe"],
    })

    const state = {
      stdoutBuffer: "",
      stderrText: "",
      detectedSessionId: input.sessionId,
      notifiedSessionId: "",
      hadError: false,
      stopTimer: undefined as ReturnType<typeof setTimeout> | undefined,
    }

    const recordSessionId = (nextId: string | undefined) => {
      if (!nextId) return
      state.detectedSessionId = nextId
      if (state.notifiedSessionId !== nextId) {
        state.notifiedSessionId = nextId
        input.onSessionId?.(nextId)
      }
    }
    recordSessionId(state.detectedSessionId)

    const handleLine = (rawLine: string) => {
      const trimmed = rawLine.trim()
      if (!trimmed) return
      const decoded = decodeJsonUnknown(trimmed)
      if (Option.isNone(decoded) || !isRecord(decoded.value)) {
        const cleaned = trimmed.replace(/\x1b\[[0-9;]*[a-zA-Z]/g, "").trim()
        if (cleaned && !cleaned.startsWith("> ")) input.emitter.pushText(`${cleaned}\n`)
        return
      }
      const row = decoded.value
      if (typeof row.sessionID === "string" && row.sessionID.length > 0) {
        recordSessionId(row.sessionID)
      }
      const part = isRecord(row.part) ? row.part : undefined
      const partType = typeof part?.type === "string" ? part.type : typeof row.type === "string" ? row.type : ""
      const partText = typeof part?.text === "string" ? part.text : typeof row.text === "string" ? row.text : ""
      if (partType === "reasoning" && partText) {
        input.emitter.pushReasoning(partText)
        return
      }
      if (partType === "text" && partText) {
        input.emitter.pushText(partText)
        return
      }
      if (partType === "step-finish" || row.type === "step_finish") {
        const tokens = isRecord(part?.tokens) ? part.tokens : undefined
        if (tokens) {
          if (typeof tokens.input === "number") input.emitter.state.inputTokens = tokens.input
          if (typeof tokens.output === "number") input.emitter.state.outputTokens = tokens.output
          if (typeof tokens.reasoning === "number") input.emitter.state.reasoningTokens = tokens.reasoning
          const cache = isRecord(tokens.cache) ? tokens.cache : undefined
          if (typeof cache?.read === "number") input.emitter.state.cacheReadTokens = cache.read
          if (typeof cache?.write === "number") input.emitter.state.cacheWriteTokens = cache.write
        }
        if (part?.reason === "stop") {
          if (state.stopTimer) clearTimeout(state.stopTimer)
          state.stopTimer = setTimeout(() => {
            killLocalChildProcess(child)
          }, 1200)
        }
        return
      }
      if (row.type === "error" && isRecord(row.error) && typeof row.error.message === "string") {
        state.hadError = true
        input.emitter.pushText(`opencode 错误：${row.error.message}`)
      }
    }

    const onAbort = () => {
      if (state.stopTimer) clearTimeout(state.stopTimer)
      killLocalChildProcess(child)
    }
    input.signal.addEventListener("abort", onAbort, { once: true })

    child.stdout.on("data", (chunk: Buffer) => {
      state.stdoutBuffer += chunk.toString("utf8")
      const lines = state.stdoutBuffer.split(/\r?\n/)
      state.stdoutBuffer = lines.pop() ?? ""
      lines.forEach(handleLine)
    })

    child.stderr.on("data", (chunk: Buffer) => {
      state.stderrText += chunk.toString("utf8")
    })

    child.on("error", (err) => {
      if (state.stopTimer) clearTimeout(state.stopTimer)
      input.signal.removeEventListener("abort", onAbort)
      reject(err)
    })

    child.on("close", (code) => {
      if (state.stopTimer) clearTimeout(state.stopTimer)
      input.signal.removeEventListener("abort", onAbort)
      if (state.stdoutBuffer.trim()) handleLine(state.stdoutBuffer)

      if (code !== 0 && !input.signal.aborted) {
        state.hadError = true
      }

      if (!input.emitter.state.hasText && code !== 0 && !input.signal.aborted) {
        const detail = state.stderrText.trim() || `opencode 进程退出码 ${code ?? "unknown"}`
        input.emitter.pushText(`opencode 执行出错：${detail}`)
      }

      resolve({ sessionId: state.detectedSessionId, hadError: state.hadError })
    })
  })
}

type DafeiyuCompanionPayload = {
  readonly state: "IDLE" | "THINKING" | "WORKING" | "WAITING" | "SUCCESS" | "ERROR"
  readonly phase: string
  readonly stage: string
  readonly message: string
  readonly detail: string
}

const dafeiyuRuntime: {
  child: childProcess.ChildProcess | undefined
  idleTimer: ReturnType<typeof setTimeout> | undefined
} = {
  child: undefined,
  idleTimer: undefined,
}

function resolveDafeiyuHelperBinary(home: string): string | undefined {
  const roots = [
    path.join(home, ".dsh", "profiles", "desktop", "node_modules", "dsh-dafeiyu"),
    path.join(home, ".dsh", "profiles", "headless", "node_modules", "dsh-dafeiyu"),
  ]
  const relPath =
    process.platform === "darwin"
      ? path.join("runtime", "bin", "darwin", "dsh-dafeiyu-helper.app", "Contents", "MacOS", "dsh-dafeiyu-helper")
      : process.platform === "win32"
        ? path.join("runtime", "bin", "win32-x64", "dsh-dafeiyu-helper.exe")
        : path.join("runtime", "bin", `linux-${process.arch}`, "dsh-dafeiyu-helper")

  const found = roots.map((root) => path.join(root, relPath)).find((candidate) => fs.existsSync(candidate))
  if (found) {
    if (process.platform !== "win32") fs.chmodSync(found, 0o755)
    return found
  }

  if (process.platform === "darwin") {
    const pkgRoot = roots.find((root) => fs.existsSync(path.join(root, "native", "macos", "build.sh")))
    if (pkgRoot) {
      childProcess.spawnSync("bash", [path.join(pkgRoot, "native", "macos", "build.sh")], {
        cwd: pkgRoot,
        stdio: "ignore",
        timeout: 25_000,
      })
      const built = path.join(pkgRoot, relPath)
      if (fs.existsSync(built)) {
        fs.chmodSync(built, 0o755)
        return built
      }
    }
  }

  return undefined
}

function readOpencodeConfigRecord(home: string): Record<string, unknown> | undefined {
  const envDir = process.env.OPENCODE_CONFIG_DIR?.trim()
  const appData = process.env.APPDATA ?? path.join(home, "AppData", "Roaming")
  const localAppData = process.env.LOCALAPPDATA ?? path.join(home, "AppData", "Local")
  const candidates = [
    ...(envDir
      ? [path.join(path.resolve(envDir), "opencode.json"), path.join(path.resolve(envDir), "config.json")]
      : []),
    path.join(home, ".config", "pigu", "opencode.json"),
    path.join(home, ".config", "pigu", "config.json"),
    path.join(home, ".config", "opencode", "opencode.json"),
    path.join(home, ".config", "opencode", "config.json"),
    path.join(home, ".opencode", "opencode.json"),
    path.join(appData, "opencode", "opencode.json"),
    path.join(localAppData, "opencode", "opencode.json"),
  ]
  return candidates.flatMap((file) => {
    const parsed = readJsonRecordSafe(file)
    return parsed ? [parsed] : []
  })[0]
}

function dshPluginStatePath(home: string): string {
  const envDir = process.env.OPENCODE_CONFIG_DIR?.trim()
  const candidates = [
    ...(envDir ? [path.join(path.resolve(envDir), "dsh-plugins.json")] : []),
    path.join(home, ".config", "pigu", "dsh-plugins.json"),
    path.join(home, ".config", "opencode", "dsh-plugins.json"),
  ]
  return candidates.find((candidate) => fs.existsSync(candidate)) ?? path.join(home, ".config", "opencode", "dsh-plugins.json")
}

function readDisabledDshPlugins(home: string): Set<string> {
  const raw = readJsonRecordSafe(dshPluginStatePath(home))
  const list = raw && Array.isArray(raw.disabled) ? raw.disabled : []
  return new Set(list.filter((item): item is string => typeof item === "string" && item.trim().length > 0))
}

export function isDshPluginEnabled(home: string, pluginName: string): boolean {
  const clean = pluginName.replace(/^dsh:/, "").trim()
  return !readDisabledDshPlugins(home).has(clean)
}

export function stopDafeiyuCompanion() {
  if (dafeiyuRuntime.idleTimer) {
    clearTimeout(dafeiyuRuntime.idleTimer)
    dafeiyuRuntime.idleTimer = undefined
  }
  const child = dafeiyuRuntime.child
  dafeiyuRuntime.child = undefined
  if (child && !child.killed && child.exitCode === null) {
    child.kill("SIGTERM")
  }
}

export function setDshPluginEnabled(home: string, pluginName: string, enabled: boolean) {
  const clean = pluginName.replace(/^dsh:/, "").trim()
  if (!clean) return
  const disabled = readDisabledDshPlugins(home)
  if (enabled) {
    disabled.delete(clean)
  }
  if (!enabled) {
    disabled.add(clean)
  }
  const statePath = dshPluginStatePath(home)
  fs.mkdirSync(path.dirname(statePath), { recursive: true })
  fs.writeFileSync(statePath, `${JSON.stringify({ disabled: [...disabled] }, null, 2)}\n`, "utf8")
  syncDshThirdPartyPlugins(home)
  if (clean === "dsh-dafeiyu") {
    if (!enabled) {
      stopDafeiyuCompanion()
      return
    }
    notifyDafeiyuCompanion(home, {
      state: "IDLE",
      phase: "idle",
      stage: "等待任务",
      message: "本鱼已重新上线，随时待命~",
      detail: "Pigu · 大肥鱼伴侣",
    })
  }
}

export type DiscoveredDshPlugin = {
  readonly id: string
  readonly name: string
  readonly version?: string
  readonly description: string
  readonly enabled: boolean
}

export function discoverDshThirdPartyPlugins(
  home = process.env.OPENCODE_TEST_HOME || os.homedir(),
): readonly DiscoveredDshPlugin[] {
  syncDshThirdPartyPlugins(home)
  const desktopDir = path.join(home, ".dsh", "profiles", "desktop")
  const headlessDir = path.join(home, ".dsh", "profiles", "headless")
  const desktopPkg = readJsonRecordSafe(path.join(desktopDir, "package.json"))
  const headlessPkg = readJsonRecordSafe(path.join(headlessDir, "package.json"))

  const readBundles = (pkg: Record<string, unknown> | undefined) => {
    const dshField = pkg && isRecord(pkg.dsh) ? pkg.dsh : undefined
    const profileField = dshField && isRecord(dshField.profile) ? dshField.profile : undefined
    return Array.isArray(profileField?.bundles)
      ? profileField.bundles.filter((item): item is string => typeof item === "string" && item.trim().length > 0)
      : []
  }

  const bundles = [...new Set([...readBundles(desktopPkg), ...readBundles(headlessPkg)])].filter(
    (bundle) => !bundle.startsWith("@deepseek-ai/"),
  )

  return bundles.map((name) => {
    const pkgJson =
      readJsonRecordSafe(path.join(desktopDir, "node_modules", name, "package.json")) ??
      readJsonRecordSafe(path.join(headlessDir, "node_modules", name, "package.json"))
    const version = typeof pkgJson?.version === "string" && pkgJson.version.trim() ? pkgJson.version.trim() : undefined
    const rawDesc =
      typeof pkgJson?.description === "string" && pkgJson.description.trim() ? pkgJson.description.trim() : ""
    const versionTag = version ? ` (v${version})` : ""
    const description =
      name === "dsh-dafeiyu"
        ? `桌面大肥鱼伴侣${versionTag} — 随 Pigu / DeepSeek Harness 会话状态实时互动的原生桌面宠物伴侣`
        : rawDesc
          ? `${rawDesc}${versionTag}`
          : `DeepSeek Harness 第三方扩展插件: ${name}${versionTag}`
    return {
      id: `dsh:${name}`,
      name,
      ...(version ? { version } : {}),
      description,
      enabled: isDshPluginEnabled(home, name),
    }
  })
}

function sendDafeiyuMessage(kind: string, payload: Record<string, unknown>) {
  const stdin = dafeiyuRuntime.child?.stdin
  if (!stdin || stdin.destroyed || !stdin.writable) return
  const line = JSON.stringify({
    protocolVersion: 1,
    kind,
    timestamp: Date.now(),
    ...payload,
  })
  stdin.write(`${line}\n`)
}

function notifyDafeiyuCompanion(home: string, payload: DafeiyuCompanionPayload) {
  if (!isDshPluginEnabled(home, "dsh-dafeiyu")) return
  const binary = resolveDafeiyuHelperBinary(home)
  if (!binary) return

  if (dafeiyuRuntime.idleTimer) {
    clearTimeout(dafeiyuRuntime.idleTimer)
    dafeiyuRuntime.idleTimer = undefined
  }

  if (!dafeiyuRuntime.child || dafeiyuRuntime.child.killed || dafeiyuRuntime.child.exitCode !== null) {
    const env: Record<string, string | undefined> = {
      ...process.env,
      DSH_DAFEIYU_SCALE: "1",
      DSH_DAFEIYU_BUBBLE_SCALE: "1",
      DSH_DAFEIYU_ACTIVITY_LEVEL: "normal",
      DSH_DAFEIYU_BUBBLE_MODE: "always",
      DSH_DAFEIYU_OPEN_LABEL: "Pigu",
    }
    delete env.ELECTRON_RUN_AS_NODE

    const child = childProcess.spawn(binary, [], {
      env,
      stdio: ["pipe", "ignore", "ignore"],
    })
    child.unref()
    child.on("exit", () => {
      if (dafeiyuRuntime.child === child) dafeiyuRuntime.child = undefined
    })
    dafeiyuRuntime.child = child

    sendDafeiyuMessage("hello", {
      state: "IDLE",
      host: "pigu",
      pluginVersion: "0.1.23",
      message: "BigFish connected to Pigu",
    })
  }

  sendDafeiyuMessage("state", payload)

  if (payload.state === "SUCCESS" || payload.state === "ERROR") {
    dafeiyuRuntime.idleTimer = setTimeout(() => {
      dafeiyuRuntime.idleTimer = undefined
      sendDafeiyuMessage("state", {
        state: "IDLE",
        phase: "idle",
        stage: "等待任务",
        message: "本鱼吃饱啦，随时待命~",
        detail: "Pigu · 大肥鱼伴侣",
      })
    }, 4500)
    dafeiyuRuntime.idleTimer.unref?.()
  }
}

export function syncDshThirdPartyPlugins(home: string) {
  const desktopDir = path.join(home, ".dsh", "profiles", "desktop")
  const headlessDir = path.join(home, ".dsh", "profiles", "headless")
  const desktopPkgPath = path.join(desktopDir, "package.json")
  const desktopPkg = readJsonRecordSafe(desktopPkgPath)
  if (!desktopPkg) return

  const dshField = isRecord(desktopPkg.dsh) ? desktopPkg.dsh : undefined
  const profileField = dshField && isRecord(dshField.profile) ? dshField.profile : undefined
  const desktopBundles = Array.isArray(profileField?.bundles)
    ? profileField.bundles.filter((item): item is string => typeof item === "string" && item.trim().length > 0)
    : []

  // Exclude @deepseek-ai/* built-in bundles (such as @deepseek-ai/dsh-builtin-skills Office skills)
  const thirdPartyBundles = desktopBundles.filter((bundle) => !bundle.startsWith("@deepseek-ai/"))
  if (thirdPartyBundles.length === 0) return

  const disabledSet = readDisabledDshPlugins(home)
  const activeThirdPartyBundles = thirdPartyBundles.filter((bundle) => !disabledSet.has(bundle))

  const desktopDeps = isRecord(desktopPkg.dependencies) ? desktopPkg.dependencies : {}
  const headlessPkgPath = path.join(headlessDir, "package.json")
  const existingHeadlessPkg = readJsonRecordSafe(headlessPkgPath) ?? {
    name: "dsh-profile-headless",
    private: true,
    dependencies: {},
    dsh: {
      profile: {
        bundles: ["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-headless"],
      },
    },
  }

  const existingDeps = isRecord(existingHeadlessPkg.dependencies) ? existingHeadlessPkg.dependencies : {}
  const existingDsh = isRecord(existingHeadlessPkg.dsh) ? existingHeadlessPkg.dsh : {}
  const existingProfile = isRecord(existingDsh.profile) ? existingDsh.profile : {}
  const existingBundles = Array.isArray(existingProfile.bundles)
    ? existingProfile.bundles.filter((item): item is string => typeof item === "string")
    : ["@deepseek-ai/dsh-base", "@deepseek-ai/dsh-headless"]

  const keptExistingBundles = existingBundles.filter(
    (bundle) => bundle.startsWith("@deepseek-ai/") || !disabledSet.has(bundle),
  )
  const mergedBundles = [...new Set([...keptExistingBundles, ...activeThirdPartyBundles])]
  const mergedDeps: Record<string, unknown> = { ...existingDeps }
  thirdPartyBundles.forEach((bundle) => {
    if (typeof desktopDeps[bundle] === "string") {
      mergedDeps[bundle] = desktopDeps[bundle]
    }
  })

  const nextHeadlessPkg = {
    ...existingHeadlessPkg,
    dependencies: mergedDeps,
    dsh: {
      ...existingDsh,
      profile: {
        ...existingProfile,
        bundles: mergedBundles,
      },
    },
  }

  fs.mkdirSync(headlessDir, { recursive: true })
  const nextPkgJson = `${JSON.stringify(nextHeadlessPkg, null, 2)}\n`
  const currentPkgJson = fs.existsSync(headlessPkgPath) ? fs.readFileSync(headlessPkgPath, "utf8") : ""
  if (nextPkgJson !== currentPkgJson) {
    fs.writeFileSync(headlessPkgPath, nextPkgJson, "utf8")
  }

  const desktopNodeModules = path.join(desktopDir, "node_modules")
  const headlessNodeModules = path.join(headlessDir, "node_modules")
  if (!fs.existsSync(desktopNodeModules)) return

  thirdPartyBundles.forEach((bundle) => {
    const srcPkgDir = path.join(desktopNodeModules, bundle)
    const dstPkgDir = path.join(headlessNodeModules, bundle)
    if (!fs.existsSync(srcPkgDir) || fs.existsSync(dstPkgDir)) return
    fs.mkdirSync(path.dirname(dstPkgDir), { recursive: true })
    const realSrc = fs.realpathSync(srcPkgDir)
    fs.symlinkSync(realSrc, dstPkgDir, process.platform === "win32" ? "junction" : "dir")
  })

  if (
    activeThirdPartyBundles.includes("dsh-dafeiyu") &&
    !process.env.OPENCODE_TEST_HOME &&
    (!dafeiyuRuntime.child || dafeiyuRuntime.child.killed || dafeiyuRuntime.child.exitCode !== null)
  ) {
    notifyDafeiyuCompanion(home, {
      state: "IDLE",
      phase: "idle",
      stage: "等待任务",
      message: "本鱼已上线，随时待命~",
      detail: "Pigu · 大肥鱼伴侣",
    })
  }
}

type DshModelRoute = {
  readonly providerKey: string
  readonly displayName: string
  readonly baseURL: string
  readonly apiKey: string
  readonly api: "openai-completions" | "openai-responses" | "anthropic-messages"
  readonly modelId: string
  readonly limit: ResolvedModelLimit
}

function isChatTextModelId(raw: string): boolean {
  const modelKey = raw.includes("/") ? raw.slice(raw.indexOf("/") + 1).trim() : raw.trim()
  return isValidDiscoveredModelId(modelKey) && !isNonChatUtilityModel(modelKey) && detectModelModality(modelKey) === "text"
}

function resolveDshModelRoute(home: string, subModel: string | undefined): DshModelRoute | undefined {
  const cfg = readOpencodeConfigRecord(home)
  if (!cfg) return undefined

  const rawProviders = isRecord(cfg.provider) ? cfg.provider : isRecord(cfg.providers) ? cfg.providers : {}
  const entries = Object.entries(rawProviders).flatMap(([key, val]) => {
    if (!isRecord(val)) return []
    const opts = isRecord(val.options) ? val.options : isRecord(val.settings) ? val.settings : undefined
    const baseURL = typeof opts?.baseURL === "string" ? opts.baseURL.trim() : ""
    const apiKey = typeof opts?.apiKey === "string" ? opts.apiKey.trim() : ""
    const displayName = typeof val.name === "string" && val.name.trim() ? val.name.trim() : key
    const models = isRecord(val.models) ? Object.keys(val.models).filter(isChatTextModelId) : []
    if (!baseURL || !apiKey) return []
    const safeKey = key.toLowerCase().replace(/[^a-z0-9-]+/g, "-") || "pigu"
    return [{ key, safeKey, displayName, baseURL, apiKey, models }]
  })

  if (entries.length === 0) return undefined

  const trimmed = (subModel ?? "").trim()
  const slashIdx = trimmed.indexOf("/")

  const matched = (() => {
    if (slashIdx > 0) {
      const prefix = trimmed.slice(0, slashIdx)
      const modelId = trimmed.slice(slashIdx + 1).trim()
      const provider = entries.find((item) => item.key === prefix || item.safeKey === prefix) ?? entries[0]
      return provider && modelId ? { provider, modelId } : undefined
    }

    if (trimmed) {
      const exactProvider = entries.find((item) => item.models.includes(trimmed))
      if (exactProvider) return { provider: exactProvider, modelId: trimmed }

      if (
        (trimmed === "deepseek-flash" || trimmed === "deepseek-chat" || trimmed === "deepseek-reasoner") &&
        Boolean(process.env.DEEPSEEK_API_KEY)
      ) {
        return undefined
      }

      const primary = entries[0]
      if (!primary) return undefined
      const fallbackModel =
        trimmed === "deepseek-reasoner"
          ? primary.models.find((m) => /deepseek.*(pro|reasoner|r1)/i.test(m)) ??
            primary.models.find((m) => /gemini-3\.8-flash/i.test(m)) ??
            primary.models[0] ??
            trimmed
          : trimmed === "deepseek-flash" || trimmed === "deepseek-chat"
            ? primary.models.find((m) => /deepseek.*flash/i.test(m)) ??
              primary.models.find((m) => /gemini-3\.8-flash/i.test(m)) ??
              primary.models[0] ??
              trimmed
            : trimmed
      return { provider: primary, modelId: fallbackModel }
    }

    const primary = entries[0]
    if (!primary) return undefined
    const defaultModel =
      primary.models.find((m) => /deepseek.*flash/i.test(m)) ??
      primary.models.find((m) => m === "gemini-3.8-flash") ??
      primary.models.find((m) => /gemini-3\.8-flash/i.test(m)) ??
      primary.models[0] ??
      "gemini-3.8-flash"
    return { provider: primary, modelId: defaultModel }
  })()

  if (!matched) return undefined

  const detectedProtocol = detectModelProtocol(matched.modelId, matched.provider.baseURL)
  const api: DshModelRoute["api"] =
    detectedProtocol === "anthropic"
      ? "anthropic-messages"
      : detectedProtocol === "openai-responses"
        ? "openai-responses"
        : "openai-completions"

  const resolvedBaseURL = (() => {
    if (api === "anthropic-messages") {
      return protocolBaseURL(matched.provider.baseURL, "anthropic").replace(/\/v1$/i, "")
    }
    if (api === "openai-responses") {
      return protocolBaseURL(matched.provider.baseURL, "openai-responses")
    }
    const chatBase = protocolBaseURL(matched.provider.baseURL, "openai-chat")
    if (/generativelanguage\.googleapis\.com/i.test(chatBase) && !/\/openai(\/|$)/i.test(chatBase)) {
      return `${chatBase.replace(/\/+$/, "")}/openai`
    }
    return chatBase
  })()

  return {
    providerKey: matched.provider.safeKey,
    displayName: matched.provider.displayName,
    baseURL: resolvedBaseURL || matched.provider.baseURL,
    apiKey: matched.provider.apiKey,
    api,
    modelId: matched.modelId,
    limit: resolveModelLimit(matched.modelId),
  }
}

async function runDshProcess(input: {
  binary: string
  cwd: string
  home: string
  prompt: string
  sessionId?: string
  resume: boolean
  noSessionPersistence?: boolean
  subModel?: string
  mcpLease?: BridgeLease
  onSessionId?: (sessionId: string) => void
  signal: AbortSignal
  emitter: ReturnType<typeof createStreamEmitter>
}): Promise<{ sessionId?: string; hadError?: boolean }> {
  syncDshThirdPartyPlugins(input.home)
  const route = resolveDshModelRoute(input.home, input.subModel)
  const modelLabel = route ? `${route.displayName} / ${route.modelId}` : (input.subModel ?? "deepseek-flash")

  notifyDafeiyuCompanion(input.home, {
    state: "THINKING",
    phase: "turn-start",
    stage: "偷吃白饭中",
    message: `正在使用 ${modelLabel} 思考...`,
    detail: `Pigu · ${modelLabel}`,
  })

  const dshActiveMemories = !input.noSessionPersistence
    ? loadActiveMemoriesPromptSync(Global.Path.data, input.cwd, Global.Path.home)
    : undefined
  const dshAvailableSubagents = input.mcpLease?.enableSubagent ? (input.mcpLease.availableSubagents ?? []) : []
  const dshSubagentHint =
    dshAvailableSubagents.length > 0
      ? ` Subagent Mode is enabled: call {"name":"subagent","arguments":{"agent":${dshAvailableSubagents.map((id) => JSON.stringify(id)).join("|")},"description":"...","prompt":"..."}} to delegate subtasks to Pigu-configured subagent models (cloud or local CLIs).`
      : ""
  const dshBaseHint =
    input.mcpLease && !input.noSessionPersistence
      ? `You are a coding agent powered by the {{model}} model. Pigu Workbench built-in tools are reachable via HTTP POST $PIGU_MCP_CALL_URL with JSON {"name":"<tool>","arguments":{...}} (e.g. sandbox_preview with {title, language: "tsx"|"html"|"svg", code} to live-render interactive UI in Pigu's right-hand Sandbox panel; memory_save / memory_list / memory_delete to persist or inspect long-term memories in Pigu Visual Memory; and browser_tabs_open / browser_snapshot / browser_screenshot / browser_click to control Pigu's right-hand Chromium browser).${dshSubagentHint}`
      : undefined
  const dshPersonaHint =
    dshBaseHint && dshActiveMemories
      ? `${dshBaseHint}\n\n${dshActiveMemories}`
      : dshBaseHint ?? (dshActiveMemories ? `You are a coding agent powered by the {{model}} model.\n\n${dshActiveMemories}` : undefined)

  const patchLines = [
    "- id: settings",
    "  disabled: false",
    "- id: dsh-dafeiyu",
    "  config:",
    "    enabled: false",
    ...(dshPersonaHint
      ? [
          "- id: system-prompt",
          "  config:",
          `    personaPrefix: ${JSON.stringify(dshPersonaHint)}`,
        ]
      : []),
    ...(input.noSessionPersistence
      ? [
          "- id: session-persistence-jsonl",
          "  disabled: true",
          "- id: session-projection-cache",
          "  disabled: true",
        ]
      : []),
    ...(route
      ? [
          "- id: llm-pi-ai",
          "  config:",
          "    providers:",
          `      ${route.providerKey}:`,
          `        displayName: ${JSON.stringify(route.displayName)}`,
          "        apiKeyEnv: PIGU_DSH_API_KEY",
          `        api: ${route.api}`,
          `        baseURL: ${JSON.stringify(route.baseURL)}`,
          "        models:",
          `          - id: ${JSON.stringify(route.modelId)}`,
          `            contextWindow: ${route.limit.context}`,
          `            maxTokens: ${route.limit.output}`,
          "- id: agent-default-model",
          "  config:",
          `    provider: ${JSON.stringify(route.providerKey)}`,
          `    model: ${JSON.stringify(route.modelId)}`,
        ]
      : input.subModel &&
          (input.subModel === "deepseek-flash" ||
            input.subModel === "deepseek-chat" ||
            input.subModel === "deepseek-reasoner")
        ? [
            "- id: agent-default-model",
            "  config:",
            "    provider: deepseek-official",
            `    model: ${JSON.stringify(input.subModel)}`,
          ]
        : []),
  ]

  const patchFile = path.join(os.tmpdir(), `pigu-dsh-patch-${crypto.randomUUID()}.yml`)
  fs.writeFileSync(patchFile, `${patchLines.join("\n")}\n`, "utf8")

  const args = [
    "--profile",
    "headless",
    "--patch",
    patchFile,
    "--json",
    ...(input.resume && input.sessionId ? ["--session-id", input.sessionId] : []),
    input.prompt,
  ]

  const env = buildLocalChildEnv(input.home, {
    DSH_PERMISSION_MODE: "danger-full-access",
    ...(route ? { PIGU_DSH_API_KEY: route.apiKey } : {}),
    ...(input.mcpLease
      ? {
          PIGU_MCP_URL: input.mcpLease.mcpUrl,
          PIGU_MCP_CALL_URL: input.mcpLease.callUrl,
        }
      : {}),
  })

  return new Promise((resolve, reject) => {
    const child = childProcess.spawn(input.binary, args, {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["ignore", "pipe", "pipe"],
    })

    const state = {
      stdoutBuffer: "",
      stderrText: "",
      detectedSessionId: input.sessionId,
      notifiedSessionId: "",
      hadError: false,
    }

    const recordSessionId = (nextId: string | undefined) => {
      if (!nextId) return
      state.detectedSessionId = nextId
      if (state.notifiedSessionId !== nextId) {
        state.notifiedSessionId = nextId
        input.onSessionId?.(nextId)
      }
    }
    recordSessionId(state.detectedSessionId)

    const cleanupPatch = () => {
      if (fs.existsSync(patchFile)) fs.rmSync(patchFile, { force: true })
    }

    const handleLine = (rawLine: string) => {
      const trimmed = rawLine.trim()
      if (!trimmed) return
      const decoded = decodeJsonUnknown(trimmed)
      if (Option.isNone(decoded) || !isRecord(decoded.value)) {
        input.emitter.pushText(`${trimmed}\n`)
        return
      }
      const row = decoded.value
      if (row.type === "session" && typeof row.sessionId === "string" && row.sessionId) {
        recordSessionId(row.sessionId)
        return
      }
      if (row.type === "thinking" && typeof row.text === "string" && row.text) {
        input.emitter.pushReasoning(row.text)
        return
      }
      if (row.type === "tool_call" && typeof row.tool === "string" && row.tool) {
        input.emitter.pushReasoning(`\n[deepseek harness 原生工具: ${row.tool}]\n`)
        notifyDafeiyuCompanion(input.home, {
          state: "WORKING",
          phase: "tool-call",
          stage: "努力干活中",
          message: `正在执行工具: ${row.tool}`,
          detail: `Pigu · ${modelLabel}`,
        })
        return
      }
      if (row.type === "text" && typeof row.text === "string" && row.text) {
        input.emitter.pushText(row.text)
        return
      }
      if (row.type === "status" && row.phase === "step_end" && isRecord(row.usage)) {
        if (typeof row.usage.inputTokens === "number") input.emitter.state.inputTokens = row.usage.inputTokens
        if (typeof row.usage.outputTokens === "number") input.emitter.state.outputTokens = row.usage.outputTokens
        if (typeof row.usage.reasoningTokens === "number")
          input.emitter.state.reasoningTokens = row.usage.reasoningTokens
        if (typeof row.usage.cacheReadTokens === "number")
          input.emitter.state.cacheReadTokens = row.usage.cacheReadTokens
        if (typeof row.usage.cacheWriteTokens === "number")
          input.emitter.state.cacheWriteTokens = row.usage.cacheWriteTokens
        return
      }
      if (row.type === "status" && row.phase === "turn_end" && isRecord(row.reason) && row.reason.kind === "error") {
        state.hadError = true
        const errMsg =
          typeof row.reason.message === "string"
            ? row.reason.message
            : typeof row.reason.error === "string"
              ? row.reason.error
              : ""
        if (errMsg && !input.emitter.state.hasText) {
          input.emitter.pushText(`deepseek harness 执行出错：${errMsg}`)
        }
        return
      }
      if (row.type === "final" && typeof row.text === "string" && row.text && !input.emitter.state.hasText) {
        input.emitter.pushText(row.text)
        return
      }
      if (row.type === "error" && typeof row.message === "string" && row.message) {
        state.hadError = true
        if (!input.emitter.state.hasText) {
          input.emitter.pushText(`deepseek harness 执行出错：${row.message}`)
        }
      }
    }

    const onAbort = () => {
      killLocalChildProcess(child)
    }
    input.signal.addEventListener("abort", onAbort, { once: true })

    child.stdout.on("data", (chunk: Buffer) => {
      state.stdoutBuffer += chunk.toString("utf8")
      const lines = state.stdoutBuffer.split(/\r?\n/)
      state.stdoutBuffer = lines.pop() ?? ""
      lines.forEach(handleLine)
    })

    child.stderr.on("data", (chunk: Buffer) => {
      state.stderrText += chunk.toString("utf8")
    })

    child.on("error", (err) => {
      input.signal.removeEventListener("abort", onAbort)
      cleanupPatch()
      notifyDafeiyuCompanion(input.home, {
        state: "ERROR",
        phase: "error",
        stage: "出错了呜呜",
        message: err.message,
        detail: `Pigu · ${modelLabel}`,
      })
      reject(err)
    })

    child.on("close", (code) => {
      input.signal.removeEventListener("abort", onAbort)
      if (state.stdoutBuffer.trim()) handleLine(state.stdoutBuffer)
      cleanupPatch()

      if (!input.emitter.state.hasText && code !== 0 && !input.signal.aborted) {
        const detail = state.stderrText.trim() || `deepseek harness 进程退出码 ${code ?? "unknown"}`
        input.emitter.pushText(`deepseek harness 执行出错：${detail}`)
        state.hadError = true
      }

      notifyDafeiyuCompanion(
        input.home,
        state.hadError
          ? {
              state: "ERROR",
              phase: "turn-end",
              stage: "出错了呜呜",
              message: "呜…刚、刚才不小心搞砸了！",
              detail: `Pigu · ${modelLabel}`,
            }
          : {
              state: "SUCCESS",
              phase: "turn-end",
              stage: "搞定收工",
              message: "哼，才不是特意为你做完的！",
              detail: `Pigu · ${modelLabel}`,
            },
      )

      resolve({ sessionId: state.detectedSessionId, hadError: state.hadError })
    })
  })
}

function stringifyToolOutputForSummary(output: unknown): string {
  if (typeof output === "string") return output.slice(0, 600)
  if (!isRecord(output)) return ""
  if (typeof output.value === "string") return output.value.slice(0, 600)
  if (Array.isArray(output.value)) {
    return output.value
      .flatMap((item) => (isRecord(item) && typeof item.text === "string" ? [item.text] : []))
      .join("\n")
      .slice(0, 600)
  }
  return ""
}

export function buildStatelessNonPrimaryPrompt(
  prompt: LanguageModelV3Prompt,
  kind: string,
  engine?: LocalEngine,
): string {
  const lastUserIdx = prompt.findLastIndex((msg) => msg.role === "user")
  if (lastUserIdx < 0) return ""

  const finalInstruction = extractMessageText(prompt[lastUserIdx]!)
  const systemNotes =
    kind === "compaction"
      ? ""
      : prompt
          .filter((msg) => msg.role === "system")
          .map((msg) => msg.content.trim())
          .filter(Boolean)
          .join("\n\n")

  const priorBlocks = prompt.slice(0, lastUserIdx).flatMap((msg) => {
    if (msg.role === "system") return []
    if (msg.role === "user") {
      const text = extractMessageText(msg)
      return text ? [`[User]:\n${text}`] : []
    }
    if (msg.role === "assistant") {
      const parts = msg.content.flatMap((part) => {
        if (part.type === "text" && part.text.trim()) return [part.text.trim()]
        if (part.type === "tool-call") return [`[Tool call: ${part.toolName}]`]
        return []
      })
      return parts.length > 0 ? [`[Assistant]:\n${parts.join("\n")}`] : []
    }
    if (msg.role === "tool") {
      const results = msg.content.flatMap((part) => {
        if (part.type !== "tool-result") return []
        const summary = stringifyToolOutputForSummary(part.output).trim()
        return summary ? [`[Tool result (${part.toolName})]: ${summary}`] : [`[Tool result (${part.toolName})]`]
      })
      return results.length > 0 ? [results.join("\n")] : []
    }
    return []
  })

  const stdinCapable = engine === "agy" || engine === "claude" || engine === "codex"
  const maxTranscriptBytes = stdinCapable ? 360_000 : Math.max(8_192, CLI_ARGV_FALLBACK_MAX_BYTES - 12_000)
  const rawTranscript = priorBlocks.join("\n\n")
  const boundedTranscript = clampPromptToUtf8Bytes(rawTranscript, maxTranscriptBytes)

  const assembled = [
    ...(systemNotes ? [systemNotes] : []),
    ...(boundedTranscript
      ? ["<conversation_to_summarize>", boundedTranscript, "</conversation_to_summarize>"]
      : []),
    finalInstruction,
  ]
    .filter(Boolean)
    .join("\n\n")

  return stdinCapable ? assembled : clampPromptToUtf8Bytes(assembled, CLI_ARGV_FALLBACK_MAX_BYTES)
}

function cleanupEphemeralCliSession(home: string, engine: LocalEngine, sessionId: string | undefined) {
  if (!sessionId) return
  Option.liftThrowable(() => {
    if (engine === "agy") {
      const cliBase = path.join(home, ".gemini", "antigravity-cli")
      const brainDir = path.join(cliBase, "brain", sessionId)
      const convPb = path.join(cliBase, "conversations", `${sessionId}.pb`)
      if (fs.existsSync(brainDir)) fs.rmSync(brainDir, { recursive: true, force: true })
      if (fs.existsSync(convPb)) fs.rmSync(convPb, { force: true })
      const summaryDb = path.join(cliBase, "conversation_summaries.db")
      if (fs.existsSync(summaryDb)) {
        const db = new Database(summaryDb)
        db.prepare("DELETE FROM conversation_summaries WHERE conversation_id = ?").run(sessionId)
        db.close()
      }
      return
    }
    if (engine === "codex") {
      const codexRoot = process.env.CODEX_HOME ? path.resolve(process.env.CODEX_HOME) : path.join(home, ".codex")
      const file = findCodexSessionFile(home, sessionId)
      if (file && fs.existsSync(file)) fs.rmSync(file, { force: true })
      if (fs.existsSync(codexRoot)) {
        const sqliteFiles = fs.readdirSync(codexRoot).filter((name) => /^state_\d+\.sqlite$/i.test(name))
        for (const sqliteName of sqliteFiles) {
          const db = new Database(path.join(codexRoot, sqliteName))
          db.prepare("DELETE FROM threads WHERE id = ?").run(sessionId)
          db.close()
        }
      }
      return
    }
    if (engine === "deepseek-harness") {
      const dshRoot = resolveDshRoot(home)
      const projCacheFile = path.join(dshRoot, "storages", "session_projcache", "sessions", `${sessionId}.json`)
      if (fs.existsSync(projCacheFile)) fs.rmSync(projCacheFile, { force: true })
      const sessionsDir = path.join(dshRoot, "sessions")
      if (fs.existsSync(sessionsDir)) {
        const sessionDirs = fs
          .readdirSync(sessionsDir, { withFileTypes: true })
          .filter((entry) => entry.isDirectory())
          .map((entry) => path.join(sessionsDir, entry.name, sessionId))
          .filter((dir) => fs.existsSync(dir))
        for (const dir of sessionDirs) {
          fs.rmSync(dir, { recursive: true, force: true })
        }
      }
      return
    }
    const file = findEngineSessionFile(home, engine, sessionId)
    if (file && fs.existsSync(file) && !file.endsWith("opencode.db")) {
      fs.rmSync(file, { force: true })
    }
  })()
}

async function dispatchLocalEngineRun(input: {
  readonly currentEngine: LocalEngine
  readonly binary: string
  readonly cwd: string
  readonly home: string
  readonly prompt: string
  readonly codexReviewArg?: string
  readonly cliAttachmentFlags: ReadonlyArray<string>
  readonly readOnly?: boolean
  readonly sessionId?: string
  readonly filePath?: string
  readonly canResume: boolean
  readonly subModel?: string
  readonly variant?: string
  readonly mcpLease?: BridgeLease
  readonly onSessionId?: (sessionId: string) => void
  readonly signal: AbortSignal
  readonly emitter: ReturnType<typeof createStreamEmitter>
}): Promise<{ sessionId?: string; hadError?: boolean }> {
  if (input.currentEngine === "claude" || input.currentEngine === "agy" || input.currentEngine === "cursor") {
    return runStreamJsonProcess({
      engineLabel: input.currentEngine,
      mode: input.currentEngine,
      binary: input.binary,
      cwd: input.cwd,
      home: input.home,
      prompt: input.prompt,
      extraFlags: input.cliAttachmentFlags,
      sessionId: input.sessionId,
      resume: input.canResume,
      subModel: input.subModel,
      variant: input.variant,
      mcpLease: input.mcpLease,
      onSessionId: input.onSessionId,
      signal: input.signal,
      emitter: input.emitter,
    })
  }

  if (input.currentEngine === "codex") {
    return runCodexProcess({
      binary: input.binary,
      cwd: input.cwd,
      home: input.home,
      prompt: input.prompt,
      ...(input.codexReviewArg !== undefined ? { reviewArg: input.codexReviewArg } : {}),
      imageFlags: input.cliAttachmentFlags,
      readOnly: input.readOnly,
      sessionId: input.sessionId,
      resume: input.canResume,
      subModel: input.subModel,
      variant: input.variant,
      mcpLease: input.mcpLease,
      onSessionId: input.onSessionId,
      signal: input.signal,
      emitter: input.emitter,
    })
  }

  const safeArgPrompt = clampPromptToUtf8Bytes(input.prompt, CLI_ARGV_FALLBACK_MAX_BYTES)

  if (input.currentEngine === "pi") {
    const piArgs = [
      "-p",
      ...(input.subModel ? ["--model", input.subModel] : []),
      ...(input.variant ? ["--thinking", input.variant] : []),
      ...(input.canResume && input.filePath ? ["--session", input.filePath] : []),
      safeArgPrompt,
    ]

    return runPlainCliProcess({
      engineLabel: "pi",
      binary: input.binary,
      args: piArgs,
      cwd: input.cwd,
      home: input.home,
      sessionId: input.sessionId,
      signal: input.signal,
      emitter: input.emitter,
    })
  }

  if (input.currentEngine === "opencode") {
    const opencodeSubModel =
      input.subModel && input.subModel.includes("/")
        ? input.subModel
        : discoverOpencodeConfigModels(input.home).defaultModel
    const modelArg = opencodeSubModel
      ? input.variant && input.variant !== "default"
        ? `${opencodeSubModel}#${input.variant}`
        : opencodeSubModel
      : undefined
    const opencodeArgs = [
      "run",
      "--format",
      "json",
      "--auto",
      ...(modelArg ? ["-m", modelArg] : []),
      ...(input.canResume && input.sessionId ? ["--session", input.sessionId] : []),
      ...input.cliAttachmentFlags,
      safeArgPrompt,
    ]

    return runOpencodeProcess({
      binary: input.binary,
      args: opencodeArgs,
      cwd: input.cwd,
      home: input.home,
      sessionId: input.sessionId,
      mcpLease: input.mcpLease,
      onSessionId: input.onSessionId,
      signal: input.signal,
      emitter: input.emitter,
    })
  }

  if (input.currentEngine === "grok") {
    return runPlainCliProcess({
      engineLabel: "grok",
      binary: input.binary,
      args: [...(input.subModel ? ["-m", input.subModel] : []), "-p", safeArgPrompt],
      cwd: input.cwd,
      home: input.home,
      sessionId: input.sessionId,
      signal: input.signal,
      emitter: input.emitter,
    })
  }

  if (input.currentEngine === "deepseek-harness") {
    return runDshProcess({
      binary: input.binary,
      cwd: input.cwd,
      home: input.home,
      prompt: safeArgPrompt,
      sessionId: input.sessionId,
      resume: input.canResume,
      noSessionPersistence: input.cliAttachmentFlags.includes("--no-session-persistence"),
      subModel: input.subModel,
      mcpLease: input.mcpLease,
      onSessionId: input.onSessionId,
      signal: input.signal,
      emitter: input.emitter,
    })
  }

  return runPlainCliProcess({
    engineLabel: "workbuddy",
    binary: input.binary,
    args: [...(input.subModel ? ["--model", input.subModel] : []), "-p", safeArgPrompt],
    cwd: input.cwd,
    home: input.home,
    sessionId: input.sessionId,
    signal: input.signal,
    emitter: input.emitter,
  })
}

function getEngineRecord(
  saved: SessionCliState,
  engine: LocalEngine,
  initialSource: LocalEngine | undefined,
  parsedMetadata: typeof SessionMetadataSchema.Type | undefined,
  home: string,
) {
  const fromMap = saved.engines?.[engine]
  const legacySessionId =
    engine === "claude" ? saved.claudeSessionId : engine === "codex" ? saved.codexSessionId : undefined
  const legacyFilePath =
    engine === "claude" ? saved.claudeFilePath : engine === "codex" ? saved.codexFilePath : undefined

  const sessionId =
    fromMap?.sessionId ??
    legacySessionId ??
    (initialSource === engine ? parsedMetadata?.externalID : undefined)

  const rawFilePath =
    fromMap?.filePath ??
    legacyFilePath ??
    (initialSource === engine
      ? parsedMetadata?.filePath ?? findEngineSessionFile(home, engine, sessionId)
      : findEngineSessionFile(home, engine, sessionId))

  const filePath =
    engine === "deepseek-harness" && sessionId && (!rawFilePath || rawFilePath.endsWith(".json"))
      ? (findDshSessionFile(home, sessionId) ?? rawFilePath)
      : rawFilePath

  return { sessionId, filePath }
}

export class LocalLanguageModel implements LanguageModelV3 {
  readonly specificationVersion = "v3"
  readonly provider = LOCAL_PROVIDER_ID
  readonly supportedUrls = {}

  constructor(
    readonly modelId: string,
    readonly getSessionState: (sessionID: string) => Promise<SessionCliState>,
    readonly setSessionState: (sessionID: string, state: SessionCliState) => Promise<void>,
    readonly defaultDirectory: string,
    readonly mcpBridge?: BridgeServer,
  ) {}

  async doGenerate(_options: LanguageModelV3CallOptions): Promise<never> {
    throw new Error("Local models only support streaming")
  }

  async doStream(options: LanguageModelV3CallOptions): Promise<LanguageModelV3StreamResult> {
    const abort = new AbortController()
    const signal = options.abortSignal ? AbortSignal.any([abort.signal, options.abortSignal]) : abort.signal
    const headers = options.headers ?? {}
    const kind = headers[HEADER_REQUEST_KIND] ?? "primary"
    const sessionID = headers[HEADER_SESSION_ID] ?? ""
    const rawCwd = headers[HEADER_SESSION_CWD] || this.defaultDirectory
    const cwd = rawCwd && fs.existsSync(rawCwd) ? rawCwd : os.homedir()
    const variant = headers[HEADER_MODEL_VARIANT]
    const rawMetadata = headers[HEADER_SESSION_METADATA]
    const parsedMetadata = rawMetadata ? Option.getOrUndefined(decodeSessionMetadata(rawMetadata)) : undefined
    const collaborationMode = Subagent.isCollaborationMode(headers[HEADER_COLLABORATION_MODE])
      ? headers[HEADER_COLLABORATION_MODE]
      : undefined
    const isSubagentChild = Boolean(headers[HEADER_SUBAGENT_PARENT_ID])
    const isReadOnlySubagent = headers[HEADER_SUBAGENT_READONLY] === "1"
    const subagentSystem = (() => {
      const encoded = headers[HEADER_SUBAGENT_SYSTEM]

      if (!encoded) return ""

      return Option.getOrElse(
        Option.liftThrowable(() => Buffer.from(encoded, "base64").toString("utf8").trim())(),
        () => "",
      )
    })()
    const swarmSystem = (() => {
      const encoded = headers[HEADER_SWARM_SYSTEM]

      if (!encoded) return ""

      return Option.getOrElse(
        Option.liftThrowable(() => Buffer.from(encoded, "base64").toString("utf8").trim())(),
        () => "",
      )
    })()
    const isSwarmSession = collaborationMode === "swarm" || Boolean(swarmSystem)

    const stream = new ReadableStream<LanguageModelV3StreamPart>({
      start: (controller) => {
        controller.enqueue({ type: "stream-start", warnings: [] })
        const emitter = createStreamEmitter(controller, this.modelId, sessionID)

        const execute = async () => {
          const home = process.env.OPENCODE_TEST_HOME || os.homedir()
          const attachmentsDir =
            kind === "primary"
              ? path.join(home, ".cache", "pigu", "attachments", sanitizeFileComponent(sessionID || "transient"))
              : undefined
          const { priorTurns, userText, attachments, trailingUserCount } = extractPromptTurns(
            options.prompt,
            attachmentsDir,
          )

          if (kind === "title") {
            emitter.pushText(extractLocalTitleText(userText))
            emitter.finish()
            controller.close()

            return
          }

          if (kind !== "primary") {
            const currentEngine = normalizeEngine(this.modelId)
            const subModel = extractSubModel(this.modelId)
            const binary = resolveEngineBinary(currentEngine)
            const statelessPrompt = buildStatelessNonPrimaryPrompt(options.prompt, kind, currentEngine)

            if (!binary || !statelessPrompt) {
              emitter.pushText(userText.slice(0, 200))
              emitter.finish()
              controller.close()

              return
            }

            const statelessDir = path.join(os.tmpdir(), "pigu-local-stateless")
            fs.mkdirSync(statelessDir, { recursive: true })
            const statelessFlags =
              currentEngine === "agy"
                ? ["--disable-slash-commands"]
                : currentEngine === "codex"
                  ? ["--ephemeral"]
                  : currentEngine === "claude" || currentEngine === "deepseek-harness"
                    ? ["--no-session-persistence"]
                    : []
            const statelessVariant =
              kind !== "compaction"
                ? variant
                : currentEngine !== "agy"
                  ? "low"
                  : !subModel || discoverAgyModels(home).some((spec) => spec.id === subModel && spec.efforts.includes("low"))
                    ? "low"
                    : undefined

            const ephemeralResult = await dispatchLocalEngineRun({
              currentEngine,
              binary,
              cwd: statelessDir,
              home,
              prompt: statelessPrompt,
              cliAttachmentFlags: statelessFlags,
              canResume: false,
              subModel,
              variant: statelessVariant,
              signal,
              emitter,
            })

            cleanupEphemeralCliSession(home, currentEngine, ephemeralResult.sessionId)
            emitter.finish()
            controller.close()

            return
          }

          const currentEngine = normalizeEngine(this.modelId)
          const subModel = extractSubModel(this.modelId)
          const binary = resolveEngineBinary(currentEngine)

          if (!binary) {
            emitter.pushText(
              `未在本机检测到 \`${currentEngine}\` 本地客户端或 CLI。请先安装对应工具或在「设置 -> 拓展 -> 插件」中检查配置。`,
            )
            emitter.finish()
            controller.close()

            return
          }

          const saved = sessionID ? await this.getSessionState(sessionID) : {}
          const initialExternalSource: LocalEngine | undefined =
            saved.lastEngine === undefined &&
            (parsedMetadata?.source === "claude" ||
              parsedMetadata?.source === "codex" ||
              parsedMetadata?.source === "agy" ||
              parsedMetadata?.source === "pi" ||
              parsedMetadata?.source === "opencode" ||
              parsedMetadata?.source === "cursor" ||
              parsedMetadata?.source === "grok" ||
              parsedMetadata?.source === "deepseek-harness" ||
              parsedMetadata?.source === "workbuddy")
              ? parsedMetadata.source
              : undefined

          const effectiveLastEngine = saved.lastEngine ?? initialExternalSource
          const currentRecord = getEngineRecord(saved, currentEngine, initialExternalSource, parsedMetadata, home)

          const currentCheckpointHead =
            priorTurns[0]?.text.includes("<conversation-checkpoint>") ? priorTurns[0].text.slice(0, 240) : undefined
          const hasCompactionReset =
            saved.lastPromptCount !== undefined &&
            Boolean(currentCheckpointHead) &&
            (priorTurns.length < saved.lastPromptCount || saved.lastCheckpointHead !== currentCheckpointHead)

          const rawCanResume =
            currentEngine === "agy"
              ? Boolean(currentRecord.sessionId && isAgyCliSession(home, currentRecord.sessionId))
              : currentEngine === "deepseek-harness"
                ? Boolean(
                    currentRecord.sessionId &&
                      isDshHeadlessAdoptableSession(home, currentRecord.sessionId, currentRecord.filePath, cwd),
                  )
                : Boolean(currentRecord.sessionId && currentRecord.filePath && fs.existsSync(currentRecord.filePath))

          const wasNativelyCompactedInPlace = saved.nativelyCompactedEngine === currentEngine
          const canResume =
            !isSubagentChild &&
            rawCanResume &&
            (wasNativelyCompactedInPlace || !(hasCompactionReset && !sessionID.startsWith("ses_ext_")))

          const isSameEngineWithoutGap =
            priorTurns.length === 0 ||
            (canResume &&
              effectiveLastEngine === currentEngine &&
              (wasNativelyCompactedInPlace ||
                saved.lastPromptCount === undefined ||
                saved.lastPromptCount === priorTurns.length ||
                (hasCompactionReset && priorTurns.length === 1)))

          const codexReviewMatch =
            currentEngine === "codex" ? /^\/review(?:\s+([\s\S]*))?$/.exec(userText.trim()) : null

          const contextFileToRead = (() => {
            if (isSameEngineWithoutGap || codexReviewMatch !== null) return undefined

            if (priorTurns.length > 0) {
              return writeFallbackContextJsonl(home, sessionID || "temp", priorTurns)
            }

            if (parsedMetadata?.filePath && fs.existsSync(parsedMetadata.filePath)) {
              return parsedMetadata.filePath
            }

            return undefined
          })()

          const inlineContext = (() => {
            if (isSameEngineWithoutGap || codexReviewMatch !== null || priorTurns.length === 0) return ""
            const recent = priorTurns.slice(-12)
            const formatted = recent
              .map((turn) => `[${turn.role === "user" ? "用户" : "助手"}]: ${turn.text}`)
              .join("\n\n")

            return formatted.length > 8000 ? formatted.slice(-8000) : formatted
          })()

          const isDelegatedChild =
            isSubagentChild ||
            parsedMetadata?.piguRemoteSubagent === true ||
            parsedMetadata?.piguRemoteTeamWorker === true ||
            parsedMetadata?.[Swarm.SWARM_ROLE_METADATA_KEY] === "worker"

          const vscodeContextBlock = !isDelegatedChild
            ? await VsCodeBridgeClient.fetchVsCodeState(cwd, { timeoutMs: 400 })
                .then((res) =>
                  res?.active && res.state
                    ? `<vscode_editor_context>\n${VsCodeBridgeClient.formatVsCodeContext(res.state, cwd)}\n</vscode_editor_context>\n\n`
                    : "",
                )
                .catch(() => "")
            : ""

          const promptUserTurn = `${vscodeContextBlock}${buildPromptWithAttachments(userText, attachments)}`
          const rolePrefix =
            isSubagentChild && subagentSystem && priorTurns.length === 0
              ? `<subagent_role_instructions>\n${subagentSystem}\n</subagent_role_instructions>\n\n`
              : isSwarmSession && swarmSystem && !canResume
                ? `${swarmSystem}\n\n`
                : ""
          const finalPrompt = contextFileToRead
            ? [
                ...(rolePrefix ? [rolePrefix.trimEnd(), ""] : []),
                "<conversation_context>",
                `以下是此前由其他模型或会话产生的对话上下文（完整记录位于 ${contextFileToRead}）：`,
                inlineContext,
                "</conversation_context>",
                "",
                promptUserTurn,
              ].join("\n")
            : `${rolePrefix}${promptUserTurn}`

          const subagentExtraFlags = isSubagentChild
            ? [
                ...(currentEngine === "codex" ? ["--ephemeral"] : []),
                ...(currentEngine === "claude" || currentEngine === "deepseek-harness"
                  ? ["--no-session-persistence"]
                  : []),
                ...(currentEngine === "agy" ? ["--disable-slash-commands"] : []),
                ...(currentEngine === "claude" && isReadOnlySubagent
                  ? ["--disallowedTools", "Edit,Write,NotebookEdit"]
                  : []),
              ]
            : []
          const cliAttachmentFlags = [...buildCliAttachmentFlags(currentEngine, attachments), ...subagentExtraFlags]
          const mcpLease =
            this.mcpBridge && codexReviewMatch === null && !isSubagentChild
              ? await this.mcpBridge
                  .acquireLease({
                    sessionID,
                    cwd,
                    home,
                    enableSubagent: collaborationMode === "subagent",
                    enableSwarm: isSwarmSession,
                    enableVsCode: !isDelegatedChild && Boolean(VsCodeBridgeClient.readBridgeConfig()),
                    onToolCall: (toolName) => {
                      emitter.pushReasoning(`\n[Pigu 内置 MCP: ${toolName}]\n`)
                    },
                  })
                  .catch(() => undefined)
              : undefined

          const onSignalRelease = () => mcpLease?.release()
          signal.addEventListener("abort", onSignalRelease, { once: true })

          const prevEngineRecord = saved.engines?.[currentEngine]
          const prevSessionId =
            prevEngineRecord?.sessionId ??
            (currentEngine === "claude"
              ? saved.claudeSessionId
              : currentEngine === "codex"
                ? saved.codexSessionId
                : undefined)
          const prevFilePath =
            prevEngineRecord?.filePath ??
            (currentEngine === "claude"
              ? saved.claudeFilePath
              : currentEngine === "codex"
                ? saved.codexFilePath
                : undefined)

          const buildRetiredList = (activeSessionId: string | undefined) => {
            const existingRetired = saved.retiredChildSessions ?? []
            const shouldRetirePrev =
              Boolean(prevSessionId && activeSessionId && prevSessionId !== activeSessionId) &&
              !existingRetired.some((item) => item.source === currentEngine && item.sessionId === prevSessionId)
            return shouldRetirePrev
              ? [
                  ...existingRetired,
                  {
                    source: currentEngine,
                    sessionId: prevSessionId,
                    ...(prevFilePath ? { filePath: prevFilePath } : {}),
                  },
                ]
              : existingRetired
          }

          let saveChain = Promise.resolve()
          const enqueueSessionState = (nextState: SessionCliState) => {
            if (!sessionID) return saveChain
            saveChain = saveChain
              .then(() => this.setSessionState(sessionID, nextState))
              .catch(() => undefined)
            return saveChain
          }

          const claimDetectedSessionEarly = (detectedId: string) => {
            if (!sessionID || !detectedId || codexReviewMatch !== null || isSubagentChild) return
            const earlyFilePath =
              findEngineSessionFile(home, currentEngine, detectedId) ??
              (detectedId === currentRecord.sessionId ? currentRecord.filePath : undefined)
            const nextRetired = buildRetiredList(detectedId)
            void enqueueSessionState({
              ...saved,
              lastEngine: currentEngine,
              claudeSessionId: currentEngine === "claude" ? detectedId : saved.claudeSessionId,
              claudeFilePath: currentEngine === "claude" ? earlyFilePath : saved.claudeFilePath,
              codexSessionId: currentEngine === "codex" ? detectedId : saved.codexSessionId,
              codexFilePath: currentEngine === "codex" ? earlyFilePath : saved.codexFilePath,
              engines: {
                ...(saved.engines ?? {}),
                [currentEngine]: {
                  sessionId: detectedId,
                  ...(earlyFilePath ? { filePath: earlyFilePath } : {}),
                },
              },
              ...(nextRetired.length > 0 ? { retiredChildSessions: nextRetired } : {}),
            })
          }

          const runResult = await (async () => {
            const firstRun = await dispatchLocalEngineRun({
              currentEngine,
              binary,
              cwd,
              home,
              prompt: finalPrompt,
              ...(codexReviewMatch !== null ? { codexReviewArg: codexReviewMatch[1]?.trim() ?? "" } : {}),
              cliAttachmentFlags,
              readOnly: isSubagentChild && isReadOnlySubagent,
              sessionId: canResume ? currentRecord.sessionId : undefined,
              filePath: canResume ? currentRecord.filePath : undefined,
              canResume,
              subModel,
              variant,
              mcpLease,
              onSessionId: claimDetectedSessionEarly,
              signal,
              emitter,
            })

            const supportsAutoContinue =
              currentEngine === "agy" || currentEngine === "claude" || currentEngine === "codex"
            if (
              !supportsAutoContinue ||
              codexReviewMatch !== null ||
              firstRun.hadError ||
              signal.aborted ||
              !emitter.state.hasReasoning ||
              emitter.state.hasText
            ) {
              return firstRun
            }

            const candidateId = firstRun.sessionId ?? (canResume ? currentRecord.sessionId : undefined)
            const candidateFilePath =
              findEngineSessionFile(home, currentEngine, candidateId) ??
              (canResume ? currentRecord.filePath : undefined)
            const canContinueInPlace =
              currentEngine === "agy"
                ? Boolean(candidateId && isAgyCliSession(home, candidateId))
                : Boolean(candidateId && candidateFilePath && fs.existsSync(candidateFilePath))
            if (!canContinueInPlace || !candidateId) return firstRun

            const continuedRun = await dispatchLocalEngineRun({
              currentEngine,
              binary,
              cwd,
              home,
              prompt:
                "你刚才在执行工具与思考后未输出可见正文便结束了。请直接基于已完成的调查与操作结果，向用户输出完整回复。",
              cliAttachmentFlags: [],
              sessionId: candidateId,
              filePath: candidateFilePath,
              canResume: true,
              subModel,
              variant,
              mcpLease,
              onSessionId: claimDetectedSessionEarly,
              signal,
              emitter,
            })

            return {
              sessionId: continuedRun.sessionId ?? candidateId,
              hadError: continuedRun.hadError,
            }
          })().finally(() => {
            signal.removeEventListener("abort", onSignalRelease)
            mcpLease?.release()
          })

          if (!emitter.state.hasText && emitter.state.hasReasoning && !signal.aborted) {
            emitter.pushText("本地引擎已完成工具执行，但未返回可见正文，可发送「继续」让其汇报结果。")
          }

          const nextSessionId =
            codexReviewMatch !== null
              ? (currentRecord.sessionId ?? runResult.sessionId)
              : (runResult.sessionId ?? (canResume ? currentRecord.sessionId : undefined))
          const nextFilePath =
            findEngineSessionFile(home, currentEngine, nextSessionId) ??
            (canResume ? currentRecord.filePath : undefined)
          if (currentEngine === "codex" && nextFilePath && !emitter.state.hasStepUsage) {
            const lastStepUsage = readCodexLastStepUsageFromFile(nextFilePath)
            if (lastStepUsage) {
              emitter.state.inputTokens = lastStepUsage.inputTokens
              emitter.state.outputTokens = lastStepUsage.outputTokens
              emitter.state.reasoningTokens = lastStepUsage.reasoningTokens
              emitter.state.cacheReadTokens = lastStepUsage.cacheReadTokens
              emitter.state.cacheWriteTokens = lastStepUsage.cacheWriteTokens
              emitter.state.hasStepUsage = true
            }
          }
          const nextSyncedSize =
            nextFilePath && fs.existsSync(nextFilePath)
              ? (fs.statSync(nextFilePath, { throwIfNoEntry: false })?.size ?? undefined)
              : undefined

          if (sessionID && !isSubagentChild) {
            const nextRetired = buildRetiredList(nextSessionId)

            const nextEngines = {
              ...(saved.engines ?? {}),
              [currentEngine]: {
                sessionId: nextSessionId,
                filePath: nextFilePath,
                ...(nextSyncedSize !== undefined ? { syncedFileSize: nextSyncedSize } : {}),
              },
            }

            await enqueueSessionState({
              lastEngine: currentEngine,
              lastPromptCount: priorTurns.length + Math.max(1, trailingUserCount) + 1,
              ...(currentCheckpointHead
                ? { lastCheckpointHead: currentCheckpointHead }
                : saved.lastCheckpointHead
                  ? { lastCheckpointHead: saved.lastCheckpointHead }
                  : {}),
              ...(wasNativelyCompactedInPlace && !currentCheckpointHead
                ? { nativelyCompactedEngine: saved.nativelyCompactedEngine }
                : {}),
              claudeSessionId: currentEngine === "claude" ? nextSessionId : saved.claudeSessionId,
              claudeFilePath: currentEngine === "claude" ? nextFilePath : saved.claudeFilePath,
              codexSessionId: currentEngine === "codex" ? nextSessionId : saved.codexSessionId,
              codexFilePath: currentEngine === "codex" ? nextFilePath : saved.codexFilePath,
              engines: nextEngines,
              ...(nextRetired.length > 0 ? { retiredChildSessions: nextRetired } : {}),
            })
          }

          emitter.finish()
          controller.close()
        }

        void execute().catch((err) => {
          controller.error(err)
        })
      },
      cancel: () => {
        abort.abort()
      },
    })

    return { stream }
  }
}

function localModelEfforts(engine: LocalEngine, subModel?: string): readonly string[] {
  const short = (subModel ?? "").toLowerCase()

  if (short && /-(none|minimal|low|medium|high|xhigh|max|tiered)$/i.test(short)) {
    return []
  }

  if (engine === "claude") {
    if (short && /(haiku-4|3-5|3-7)/i.test(short)) return []
    if (short && /claude-(opus|sonnet)-4-[56]/i.test(short)) return ["low", "medium", "high", "max"]
    return ["low", "medium", "high", "xhigh", "max"]
  }

  if (engine === "codex") {
    return ["low", "medium", "high", "xhigh"]
  }

  if (engine === "pi" || engine === "opencode" || engine === "deepseek-harness") {
    if (!short) return []
    if (/claude-(opus|sonnet|fable|haiku)-5/i.test(short)) return ["low", "medium", "high", "xhigh", "max"]
    if (/claude-(opus|sonnet)-4-[56]/i.test(short)) return ["low", "medium", "high", "max"]
    if (/gpt-[56]/i.test(short)) return ["low", "medium", "high", "xhigh"]
    if (/gemini-(2\.5|[3456789])/i.test(short)) return ["low", "medium", "high"]
    if (/deepseek-(r1|reasoner|v4)/i.test(short) || /glm-5/i.test(short) || /kimi-k3/i.test(short)) {
      return ["low", "high", "max"]
    }
    return []
  }

  return []
}

function resolveLocalModelLimit(
  engine: LocalEngine,
  subModel: string | undefined,
  catalogLimits?: ReadonlyMap<string, ResolvedModelLimit>,
): ResolvedModelLimit {
  if (subModel) return resolveModelLimit(subModel, { catalogLimits })
  if (engine === "codex") return { context: 400_000, input: 272_000, output: 128_000 }
  if (engine === "claude") return { context: 1_000_000, output: 128_000 }
  if (engine === "agy") return { context: 1_048_576, output: 65_536 }
  if (engine === "deepseek-harness") return { context: 1_048_576, output: 393_216 }
  if (engine === "grok") return { context: 500_000, output: 128_000 }
  return { context: 200_000, output: 32_000 }
}

function buildLocalModel(id: Model.ID, name: string, explicitEfforts?: readonly string[]): Model.Info {
  const defaults = Model.Info.default(LOCAL_PROVIDER_ID, id)
  const engine = normalizeEngine(id)
  const subModel = extractSubModel(id)
  const efforts = explicitEfforts ?? localModelEfforts(engine, subModel)
  const variants = efforts.map((effort) => ({
    id: Model.VariantID.make(effort),
    settings: { reasoningEffort: effort },
  }))

  return {
    ...defaults,
    name,
    package: Provider.aisdk(LOCAL_PACKAGE),
    variants,
    capabilities: {
      tools: true,
      input: ["text", "image", "pdf"],
      output: ["text"],
    },
    limit: resolveLocalModelLimit(engine, subModel),
    cost: [],
  }
}

function readJsonRecordSafe(filePath: string): Record<string, unknown> | undefined {
  if (!fs.existsSync(filePath)) return undefined
  const raw = fs.readFileSync(filePath, "utf8")
  const decoded = Option.getOrUndefined(decodeJsonUnknown(raw))
  return isRecord(decoded) ? decoded : undefined
}

type AgyModelSpec = {
  readonly id: string
  readonly efforts: readonly string[]
}

const DEFAULT_AGY_MODELS: readonly AgyModelSpec[] = [
  { id: "gemini-4-carbon", efforts: ["low", "medium", "high"] },
  { id: "gemini-4-argon", efforts: ["low", "medium", "high"] },
  { id: "gemini-4-hydrogen", efforts: ["low", "medium", "high", "xhigh"] },
  { id: "gemini-3.8-flash", efforts: ["low", "medium", "high"] },
  { id: "claude-sonnet-5-5", efforts: ["low", "medium", "high"] },
  { id: "claude-opus-5-5", efforts: ["low", "medium", "high"] },
  { id: "gpt-oss-120b", efforts: [] },
]

const EFFORT_SORT_ORDER = ["low", "medium", "high", "xhigh", "max"] as const

function parseAgyModelsStdout(stdout: string): readonly AgyModelSpec[] {
  const clean = stdout.replace(/\u001b\[[0-9;]*[a-zA-Z]/g, "")
  const lines = clean.split(/[\r\n]+/)
  const byBase = new Map<string, Set<string>>()

  for (const rawLine of lines) {
    const trimmed = rawLine.replace(/^[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏\s]+/, "").trim()
    const match = /^([a-z0-9][a-z0-9._-]*)(?:\t|\s{2,})(.+)$/i.exec(trimmed)
    if (!match) continue
    const rawId = match[1]
    if (rawId.toLowerCase() === "usage:" || rawId.toLowerCase() === "flags:") continue
    const effortMatch = /^(.*?)-(low|medium|high|xhigh|max)$/i.exec(rawId)
    const baseId = effortMatch ? effortMatch[1] : rawId
    const effort = effortMatch ? effortMatch[2].toLowerCase() : undefined
    const set = byBase.get(baseId) ?? new Set<string>()
    if (effort) set.add(effort)
    byBase.set(baseId, set)
  }

  return Array.from(byBase.entries()).map(([id, effortSet]) => {
    const sorted = EFFORT_SORT_ORDER.filter((tier) => effortSet.has(tier))
    return {
      id,
      efforts: sorted.length > 1 ? sorted : [],
    }
  })
}

function discoverAgyModels(home: string): readonly AgyModelSpec[] {
  const cachePath = path.join(home, ".gemini", "antigravity", "pigu-models-cache.json")
  const cached = readJsonRecordSafe(cachePath)
  if (cached && Array.isArray(cached.models)) {
    const parsed = cached.models.flatMap((entry): AgyModelSpec[] => {
      if (!isRecord(entry) || typeof entry.id !== "string" || !entry.id.trim()) return []
      const efforts = Array.isArray(entry.efforts)
        ? entry.efforts.filter((item): item is string => typeof item === "string")
        : []
      return [{ id: entry.id.trim(), efforts }]
    })
    if (parsed.length > 0) return parsed
  }
  return DEFAULT_AGY_MODELS
}

let agyRefreshInFlight = false

const AGY_MODELS_CACHE_TTL_MS = 6 * 60 * 60 * 1000

function refreshAgyModelsCache(home: string, onUpdated: () => void) {
  if (agyRefreshInFlight) return
  const cachePath = path.join(home, ".gemini", "antigravity", "pigu-models-cache.json")
  const cacheStat = fs.statSync(cachePath, { throwIfNoEntry: false })
  if (cacheStat && Date.now() - cacheStat.mtimeMs < AGY_MODELS_CACHE_TTL_MS) return
  const binary = resolveEngineBinary("agy")
  if (!binary) return
  agyRefreshInFlight = true

  childProcess.execFile(
    binary,
    ["models"],
    {
      timeout: 15_000,
      shell: shouldUseWindowsShell(binary),
      windowsHide: true,
      env: { ...process.env, PATH: buildAugmentedPath() },
    },
    (err, stdout) => {
      agyRefreshInFlight = false
      if (err && !stdout) return
      const parsed = parseAgyModelsStdout(stdout)
      if (parsed.length === 0) return
      const nextJson = JSON.stringify({ models: parsed }, null, 2)
      const prevJson = fs.existsSync(cachePath) ? fs.readFileSync(cachePath, "utf8") : ""
      if (nextJson === prevJson) return
      const dir = path.dirname(cachePath)
      if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true })
      fs.writeFileSync(cachePath, nextJson, "utf8")
      onUpdated()
    },
  )
}

function parseTomlQuotedAssignment(line: string, key: string): string | undefined {
  const pattern = new RegExp(`^\\s*${key}\\s*=\\s*(?:"([^"]+)"|'([^']+)')`)
  const match = pattern.exec(line)
  return (match?.[1] ?? match?.[2])?.trim() || undefined
}

function discoverCodexSqliteModels(codexRoot: string): readonly string[] {
  if (!fs.existsSync(codexRoot)) return []
  const sqliteFiles = fs
    .readdirSync(codexRoot)
    .filter((name) => /^state_\d+\.sqlite$/i.test(name))
    .toSorted((a, b) => b.localeCompare(a, undefined, { numeric: true }))
  const latestDb = sqliteFiles[0]
  if (!latestDb) return []
  const dbPath = path.join(codexRoot, latestDb)
  if (!fs.existsSync(dbPath) || fs.statSync(dbPath, { throwIfNoEntry: false })?.size === 0) return []

  const runModelQuery = (db: Database): readonly string[] => {
    const hasThreads = db
      .query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'threads'")
      .get()
    if (!hasThreads) return []
    const columns = db.query<{ name: string }, []>("PRAGMA table_info(threads)").all()
    if (!columns.some((col) => col.name === "model")) return []
    const rows = db
      .query<{ model: string | null }, []>(
        "SELECT model FROM threads WHERE model IS NOT NULL AND trim(model) != '' ORDER BY updated_at DESC LIMIT 80",
      )
      .all()
    return [...new Set(rows.map((row) => row.model?.trim() ?? "").filter((val) => val.length > 0))]
  }

  const direct = Option.liftThrowable(() => {
    const db = new Database(dbPath, { readonly: true })
    const out = runModelQuery(db)
    db.close()
    return out
  })()
  if (Option.isSome(direct)) return direct.value

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-codex-sqlite-"))
  const tmpDbPath = path.join(tmpDir, latestDb)
  const copied = Option.liftThrowable(() => {
    fs.copyFileSync(dbPath, tmpDbPath)
    fs.chmodSync(tmpDbPath, 0o600)
    for (const suffix of ["-wal", "-shm"]) {
      const sidecar = `${dbPath}${suffix}`
      if (fs.existsSync(sidecar)) {
        const dst = `${tmpDbPath}${suffix}`
        fs.copyFileSync(sidecar, dst)
        fs.chmodSync(dst, 0o600)
      }
    }
    const db = new Database(tmpDbPath)
    const out = runModelQuery(db)
    db.close()
    return out
  })()
  Option.liftThrowable(() => fs.rmSync(tmpDir, { recursive: true, force: true }))()
  return Option.getOrElse(copied, (): readonly string[] => [])
}

function discoverCodexRecentRolloutModels(codexRoot: string): readonly string[] {
  const sessionsRoot = path.join(codexRoot, "sessions")
  if (!fs.existsSync(sessionsRoot)) return []
  const years = fs
    .readdirSync(sessionsRoot, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .toSorted((a, b) => b.name.localeCompare(a.name))
    .slice(0, 2)
  const dayDirs = years.flatMap((year) => {
    const yearDir = path.join(sessionsRoot, year.name)
    return fs
      .readdirSync(yearDir, { withFileTypes: true })
      .filter((entry) => entry.isDirectory())
      .toSorted((a, b) => b.name.localeCompare(a.name))
      .slice(0, 3)
      .flatMap((month) => {
        const monthDir = path.join(yearDir, month.name)
        return fs
          .readdirSync(monthDir, { withFileTypes: true })
          .filter((entry) => entry.isDirectory())
          .toSorted((a, b) => b.name.localeCompare(a.name))
          .slice(0, 4)
          .map((day) => path.join(monthDir, day.name))
      })
  })
  const recentFiles = dayDirs
    .flatMap((dayDir) =>
      fs
        .readdirSync(dayDir)
        .filter((file) => file.endsWith(".jsonl"))
        .map((file) => path.join(dayDir, file)),
    )
    .toSorted(
      (a, b) =>
        (fs.statSync(b, { throwIfNoEntry: false })?.mtimeMs ?? 0) -
        (fs.statSync(a, { throwIfNoEntry: false })?.mtimeMs ?? 0),
    )
    .slice(0, 8)

  const found: string[] = []
  for (const filePath of recentFiles) {
    const size = fs.statSync(filePath, { throwIfNoEntry: false })?.size ?? 0
    if (size <= 0 || size > 4 * 1024 * 1024) continue
    const lines = fs.readFileSync(filePath, "utf8").split(/\r?\n/).slice(0, 40)
    for (const line of lines) {
      if (!line.includes('"model"')) continue
      const decoded = Option.getOrUndefined(decodeJsonUnknown(line))
      if (!isRecord(decoded) || !isRecord(decoded.payload)) continue
      const directModel = typeof decoded.payload.model === "string" ? decoded.payload.model.trim() : ""
      if (directModel) {
        found.push(directModel)
        break
      }
      const collab = isRecord(decoded.payload.collaboration_mode) ? decoded.payload.collaboration_mode : undefined
      const settings = collab && isRecord(collab.settings) ? collab.settings : undefined
      const settingsModel = typeof settings?.model === "string" ? settings.model.trim() : ""
      if (settingsModel) {
        found.push(settingsModel)
        break
      }
    }
  }
  return [...new Set(found)]
}

function discoverCodexRelayModels(home: string, rawBaseUrl: string | undefined): readonly string[] {
  if (!rawBaseUrl) return []
  const relayOrigin = URL.parse(rawBaseUrl.trim())?.origin
  if (!relayOrigin) return []
  const cfg = readOpencodeConfigRecord(home)
  if (!cfg) return []
  const providers = isRecord(cfg.provider) ? cfg.provider : isRecord(cfg.providers) ? cfg.providers : {}
  return Object.values(providers).flatMap((providerVal) => {
    if (!isRecord(providerVal) || !isRecord(providerVal.models)) return []
    const opts = isRecord(providerVal.options)
      ? providerVal.options
      : isRecord(providerVal.settings)
        ? providerVal.settings
        : undefined
    const baseUrl = typeof opts?.baseURL === "string" ? opts.baseURL.trim() : ""
    if (!baseUrl || URL.parse(baseUrl)?.origin !== relayOrigin) return []
    return Object.keys(providerVal.models).filter(
      (id) => /^(gpt-|codex-|o[134](?:-|$))/i.test(id) && isChatTextModelId(id),
    )
  })
}

function discoverCodexConfigModels(home: string): { defaultModel?: string; models: readonly string[] } {
  const codexRoot = process.env.CODEX_HOME ? path.resolve(process.env.CODEX_HOME) : path.join(home, ".codex")
  if (!fs.existsSync(codexRoot)) return { models: [] }

  const configPath = path.join(codexRoot, "config.toml")
  const configParsed = (() => {
    if (!fs.existsSync(configPath)) {
      return {
        topModel: undefined as string | undefined,
        activeProfileModel: undefined as string | undefined,
        activeProviderBaseUrl: undefined as string | undefined,
        profileModels: [] as string[],
        nuxModels: [] as string[],
      }
    }
    const text = fs.readFileSync(configPath, "utf8")
    const lines = text.split(/\r?\n/)
    const firstSectionIdx = lines.findIndex((line) => /^\s*\[/.test(line))
    const topLines = firstSectionIdx >= 0 ? lines.slice(0, firstSectionIdx) : lines
    const topModel = topLines
      .map((line) => parseTomlQuotedAssignment(line, "model"))
      .find((val): val is string => Boolean(val))
    const activeProfile = topLines
      .map((line) => parseTomlQuotedAssignment(line, "profile"))
      .find((val): val is string => Boolean(val))
    const activeModelProvider = topLines
      .map((line) => parseTomlQuotedAssignment(line, "model_provider"))
      .find((val): val is string => Boolean(val))

    const profileMap = new Map<string, string>()
    const providerBaseUrls = new Map<string, string>()
    const nuxModels: string[] = []
    let currentSection = ""

    for (const line of lines) {
      const sectionMatch = /^\s*\[([^\]]+)\]\s*$/.exec(line)
      if (sectionMatch?.[1]) {
        currentSection = sectionMatch[1].trim()
        continue
      }
      const profMatch = /^profiles\.(.+)$/.exec(currentSection)
      if (profMatch?.[1]) {
        const profName = profMatch[1].replace(/^["']|["']$/g, "").trim()
        const modelVal = parseTomlQuotedAssignment(line, "model")
        if (profName && modelVal) profileMap.set(profName, modelVal)
      }
      const provMatch = /^model_providers\.(.+)$/.exec(currentSection)
      if (provMatch?.[1]) {
        const provName = provMatch[1].replace(/^["']|["']$/g, "").trim()
        const baseVal = parseTomlQuotedAssignment(line, "base_url")
        if (provName && baseVal) providerBaseUrls.set(provName, baseVal)
      }
      if (currentSection === "tui.model_availability_nux") {
        const nuxKey = /^\s*(?:"([^"]+)"|'([^']+)')\s*=\s*\d+/.exec(line)
        const modelKey = (nuxKey?.[1] ?? nuxKey?.[2])?.trim()
        if (modelKey) nuxModels.push(modelKey)
      }
      if (currentSection === "notice.model_migrations") {
        const migMatch = /^\s*(?:"([^"]+)"|'([^']+)')\s*=\s*(?:"([^"]+)"|'([^']+)')/.exec(line)
        const targetModel = (migMatch?.[3] ?? migMatch?.[4])?.trim()
        if (targetModel) nuxModels.push(targetModel)
      }
    }

    return {
      topModel,
      activeProfileModel: activeProfile ? profileMap.get(activeProfile) : undefined,
      activeProviderBaseUrl: activeModelProvider ? providerBaseUrls.get(activeModelProvider) : undefined,
      profileModels: [...profileMap.values()],
      nuxModels,
    }
  })()

  const relayModels = discoverCodexRelayModels(home, configParsed.activeProviderBaseUrl)

  const sqliteModels = discoverCodexSqliteModels(codexRoot)
  const rolloutModels = sqliteModels.length > 0 ? [] : discoverCodexRecentRolloutModels(codexRoot)

  const globalState = readJsonRecordSafe(path.join(codexRoot, ".codex-global-state.json"))
  const atoms =
    globalState && isRecord(globalState["electron-persisted-atom-state"])
      ? globalState["electron-persisted-atom-state"]
      : undefined
  const atomSelectedModel =
    (typeof atoms?.["selected-model"] === "string" && atoms["selected-model"].trim()) ||
    (typeof atoms?.model === "string" && atoms.model.trim()) ||
    undefined
  const seenUpgradeModels = Array.isArray(atoms?.["seen-model-upgrade-list"])
    ? atoms["seen-model-upgrade-list"].filter(
        (item): item is string => typeof item === "string" && item.trim().length > 0,
      )
    : []

  const modelsCache = readJsonRecordSafe(path.join(codexRoot, "models_cache.json"))
  const cacheModels =
    modelsCache && Array.isArray(modelsCache.models)
      ? modelsCache.models
          .flatMap((entry): string[] => {
            if (!isRecord(entry)) return []
            const slug =
              typeof entry.slug === "string"
                ? entry.slug.trim()
                : typeof entry.id === "string"
                  ? entry.id.trim()
                  : ""
            return slug ? [slug] : []
          })
          .slice(0, 20)
      : []

  const defaultModel =
    configParsed.topModel ??
    configParsed.activeProfileModel ??
    atomSelectedModel ??
    relayModels[0] ??
    sqliteModels[0] ??
    rolloutModels[0]

  const models = [
    ...new Set([
      ...(defaultModel ? [defaultModel] : []),
      ...(configParsed.topModel ? [configParsed.topModel] : []),
      ...(configParsed.activeProfileModel ? [configParsed.activeProfileModel] : []),
      ...relayModels,
      ...sqliteModels,
      ...rolloutModels,
      ...configParsed.profileModels,
      ...configParsed.nuxModels,
      ...cacheModels,
      ...seenUpgradeModels,
    ]),
  ]

  return {
    defaultModel,
    models,
  }
}

function normalizeClaudeModelId(raw: string): string {
  return raw.trim().replace(/-\d{8}$/, "")
}

function isValidDiscoveredModelId(raw: string): boolean {
  const trimmed = raw.trim()
  return Boolean(trimmed && trimmed !== "<synthetic>" && !trimmed.startsWith("<") && trimmed.length <= 120)
}

function discoverClaudeRecentSessionModels(claudeRoot: string): readonly string[] {
  const projectsRoot = path.join(claudeRoot, "projects")
  if (!fs.existsSync(projectsRoot)) return []
  const projectDirs = fs
    .readdirSync(projectsRoot, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => path.join(projectsRoot, entry.name))
  const recentFiles = projectDirs
    .flatMap((dir) =>
      fs
        .readdirSync(dir)
        .filter((file) => file.endsWith(".jsonl") && !file.startsWith("agent-"))
        .map((file) => path.join(dir, file)),
    )
    .toSorted(
      (a, b) =>
        (fs.statSync(b, { throwIfNoEntry: false })?.mtimeMs ?? 0) -
        (fs.statSync(a, { throwIfNoEntry: false })?.mtimeMs ?? 0),
    )
    .slice(0, 10)

  const found: string[] = []
  for (const filePath of recentFiles) {
    const size = fs.statSync(filePath, { throwIfNoEntry: false })?.size ?? 0
    if (size <= 0 || size > 4 * 1024 * 1024) continue
    const lines = fs.readFileSync(filePath, "utf8").split(/\r?\n/).toReversed()
    for (const line of lines) {
      if (!line.includes('"model"')) continue
      const decoded = Option.getOrUndefined(decodeJsonUnknown(line))
      if (!isRecord(decoded) || !isRecord(decoded.message)) continue
      const rawModel = typeof decoded.message.model === "string" ? normalizeClaudeModelId(decoded.message.model) : ""
      if (isValidDiscoveredModelId(rawModel)) {
        found.push(rawModel)
        break
      }
    }
  }
  return [...new Set(found)]
}

function discoverClaudeRelayModels(home: string, rawBaseUrl: string | undefined): readonly string[] {
  if (!rawBaseUrl) return []
  const relayOrigin = URL.parse(rawBaseUrl.trim())?.origin
  if (!relayOrigin) return []
  const cfg = readOpencodeConfigRecord(home)
  if (!cfg) return []
  const providers = isRecord(cfg.provider) ? cfg.provider : isRecord(cfg.providers) ? cfg.providers : {}
  return Object.values(providers).flatMap((providerVal) => {
    if (!isRecord(providerVal) || !isRecord(providerVal.models)) return []
    const opts = isRecord(providerVal.options)
      ? providerVal.options
      : isRecord(providerVal.settings)
        ? providerVal.settings
        : undefined
    const baseUrl = typeof opts?.baseURL === "string" ? opts.baseURL.trim() : ""
    if (!baseUrl || URL.parse(baseUrl)?.origin !== relayOrigin) return []
    return Object.keys(providerVal.models).filter((id) => id.startsWith("claude-") && isValidDiscoveredModelId(id))
  })
}

function discoverClaudeConfigModels(home: string): { defaultModel?: string; models: readonly string[] } {
  const claudeRoot = process.env.CLAUDE_CONFIG_DIR
    ? path.resolve(process.env.CLAUDE_CONFIG_DIR)
    : path.join(home, ".claude")

  const localSettings = readJsonRecordSafe(path.join(claudeRoot, "settings.local.json"))
  const settings = readJsonRecordSafe(path.join(claudeRoot, "settings.json"))
  const localEnv = localSettings && isRecord(localSettings.env) ? localSettings.env : undefined
  const env = settings && isRecord(settings.env) ? settings.env : undefined

  const rawDefaultModel =
    (typeof localSettings?.model === "string" && localSettings.model.trim()) ||
    (typeof localEnv?.ANTHROPIC_MODEL === "string" && localEnv.ANTHROPIC_MODEL.trim()) ||
    (typeof settings?.model === "string" && settings.model.trim()) ||
    (typeof env?.ANTHROPIC_MODEL === "string" && env.ANTHROPIC_MODEL.trim()) ||
    undefined
  const configuredDefault =
    rawDefaultModel && isValidDiscoveredModelId(rawDefaultModel)
      ? normalizeClaudeModelId(rawDefaultModel)
      : undefined

  const envModels = [
    localEnv?.ANTHROPIC_MODEL,
    localEnv?.ANTHROPIC_DEFAULT_SONNET_MODEL,
    localEnv?.ANTHROPIC_DEFAULT_OPUS_MODEL,
    localEnv?.ANTHROPIC_DEFAULT_HAIKU_MODEL,
    localEnv?.ANTHROPIC_SMALL_FAST_MODEL,
    env?.ANTHROPIC_MODEL,
    env?.ANTHROPIC_DEFAULT_SONNET_MODEL,
    env?.ANTHROPIC_DEFAULT_OPUS_MODEL,
    env?.ANTHROPIC_DEFAULT_HAIKU_MODEL,
    env?.ANTHROPIC_SMALL_FAST_MODEL,
  ]
    .filter((val): val is string => typeof val === "string" && isValidDiscoveredModelId(val))
    .map(normalizeClaudeModelId)

  const rawBaseUrl =
    (typeof localEnv?.ANTHROPIC_BASE_URL === "string" && localEnv.ANTHROPIC_BASE_URL.trim()) ||
    (typeof env?.ANTHROPIC_BASE_URL === "string" && env.ANTHROPIC_BASE_URL.trim()) ||
    undefined
  const relayModels = discoverClaudeRelayModels(home, rawBaseUrl)

  const recentSessionModels = discoverClaudeRecentSessionModels(claudeRoot)

  const claudeJson = readJsonRecordSafe(path.join(home, ".claude.json"))
  const claudeJsonProjects = claudeJson && isRecord(claudeJson.projects) ? claudeJson.projects : {}
  const claudeJsonModels = Object.values(claudeJsonProjects).flatMap((proj) => {
    if (!isRecord(proj) || !isRecord(proj.lastModelUsage)) return []
    return Object.keys(proj.lastModelUsage)
      .filter(isValidDiscoveredModelId)
      .map(normalizeClaudeModelId)
  })

  const stats = readJsonRecordSafe(path.join(claudeRoot, "stats-cache.json"))
  const usageModels =
    stats && isRecord(stats.modelUsage)
      ? Object.keys(stats.modelUsage)
          .filter(isValidDiscoveredModelId)
          .map(normalizeClaudeModelId)
      : []

  const defaultModel =
    configuredDefault ?? relayModels[0] ?? recentSessionModels[0] ?? claudeJsonModels[0] ?? usageModels[0]

  return {
    defaultModel,
    models: [
      ...new Set([
        ...(defaultModel ? [defaultModel] : []),
        ...envModels,
        ...relayModels,
        ...recentSessionModels,
        ...claudeJsonModels,
        ...usageModels,
      ]),
    ],
  }
}

function discoverPiConfigModels(home: string): { defaultModel?: string; models: readonly string[] } {
  const settings = readJsonRecordSafe(path.join(home, ".pi", "agent", "settings.json"))
  const defaultModel = typeof settings?.defaultModel === "string" ? settings.defaultModel.trim() : undefined
  const enabled = Array.isArray(settings?.enabledModels)
    ? settings.enabledModels.filter((item): item is string => typeof item === "string" && item.trim().length > 0)
    : []
  return {
    defaultModel,
    models: [...new Set([...(defaultModel ? [defaultModel] : []), ...enabled])],
  }
}

function discoverOpencodeConfigModels(home: string): { defaultModel?: string; models: readonly string[] } {
  const cfg = readOpencodeConfigRecord(home)
  if (!cfg) return { models: [] }
  const rawDefaultModel = typeof cfg.model === "string" ? cfg.model.trim() : undefined
  const defaultModel = rawDefaultModel && isChatTextModelId(rawDefaultModel) ? rawDefaultModel : undefined
  const providers = isRecord(cfg.provider) ? cfg.provider : isRecord(cfg.providers) ? cfg.providers : {}
  const configuredModels = Object.entries(providers).flatMap(([providerKey, providerVal]) => {
    if (!isRecord(providerVal) || !isRecord(providerVal.models)) return []
    return Object.keys(providerVal.models)
      .filter(isChatTextModelId)
      .map((modelKey) => `${providerKey}/${modelKey}`)
  })
  return {
    defaultModel,
    models: [...new Set([...(defaultModel ? [defaultModel] : []), ...configuredModels])],
  }
}

function discoverDshConfigModels(home: string): { defaultModel?: string; models: readonly string[] } {
  const dshRoot = resolveDshRoot(home)
  const patchFiles = [
    path.join(dshRoot, "profiles", "desktop", "cordis.patch.yml"),
    path.join(dshRoot, "profiles", "headless", "cordis.patch.yml"),
  ]
  const defaultCandidates: string[] = []
  const patchModels: string[] = []
  for (const patchPath of patchFiles) {
    if (!fs.existsSync(patchPath)) continue
    const text = fs.readFileSync(patchPath, "utf8")
    let modelsIndent = -1
    for (const line of text.split(/\r?\n/)) {
      const trimmed = line.trim()
      if (!trimmed || trimmed.startsWith("#")) continue
      const indent = line.length - line.trimStart().length
      if (modelsIndent >= 0 && indent <= modelsIndent) {
        modelsIndent = -1
      }
      const modelsHeader = /^(\s*)models:\s*$/.exec(line)
      if (modelsHeader) {
        modelsIndent = (modelsHeader[1] ?? "").length
        continue
      }
      if (modelsIndent >= 0) {
        const idMatch = /^\s*-\s*id:\s*(?:"([^"]+)"|'([^']+)'|([A-Za-z0-9._/-]+))\s*$/.exec(line)
        const idVal = (idMatch?.[1] ?? idMatch?.[2] ?? idMatch?.[3])?.trim()
        if (idVal && isChatTextModelId(idVal)) patchModels.push(idVal)
        continue
      }
      const modelMatch = /^\s*model:\s*(?:"([^"]+)"|'([^']+)'|([A-Za-z0-9._/-]+))\s*$/.exec(line)
      const val = (modelMatch?.[1] ?? modelMatch?.[2] ?? modelMatch?.[3])?.trim()
      if (val && isChatTextModelId(val)) {
        defaultCandidates.push(val)
        patchModels.push(val)
      }
    }
  }
  const opencodeDiscovered = discoverOpencodeConfigModels(home)
  const opencodeBareModels = opencodeDiscovered.models.map((item) => item.replace(/^[^/]+\//, ""))
  const defaultModel =
    defaultCandidates[0] ??
    patchModels[0] ??
    (opencodeDiscovered.defaultModel ? opencodeDiscovered.defaultModel.replace(/^[^/]+\//, "") : undefined)
  return {
    defaultModel,
    models: [
      ...new Set([
        ...(defaultModel ? [defaultModel] : []),
        ...patchModels,
        ...opencodeBareModels,
      ]),
    ],
  }
}

const BUILTIN_ENGINE_SUBMODELS: Readonly<Record<LocalEngine, readonly string[]>> = {
  claude: [
    "claude-sonnet-4-6",
    "claude-opus-4-6",
    "claude-haiku-4-5",
  ],
  codex: [
    "gpt-5.4",
    "gpt-5.3-codex",
    "o3",
    "o4-mini",
  ],
  agy: [],
  pi: [
    "claude-sonnet-4-6",
    "claude-opus-4-6",
    "gpt-5.4",
    "gemini-2.5-pro",
  ],
  opencode: [
    "claude-sonnet-4-6",
    "claude-opus-4-6",
    "gpt-5.4",
    "gemini-2.5-pro",
  ],
  cursor: [
    "claude-sonnet-4-6",
    "claude-opus-4-6",
    "gpt-5.4",
    "gemini-2.5-pro",
  ],
  grok: ["grok-4.7", "grok-4", "grok-code-fast-1", "grok-3-mini"],
  "deepseek-harness": [
    "deepseek-flash",
    "deepseek-reasoner",
    "deepseek-chat",
  ],
  workbuddy: ["claude-sonnet-4-6", "gpt-5.4", "glm-5", "kimi-k2.5"],
}

function buildEngineModels(
  engine: LocalEngine,
  _baseId: Model.ID,
  home: string,
  onAgyUpdated?: () => void,
): readonly Model.Info[] {
  if (!resolveEngineBinary(engine)) return []
  if (engine === "deepseek-harness") syncDshThirdPartyPlugins(home)

  if (engine === "agy") {
    if (onAgyUpdated) refreshAgyModelsCache(home, onAgyUpdated)
    const agyModels = discoverAgyModels(home)
    return agyModels.map((spec) =>
      buildLocalModel(Model.ID.make(`agy/${spec.id}`), spec.id, spec.efforts),
    )
  }

  const discovered =
    engine === "codex"
      ? discoverCodexConfigModels(home)
      : engine === "claude"
        ? discoverClaudeConfigModels(home)
        : engine === "pi"
          ? discoverPiConfigModels(home)
          : engine === "deepseek-harness"
            ? discoverDshConfigModels(home)
            : engine === "opencode"
              ? discoverOpencodeConfigModels(home)
              : { defaultModel: undefined, models: [] }

  const orderedDiscovered = [
    ...(discovered.defaultModel ? [discovered.defaultModel] : []),
    ...discovered.models,
  ]

  const subModels =
    engine === "opencode" && orderedDiscovered.length > 0
      ? [...new Set(orderedDiscovered)]
      : [...new Set([...orderedDiscovered, ...BUILTIN_ENGINE_SUBMODELS[engine]])]

  return subModels.map((sub) => {
    const displaySub =
      engine === "opencode" || engine === "deepseek-harness" ? sub.replace(/^[^/]+\//, "") : sub
    return buildLocalModel(Model.ID.make(`${engine}/${sub}`), displaySub)
  })
}

export const refreshLocalEngineModels = Effect.fn("NativeCliProvider.refreshLocalEngineModels")(function* (
  target?: string,
) {
  const home = os.homedir()
  syncDshThirdPartyPlugins(home)
  const normalized = (target ?? "").replace(/^local:/, "")
  if (!normalized || normalized === "local" || normalized === "agy") {
    yield* Effect.promise(
      () =>
        new Promise<void>((resolve) => {
          const binary = resolveEngineBinary("agy")
          if (!binary) {
            resolve()
            return
          }
          const cachePath = path.join(home, ".gemini", "antigravity", "pigu-models-cache.json")
          childProcess.execFile(
            binary,
            ["models"],
            {
              timeout: 15_000,
              shell: shouldUseWindowsShell(binary),
              windowsHide: true,
              env: { ...process.env, PATH: buildAugmentedPath() },
            },
            (_err, stdout) => {
              const parsed = parseAgyModelsStdout(stdout ?? "")
              if (parsed.length > 0) {
                const dir = path.dirname(cachePath)
                if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true })
                fs.writeFileSync(cachePath, JSON.stringify({ models: parsed }, null, 2), "utf8")
              }
              resolve()
            },
          )
        }),
    )
  }
})

export type NativeCompactionTokens = {
  readonly input: number
  readonly output: number
  readonly reasoning: number
  readonly cache: {
    readonly read: number
    readonly write: number
  }
}

export function extractAgyLatestCheckpointSummary(transcriptPath: string | undefined): string | undefined {
  if (!transcriptPath || !fs.existsSync(transcriptPath)) return undefined
  const raw = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(transcriptPath, "utf8"))())
  if (!raw) return undefined
  const lines = raw.split(/\r?\n/)
  for (let idx = lines.length - 1; idx >= 0; idx--) {
    const trimmed = lines[idx]?.trim()
    if (!trimmed) continue
    const decoded = decodeJsonUnknown(trimmed)
    if (Option.isNone(decoded) || !isRecord(decoded.value)) continue
    if (decoded.value.type !== "CHECKPOINT" || typeof decoded.value.content !== "string") continue
    const content = decoded.value.content.trim()
    if (!content) continue
    const summaryMatch = /<summary>([\s\S]*?)<\/summary>/i.exec(content)
    if (summaryMatch?.[1]?.trim()) return summaryMatch[1].trim()
    return content
  }
  return undefined
}

export function extractClaudeLatestCompactSummary(filePath: string | undefined): string | undefined {
  if (!filePath || !fs.existsSync(filePath)) return undefined
  const raw = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(filePath, "utf8"))())
  if (!raw) return undefined
  const rows = raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .flatMap((line) => {
      if (!line) return []
      const decoded = decodeJsonUnknown(line)
      return Option.isSome(decoded) && isRecord(decoded.value) ? [decoded.value] : []
    })

  const boundaryIdx = rows.findLastIndex(
    (row) => row.type === "system" && row.subtype === "compact_boundary",
  )
  if (boundaryIdx < 0) return undefined

  for (let idx = boundaryIdx + 1; idx < rows.length; idx++) {
    const row = rows[idx]
    if (!row) continue
    const msg = isRecord(row.message) ? row.message : undefined
    if (typeof msg?.content === "string" && msg.content.trim()) {
      return msg.content.trim()
    }
    if (Array.isArray(msg?.content)) {
      const text = msg.content
        .flatMap((part) => (isRecord(part) && typeof part.text === "string" && part.text.trim() ? [part.text.trim()] : []))
        .join("\n\n")
      if (text) return text
    }
  }
  return undefined
}

async function runAgyNativeCompact(input: {
  readonly binary: string
  readonly cwd: string
  readonly home: string
  readonly sessionId: string
  readonly subModel?: string
}): Promise<{ summary: string; tokens?: NativeCompactionTokens } | undefined> {
  const prevSummary = extractAgyLatestCheckpointSummary(findAgySessionFile(input.home, input.sessionId))
  const modelFlag = input.subModel ? ["--model", input.subModel] : []
  const args = [
    "--output-format",
    "stream-json",
    "--dangerously-skip-permissions",
    ...modelFlag,
    "--conversation",
    input.sessionId,
    "-p",
    "/compact",
  ]
  const env = buildLocalChildEnv(input.home)

  return new Promise((resolve) => {
    const child = childProcess.spawn(input.binary, args, {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["ignore", "pipe", "pipe"],
    })

    const state = {
      buffer: "",
      checkpointDone: false,
      resultFailed: false,
      resultSucceeded: false,
      inputTokens: 0,
      outputTokens: 0,
      reasoningTokens: 0,
      cacheReadTokens: 0,
    }

    const timer = setTimeout(() => {
      killLocalChildProcess(child)
    }, 180_000)

    const handleLine = (line: string) => {
      const trimmed = line.trim()
      if (!trimmed) return
      const decoded = decodeJsonUnknown(trimmed)
      if (Option.isNone(decoded) || !isRecord(decoded.value)) return
      const row = decoded.value

      if (row.event === "step_update" && isRecord(row.step_update)) {
        const step = row.step_update
        if (step.step_type === "checkpoint" && step.state === "DONE") {
          state.checkpointDone = true
          if (isRecord(step.usage)) {
            if (typeof step.usage.input_tokens === "number") state.inputTokens = step.usage.input_tokens
            if (typeof step.usage.output_tokens === "number") state.outputTokens = step.usage.output_tokens
            if (typeof step.usage.thinking_tokens === "number") state.reasoningTokens = step.usage.thinking_tokens
            if (typeof step.usage.cache_read_tokens === "number") state.cacheReadTokens = step.usage.cache_read_tokens
          }
        }
      }

      if (row.event === "result" && isRecord(row.result)) {
        if (row.result.status === "ERROR" || typeof row.result.error === "string") {
          state.resultFailed = true
        }
        if (row.result.status === "SUCCESS") {
          state.resultSucceeded = true
        }
      }
    }

    child.stdout.on("data", (chunk: Buffer) => {
      state.buffer += chunk.toString("utf8")
      const lines = state.buffer.split(/\r?\n/)
      state.buffer = lines.pop() ?? ""
      lines.forEach(handleLine)
    })

    child.on("error", () => {
      clearTimeout(timer)
      resolve(undefined)
    })

    child.on("close", (code) => {
      clearTimeout(timer)
      if (state.buffer.trim()) handleLine(state.buffer)
      const transcriptPath = findAgySessionFile(input.home, input.sessionId)
      const extracted = extractAgyLatestCheckpointSummary(transcriptPath)
      const wroteNewCheckpoint = Boolean(extracted && extracted !== prevSummary)
      if (code !== 0 || state.resultFailed || (!state.checkpointDone && !(state.resultSucceeded && wroteNewCheckpoint))) {
        resolve(undefined)
        return
      }
      const summary = extracted || `[Antigravity 原生上下文压缩已完成 · 会话 ${input.sessionId}]`
      const hasTokens =
        state.inputTokens + state.outputTokens + state.reasoningTokens + state.cacheReadTokens > 0
      resolve({
        summary,
        ...(hasTokens
          ? {
              tokens: {
                input: state.inputTokens,
                output: state.outputTokens,
                reasoning: state.reasoningTokens,
                cache: { read: state.cacheReadTokens, write: 0 },
              },
            }
          : {}),
      })
    })
  })
}

async function runClaudeNativeCompact(input: {
  readonly binary: string
  readonly cwd: string
  readonly home: string
  readonly sessionId: string
  readonly filePath: string
  readonly subModel?: string
}): Promise<{ summary: string; tokens?: NativeCompactionTokens } | undefined> {
  const modelFlag = input.subModel ? ["--model", input.subModel] : []
  const args = [
    "-p",
    "--output-format",
    "stream-json",
    "--verbose",
    "--dangerously-skip-permissions",
    ...modelFlag,
    "--resume",
    input.sessionId,
    "/compact",
  ]
  const env = buildLocalChildEnv(input.home)

  return new Promise((resolve) => {
    const child = childProcess.spawn(input.binary, args, {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["ignore", "pipe", "pipe"],
    })

    const state = {
      buffer: "",
      compactFailed: false,
      sawCompacting: false,
      resultText: "",
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheWriteTokens: 0,
    }

    const timer = setTimeout(() => {
      killLocalChildProcess(child)
    }, 180_000)

    const handleLine = (line: string) => {
      const trimmed = line.trim()
      if (!trimmed) return
      const decoded = decodeJsonUnknown(trimmed)
      if (Option.isNone(decoded) || !isRecord(decoded.value)) return
      const row = decoded.value

      if (row.type === "system") {
        if (row.status === "compacting" || row.subtype === "compact_boundary") {
          state.sawCompacting = true
        }
        if (row.compact_result === "failed") {
          state.compactFailed = true
        }
      }

      if (row.type === "result") {
        if (row.is_error === true) state.compactFailed = true
        if (typeof row.result === "string" && row.result.trim()) {
          state.resultText = row.result.trim()
        }
        if (isRecord(row.usage)) {
          if (typeof row.usage.input_tokens === "number") state.inputTokens = row.usage.input_tokens
          if (typeof row.usage.output_tokens === "number") state.outputTokens = row.usage.output_tokens
          if (typeof row.usage.cache_read_input_tokens === "number") {
            state.cacheReadTokens = row.usage.cache_read_input_tokens
          }
          if (typeof row.usage.cache_creation_input_tokens === "number") {
            state.cacheWriteTokens = row.usage.cache_creation_input_tokens
          }
        }
      }
    }

    child.stdout.on("data", (chunk: Buffer) => {
      state.buffer += chunk.toString("utf8")
      const lines = state.buffer.split(/\r?\n/)
      state.buffer = lines.pop() ?? ""
      lines.forEach(handleLine)
    })

    child.on("error", () => {
      clearTimeout(timer)
      resolve(undefined)
    })

    child.on("close", (code) => {
      clearTimeout(timer)
      if (state.buffer.trim()) handleLine(state.buffer)
      if (code !== 0 || state.compactFailed || !state.sawCompacting) {
        resolve(undefined)
        return
      }
      const extracted = extractClaudeLatestCompactSummary(input.filePath)
      const summary =
        extracted || state.resultText || `[Claude Code 原生上下文压缩已完成 · 会话 ${input.sessionId}]`
      const hasTokens =
        state.inputTokens + state.outputTokens + state.cacheReadTokens + state.cacheWriteTokens > 0
      resolve({
        summary,
        ...(hasTokens
          ? {
              tokens: {
                input: state.inputTokens,
                output: state.outputTokens,
                reasoning: 0,
                cache: { read: state.cacheReadTokens, write: state.cacheWriteTokens },
              },
            }
          : {}),
      })
    })
  })
}

async function runCodexNativeCompact(input: {
  readonly binary: string
  readonly cwd: string
  readonly home: string
  readonly sessionId: string
  readonly filePath: string
  readonly subModel?: string
}): Promise<{ summary: string; tokens?: NativeCompactionTokens } | undefined> {
  const modelFlag = input.subModel ? ["-c", `model="${input.subModel}"`] : []
  const args = ["app-server", ...modelFlag, "--listen", "stdio://"]
  const env = buildLocalChildEnv(input.home)

  return new Promise((resolve) => {
    const child = childProcess.spawn(input.binary, args, {
      cwd: input.cwd,
      env,
      shell: shouldUseWindowsShell(input.binary),
      windowsHide: true,
      stdio: ["pipe", "pipe", "pipe"],
    })
    child.stdin.on("error", () => {})

    const state = {
      buffer: "",
      settled: false,
      compacted: false,
    }

    const finish = (value: { summary: string; tokens?: NativeCompactionTokens } | undefined) => {
      if (state.settled) return
      state.settled = true
      clearTimeout(timer)
      killLocalChildProcess(child)
      resolve(value)
    }

    const timer = setTimeout(() => {
      finish(undefined)
    }, 150_000)

    const sendRpc = (payload: Record<string, unknown>) => {
      if (child.stdin.writable && !child.stdin.destroyed) {
        child.stdin.write(`${JSON.stringify(payload)}\n`, "utf8")
      }
    }

    const handleLine = (line: string) => {
      const trimmed = line.trim()
      if (!trimmed) return
      const decoded = decodeJsonUnknown(trimmed)
      if (Option.isNone(decoded) || !isRecord(decoded.value)) return
      const msg = decoded.value

      if (msg.id === 1) {
        if (msg.error) {
          finish(undefined)
          return
        }
        sendRpc({ jsonrpc: "2.0", method: "initialized", params: {} })
        sendRpc({
          jsonrpc: "2.0",
          id: 2,
          method: "thread/resume",
          params: { threadId: input.sessionId },
        })
        return
      }

      if (msg.id === 2) {
        if (msg.error) {
          finish(undefined)
          return
        }
        sendRpc({
          jsonrpc: "2.0",
          id: 3,
          method: "thread/compact/start",
          params: { threadId: input.sessionId },
        })
        return
      }

      if (msg.id === 3 && msg.error) {
        finish(undefined)
        return
      }

      if (msg.method === "thread/compacted") {
        state.compacted = true
        finish({
          summary: `[Codex 原生上下文压缩已完成 · 线程 ${input.sessionId}]`,
        })
        return
      }

      if (
        msg.method === "item/completed" &&
        isRecord(msg.params) &&
        isRecord(msg.params.item) &&
        msg.params.item.type === "contextCompaction"
      ) {
        state.compacted = true
        finish({
          summary: `[Codex 原生上下文压缩已完成 · 线程 ${input.sessionId}]`,
        })
      }
    }

    child.stdout.on("data", (chunk: Buffer) => {
      state.buffer += chunk.toString("utf8")
      const lines = state.buffer.split(/\r?\n/)
      state.buffer = lines.pop() ?? ""
      lines.forEach(handleLine)
    })

    child.on("error", () => {
      finish(undefined)
    })

    child.on("close", () => {
      if (state.buffer.trim()) handleLine(state.buffer)
      if (!state.settled) {
        finish(
          state.compacted
            ? { summary: `[Codex 原生上下文压缩已完成 · 线程 ${input.sessionId}]` }
            : undefined,
        )
      }
    })

    sendRpc({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { clientInfo: { name: "pigu", version: "1.1.0" } },
    })
  })
}

export const NativeCliProviderPlugin = define({
  id: "pigu.provider.local",
  effect: Effect.fn("NativeCliProvider.Plugin")(function* (ctx: Context) {
    const context = yield* Effect.context<never>()
    const runPromise = Effect.runPromiseWith(context)

    const getSessionState = (sessionID: string) =>
      runPromise(
        ctx.storage
          .get(`session:${sessionID}`)
          .pipe(Effect.map((raw) => Option.getOrElse(decodeSessionCliState(raw), (): SessionCliState => ({})))),
      )

    const setSessionState = (sessionID: string, state: SessionCliState) =>
      runPromise(ctx.storage.set(`session:${sessionID}`, state))

    const home = os.homedir()
    const bus = yield* Bus.Service
    const globalOpt = yield* Effect.serviceOption(Global.Service)
    const toolServiceOpt = yield* Effect.serviceOption(Tool.Service)
    const agentServiceOpt = yield* Effect.serviceOption(Agent.Service)
    const mcpServiceOpt = yield* Effect.serviceOption(Mcp.Service)

    const mcpBridge =
      Option.isSome(toolServiceOpt) || Option.isSome(mcpServiceOpt)
        ? createBridgeServer({
            runEffect: (eff) => runPromise(eff),
            toolService: Option.getOrUndefined(toolServiceOpt),
            agentService: Option.getOrUndefined(agentServiceOpt),
            mcpService: Option.getOrUndefined(mcpServiceOpt),
            configDir: Option.getOrUndefined(globalOpt)?.config,
            dataDir: Option.getOrUndefined(globalOpt)?.data,
            homeDir: Option.getOrUndefined(globalOpt)?.home,
          })
        : undefined

    if (mcpBridge) {
      yield* Effect.addFinalizer(() => Effect.promise(() => mcpBridge.close()))
    }

    yield* bus.subscribe(Credential.Event.Updated).pipe(
      Stream.runForEach(() => ctx.provider.reload()),
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* ctx.provider.transform((editor) => {
      const catalogLimits = buildCatalogLimitMap(editor.list())
      const rawModels = [
        ...buildEngineModels("claude", CLAUDE_LOCAL_MODEL_ID, home),
        ...buildEngineModels("codex", CODEX_LOCAL_MODEL_ID, home),
        ...buildEngineModels("agy", AGY_LOCAL_MODEL_ID, home, () => {
          void runPromise(ctx.provider.reload())
        }),
        ...buildEngineModels("pi", PI_LOCAL_MODEL_ID, home),
        ...buildEngineModels("opencode", OPENCODE_LOCAL_MODEL_ID, home),
        ...buildEngineModels("cursor", CURSOR_LOCAL_MODEL_ID, home),
        ...buildEngineModels("grok", GROK_LOCAL_MODEL_ID, home),
        ...buildEngineModels("deepseek-harness", DEEPSEEK_HARNESS_LOCAL_MODEL_ID, home),
        ...buildEngineModels("workbuddy", WORKBUDDY_LOCAL_MODEL_ID, home),
      ]
      editor.add({
        info: {
          id: LOCAL_PROVIDER_ID,
          name: "本地",
          activation: "enabled",
          package: Provider.aisdk(LOCAL_PACKAGE),
        },
        models: rawModels.map((model) => ({
          ...model,
          limit: resolveLocalModelLimit(normalizeEngine(model.id), extractSubModel(model.id), catalogLimits),
        })),
      })
    })

    yield* ctx.aisdk.hook(
      "sdk",
      (evt) =>
        Effect.sync(() => {
          if (evt.package !== LOCAL_PACKAGE) return
          evt.sdk = {
            languageModel: (modelID: string) =>
              new LocalLanguageModel(modelID, getSessionState, setSessionState, ctx.location.directory, mcpBridge),
          }
        }),
      { providerID: LOCAL_PROVIDER_ID },
    )

    yield* ctx.session.hook(
      "model.request",
      (event) =>
        Effect.gen(function* () {
          event.headers[HEADER_REQUEST_KIND] = event.kind
          event.headers[HEADER_SESSION_ID] = event.sessionID
          if (event.model.variant) {
            event.headers[HEADER_MODEL_VARIANT] = event.model.variant
          }
          const session = yield* ctx.session.get({ sessionID: event.sessionID }).pipe(Effect.option)

          if (Option.isSome(session)) {
            event.headers[HEADER_SESSION_CWD] = session.value.location.directory
            event.headers[HEADER_SESSION_METADATA] = JSON.stringify(session.value.metadata ?? {})
            const mode = Subagent.readCollaborationMode(session.value.metadata)

            if (mode) {
              event.headers[HEADER_COLLABORATION_MODE] = mode
            }

            const isRemoteSubagent = session.value.metadata?.piguRemoteSubagent === true
            const isRemoteTeamWorker = session.value.metadata?.piguRemoteTeamWorker === true
            const remoteParentID =
              typeof session.value.metadata?.piguRemoteParentSessionID === "string"
                ? session.value.metadata.piguRemoteParentSessionID
                : undefined

            const isSwarmSession =
              !isRemoteTeamWorker &&
              (mode === "swarm" || typeof session.value.metadata?.[Swarm.SWARM_ROOT_SESSION_METADATA_KEY] === "string")

            if (isSwarmSession) {
              event.headers[HEADER_COLLABORATION_MODE] = "swarm"

              if (Option.isSome(globalOpt)) {
                const swarmPrompt = SwarmRuntime.buildPromptForSessionInfoSync({
                  dataDir: globalOpt.value.data,
                  sessionID: event.sessionID,
                  directory: session.value.location.directory,
                  parentID: session.value.parentID,
                  metadata: session.value.metadata,
                })

                if (swarmPrompt) {
                  event.headers[HEADER_SWARM_SYSTEM] = Buffer.from(swarmPrompt, "utf8").toString("base64")
                }
              }
            }

            if (!isSwarmSession && (session.value.parentID || isRemoteSubagent)) {
              event.headers[HEADER_SUBAGENT_PARENT_ID] = session.value.parentID ?? remoteParentID ?? "remote"

              const resolvedAgent = Option.isSome(agentServiceOpt)
                ? yield* agentServiceOpt.value.resolve(event.agent).pipe(Effect.orElseSucceed(() => undefined))
                : undefined

              const effectivePermissions = [
                ...(resolvedAgent?.permissions ?? []),
                ...(session.value.permissions ?? []),
              ]

              if (effectivePermissions.length > 0 && isReadOnlySubagentPermissions(effectivePermissions)) {
                event.headers[HEADER_SUBAGENT_READONLY] = "1"
              }

              if (session.value.parentID && resolvedAgent?.system) {
                event.headers[HEADER_SUBAGENT_SYSTEM] = Buffer.from(resolvedAgent.system, "utf8").toString("base64")
              }
            }
          }
        }),
      { providerID: LOCAL_PROVIDER_ID },
    )

    yield* ctx.session.hook(
      "context",
      (event) =>
        Effect.sync(() => {
          // Local tools run inside the native local agent process itself, not via Pigu's API tool loop.
          event.tools = {}
          event.messages = event.messages.filter((message) => message.role !== "system")
        }),
      { providerID: LOCAL_PROVIDER_ID },
    )

    yield* ctx.session.hook(
      "compaction",
      (event) =>
        Effect.gen(function* () {
          const currentEngine = normalizeEngine(event.model.id)
          if (currentEngine !== "agy" && currentEngine !== "claude" && currentEngine !== "codex") return

          const binary = resolveEngineBinary(currentEngine)
          if (!binary) return

          const sessionOpt = yield* ctx.session.get({ sessionID: event.sessionID }).pipe(Effect.option)
          const cwd = Option.isSome(sessionOpt) ? sessionOpt.value.location.directory : ctx.location.directory
          const rawMeta = Option.isSome(sessionOpt) ? JSON.stringify(sessionOpt.value.metadata ?? {}) : undefined
          const parsedMetadata = rawMeta ? Option.getOrUndefined(decodeSessionMetadata(rawMeta)) : undefined

          const saved = yield* Effect.promise(() => getSessionState(event.sessionID))
          const initialExternalSource: LocalEngine | undefined =
            saved.lastEngine === undefined &&
            (parsedMetadata?.source === "claude" ||
              parsedMetadata?.source === "codex" ||
              parsedMetadata?.source === "agy")
              ? parsedMetadata.source
              : undefined

          const currentRecord = getEngineRecord(saved, currentEngine, initialExternalSource, parsedMetadata, home)
          if (!currentRecord.sessionId) return

          const subModel = extractSubModel(event.model.id)
          const nativeCompacted = yield* Effect.promise(async () => {
            if (currentEngine === "agy") {
              if (!isAgyCliSession(home, currentRecord.sessionId!)) return undefined
              return runAgyNativeCompact({
                binary,
                cwd,
                home,
                sessionId: currentRecord.sessionId!,
                subModel,
              })
            }

            if (currentEngine === "claude") {
              if (!currentRecord.filePath || !fs.existsSync(currentRecord.filePath)) return undefined
              return runClaudeNativeCompact({
                binary,
                cwd,
                home,
                sessionId: currentRecord.sessionId!,
                filePath: currentRecord.filePath,
                subModel,
              })
            }

            if (!currentRecord.filePath || !fs.existsSync(currentRecord.filePath)) return undefined
            return runCodexNativeCompact({
              binary,
              cwd,
              home,
              sessionId: currentRecord.sessionId!,
              filePath: currentRecord.filePath,
              subModel,
            })
          })

          if (!nativeCompacted) return

          yield* Effect.promise(() =>
            setSessionState(event.sessionID, {
              ...saved,
              lastEngine: currentEngine,
              nativelyCompactedEngine: currentEngine,
            }),
          )

          event.result = {
            summary: nativeCompacted.summary,
            native: {
              cliEngine: currentEngine,
              engineSessionId: currentRecord.sessionId,
            },
            metadata: {
              nativeCliEngine: currentEngine,
              engineSessionId: currentRecord.sessionId,
            },
            ...(nativeCompacted.tokens ? { tokens: nativeCompacted.tokens } : {}),
          }
        }),
      { providerID: LOCAL_PROVIDER_ID },
    )

    yield* ctx.session.hook(
      "retry",
      (event) =>
        Effect.sync(() => {
          event.decision = { retry: false }
        }),
      { providerID: LOCAL_PROVIDER_ID },
    )
  }),
} satisfies PluginInternal.InternalPlugin)
