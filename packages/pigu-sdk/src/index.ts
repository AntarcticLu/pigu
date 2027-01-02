import { spawn } from "node:child_process"
import { randomBytes } from "node:crypto"
import { readFile } from "node:fs/promises"
import os from "node:os"
import path from "node:path"

import { attachmentFromFile, ensurePiguBinary, resolvePiguBinary } from "./binary.js"
import { createPiguClient, type PiguClient } from "./client.js"
import { spawnPiguRpc, type PiguRpcClient } from "./rpc.js"
import type { ConnectOptions, RpcSpawnOptions, SpawnOptions } from "./types.js"

export { attachmentFromFile, ensurePiguBinary, resolvePiguBinary } from "./binary.js"
export { createPiguClient, mapServerEventToStreamEvent } from "./client.js"
export type { PiguClient, RegisteredToolHandle } from "./client.js"
export { spawnPiguRpc } from "./rpc.js"
export type { PiguRpcClient } from "./rpc.js"
export { isJsonObject, PiguApiError } from "./types.js"
export type {
  AgentInfo,
  AgentMode,
  AgentUpsertInput,
  ConnectOptions,
  EnsureBinaryOptions,
  FormInfo,
  JsonArray,
  JsonObject,
  JsonPrimitive,
  JsonValue,
  LocationRef,
  ModelInfo,
  ModelRef,
  PermissionDecision,
  PermissionHandlerDecision,
  PermissionReplyDecision,
  PermissionRequest,
  PermissionRequestHandler,
  PermissionRule,
  PiguAskResult,
  PiguClientHooks,
  PiguClientOptions,
  PiguStreamEvent,
  PromptFileAttachment,
  PromptSkillAttachment,
  ProviderInfo,
  ProviderProtocol,
  ResponseFormat,
  RpcSpawnOptions,
  SdkProviderConfigInput,
  SdkToolCallReply,
  SdkToolCallRequest,
  SdkToolExecutionContext,
  SdkToolHandler,
  SdkToolRegistration,
  SdkToolSpec,
  ServerEvent,
  SessionCreateInput,
  SessionInfo,
  SessionMessage,
  SessionPromptInput,
  SessionUpdateInput,
  SpawnOptions,
  StreamToolRecord,
  TokenUsage,
  ToolProfile,
  TurnUsage,
} from "./types.js"

interface ServiceRegistration {
  readonly url: string
  readonly password?: string
  readonly version?: string
  readonly pid?: number
}

function defaultStateDir(): string {
  const xdg = process.env.XDG_STATE_HOME?.trim()
  if (xdg) return path.join(xdg, "pigu")
  return path.join(os.homedir(), ".local", "state", "pigu")
}

async function readServiceRegistration(stateDir?: string): Promise<ServiceRegistration | null> {
  const file = path.join(stateDir ?? defaultStateDir(), "service.json")
  try {
    const raw = await readFile(file, "utf8")
    const parsed = JSON.parse(raw) as ServiceRegistration
    if (typeof parsed.url === "string" && parsed.url.trim()) return parsed
    return null
  } catch {
    return null
  }
}

/**
 * Connects to an existing `pigu serve` or `pigu service` daemon.
 *
 * Discovery order when `options.url` is omitted:
 * 1. `PIGU_SERVER_URL` (+ optional `PIGU_SERVER_PASSWORD`) environment variables
 * 2. Local daemon registration at `${XDG_STATE_HOME:-~/.local/state}/pigu/service.json`
 * 3. Default `http://127.0.0.1:4096`
 */
export async function connect(options: ConnectOptions = {}): Promise<PiguClient> {
  const explicitUrl = options.url?.trim() || process.env.PIGU_SERVER_URL?.trim()
  const reg = explicitUrl ? null : await readServiceRegistration(options.stateDir)
  const baseUrl = explicitUrl || reg?.url || "http://127.0.0.1:4096"
  const password = options.password ?? process.env.PIGU_SERVER_PASSWORD ?? reg?.password

  const client = createPiguClient({
    baseUrl,
    password,
    directory: options.directory,
    hooks: options.hooks,
    fetch: options.fetch,
  })
  await client.health()
  return client
}

/**
 * Spawns an isolated `pigu serve` child process on a free loopback port with an ephemeral
 * Basic Auth password, waits for readiness, and returns a connected [`PiguClient`] whose
 * `close()` / `await using` tears down the child cleanly.
 */
export async function spawnServer(options: SpawnOptions = {}): Promise<PiguClient> {
  const bin = await resolvePiguBinary({
    bin: options.bin,
    autoDownload: options.autoDownload,
    downloadBaseUrl: options.downloadBaseUrl,
    version: options.version,
  })
  const hostname = options.hostname ?? "127.0.0.1"
  const port = options.port ?? 0
  const password = options.password ?? randomBytes(24).toString("hex")
  const startupTimeoutMs = options.startupTimeoutMs ?? 15_000

  const args = ["serve", "--hostname", hostname, "--port", String(port), "--password", password]
  if (options.dataDir) args.push("--data-dir", options.dataDir)
  if (options.configDir) args.push("--config-dir", options.configDir)
  if (options.autoApprove) args.push("--auto-approve")
  if (options.toolProfile) args.push("--tool-profile", options.toolProfile)
  if (options.namespace) args.push("--namespace", options.namespace)

  const env: NodeJS.ProcessEnv = { ...process.env, ...options.env }
  if (options.configDir) env.PIGU_CONFIG_DIR = options.configDir

  const child = spawn(bin, args, {
    stdio: ["ignore", "pipe", "pipe"],
    env,
    cwd: options.directory,
  })

  let stderrBuf = ""
  const listenUrl = await new Promise<string>((resolve, reject) => {
    let stdoutBuf = ""
    let settled = false

    const finish = (err?: Error, url?: string) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      if (err) {
        child.kill()
        reject(err)
        return
      }
      resolve(url ?? "")
    }

    const timer = setTimeout(() => {
      finish(new Error(`Timed out waiting for \`${bin} serve\` after ${startupTimeoutMs}ms: ${stderrBuf.trim()}`))
    }, startupTimeoutMs)

    child.on("error", (err) => finish(err))
    child.on("exit", (code, signal) => {
      finish(
        new Error(
          `\`${bin} serve\` exited before listening (code=${String(code)}, signal=${String(signal)}): ${stderrBuf.trim()}`,
        ),
      )
    })

    child.stderr?.on("data", (chunk: Buffer) => {
      stderrBuf = (stderrBuf + chunk.toString("utf8")).slice(-4096)
    })
    child.stdout?.on("data", (chunk: Buffer) => {
      stdoutBuf += chunk.toString("utf8")
      const match = /pigu server listening on (https?:\/\/\S+)/.exec(stdoutBuf)
      if (match?.[1]) finish(undefined, match[1])
    })
  })

  const client = createPiguClient({
    baseUrl: listenUrl,
    password,
    directory: options.directory,
    hooks: options.hooks,
    onClose: async () => {
      if (child.exitCode !== null || child.killed) return
      child.kill("SIGTERM")
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          child.kill("SIGKILL")
          resolve()
        }, 3_000)
        child.once("exit", () => {
          clearTimeout(timer)
          resolve()
        })
      })
    },
  })

  await waitForHealth(client, startupTimeoutMs)
  if (options.providers?.length) {
    try {
      for (const providerCfg of options.providers) {
        await client.providers.configure(providerCfg)
      }
    } catch (err) {
      await client.close()
      throw err
    }
  }
  return client
}

async function waitForHealth(client: PiguClient, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    try {
      await client.health()
      return
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 40))
    }
  }
  await client.close()
  throw new Error(`Pigu server at ${client.baseUrl} failed health check within ${timeoutMs}ms`)
}

export const Pigu = {
  connect,
  spawn: spawnServer,
  rpc: (options?: RpcSpawnOptions): Promise<PiguRpcClient> => spawnPiguRpc(options),
  createClient: createPiguClient,
  ensureBinary: ensurePiguBinary,
  resolveBinary: resolvePiguBinary,
  attachmentFromFile,
} as const
