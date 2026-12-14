import { randomUUID } from "node:crypto"
import fs from "node:fs"
import type http from "node:http"
import path from "node:path"
import { Option, Schema } from "effect"
import { VsCodeSnapshotSchema, type BridgeCommand, type BridgeCommandPayload, type VsCodeSnapshot } from "./bridge"

const MAX_BODY_BYTES = 1_048_576

const CONNECTION_FRESH_MS = 35_000

const ReplyPayloadSchema = Schema.fromJsonString(
  Schema.Struct({
    id: Schema.String,
    ok: Schema.Boolean,
    result: Schema.optionalKey(Schema.Json),
    error: Schema.optionalKey(Schema.String),
  }),
)

const StatePayloadSchema = Schema.fromJsonString(VsCodeSnapshotSchema)

const BridgeCommandInputSchema = Schema.Union([
  Schema.Struct({
    type: Schema.Literal("openFile"),
    path: Schema.String,
    line: Schema.optionalKey(Schema.Number),
    endLine: Schema.optionalKey(Schema.Number),
    preserveFocus: Schema.optionalKey(Schema.Boolean),
    reveal: Schema.optionalKey(Schema.Boolean),
  }),
  Schema.Struct({
    type: Schema.Literal("openDiff"),
    path: Schema.String,
    comparePath: Schema.optionalKey(Schema.String),
    title: Schema.optionalKey(Schema.String),
  }),
  Schema.Struct({
    type: Schema.Literal("setSidebar"),
    visible: Schema.Boolean,
    revealPath: Schema.optionalKey(Schema.String),
  }),
  Schema.Struct({
    type: Schema.Literal("setTerminal"),
    visible: Schema.Boolean,
  }),
  Schema.Struct({
    type: Schema.Literal("runInTerminal"),
    command: Schema.String,
    name: Schema.optionalKey(Schema.String),
    cwd: Schema.optionalKey(Schema.String),
    show: Schema.optionalKey(Schema.Boolean),
  }),
  Schema.Struct({
    type: Schema.Literal("closeActiveEditor"),
  }),
  Schema.Struct({
    type: Schema.Literal("setTheme"),
    theme: Schema.Literals(["dark", "light"]),
  }),
  Schema.Struct({
    type: Schema.Literal("getState"),
  }),
])

const RpcRequestSchema = Schema.fromJsonString(
  Schema.Struct({
    directory: Schema.String,
    serverID: Schema.optionalKey(Schema.String),
    command: BridgeCommandInputSchema,
    autoOpen: Schema.optionalKey(Schema.Boolean),
    timeoutMs: Schema.optionalKey(Schema.Number),
  }),
)

const decodeReply = Schema.decodeUnknownOption(ReplyPayloadSchema)

const decodeState = Schema.decodeUnknownOption(StatePayloadSchema)

const decodeRpcRequest = Schema.decodeUnknownOption(RpcRequestSchema)

type BridgeWaiter = {
  readonly timer: ReturnType<typeof setTimeout>
  readonly resolve: (commands: readonly BridgeCommand[], gone?: boolean) => void
}

export type BridgeRpcResult =
  | { readonly ok: true; readonly result: Schema.Json }
  | { readonly ok: false; readonly error: string }

type PendingReply = {
  readonly serverID?: string
  readonly timer: ReturnType<typeof setTimeout>
  readonly resolve: (result: BridgeRpcResult) => void
}

export function normalizeBridgeFolder(folder: string): string {
  const trimmed = folder.trim()

  if (!trimmed) return ""

  const resolved = path.resolve(trimmed)
  const real = Option.getOrUndefined(Option.liftThrowable(() => fs.realpathSync.native(resolved))())

  return real ?? resolved
}

export function normalizeBridgeScope(folder: string, serverID?: string): string {
  const trimmed = folder.trim()

  if (!trimmed) return ""

  const server = serverID?.trim()

  if (!server || server === "local") {
    return normalizeBridgeFolder(trimmed)
  }

  const posixRaw = trimmed.replaceAll("\\", "/")

  if (posixRaw === "~" || posixRaw.startsWith("~/")) {
    const cleanTilde = posixRaw.length > 1 ? posixRaw.replace(/\/+$/, "") : posixRaw

    return `${server}\u0000${cleanTilde}`
  }

  const normalizedPosix = path.posix.resolve(posixRaw)
  const cleanPosix = normalizedPosix.length > 1 ? normalizedPosix.replace(/\/+$/, "") : normalizedPosix

  return `${server}\u0000${cleanPosix}`
}

function readRequestBody(req: http.IncomingMessage): Promise<string | undefined> {
  return new Promise((resolve) => {
    const chunks: Buffer[] = []
    let size = 0
    let done = false

    const finish = (value: string | undefined) => {
      if (done) return
      done = true
      resolve(value)
    }

    req.on("data", (chunk: Buffer) => {
      if (done) return
      size += chunk.length

      if (size > MAX_BODY_BYTES) {
        req.destroy()
        finish(undefined)

        return
      }

      chunks.push(chunk)
    })
    req.on("end", () => finish(Buffer.concat(chunks).toString("utf8")))
    req.on("error", () => finish(undefined))
    req.on("close", () => {
      if (!req.complete) finish(undefined)
    })
  })
}

type BridgeAuth = { readonly kind: "local" } | { readonly kind: "remote"; readonly serverID: string }

function extractAuthToken(req: http.IncomingMessage, reqUrl: URL): string {
  const queryToken = reqUrl.searchParams.get("token")

  if (queryToken) return queryToken

  const header = req.headers.authorization

  if (!header || !header.startsWith("Bearer ")) return ""

  return header.slice("Bearer ".length)
}

export type BridgeExecuteOptions = {
  serverID?: string
  autoOpen?: boolean
  timeoutMs?: number
}

type JsonResponsePayload =
  | { readonly commands: readonly BridgeCommand[] }
  | { readonly ok: boolean; readonly error?: string }
  | BridgeRpcResult
  | { readonly active: boolean; readonly connected: boolean; readonly state: VsCodeSnapshot | null }

function writeJson(res: http.ServerResponse, status: number, payload: JsonResponsePayload): void {
  if (res.writableEnded) return
  res.writeHead(status, { "Content-Type": "application/json" })
  res.end(JSON.stringify(payload))
}

export interface BridgeHubOptions {
  readonly token: string
  readonly onActivate?: (directory: string, serverID?: string) => void
  readonly isFolderOpen?: (folderKey: string) => boolean
  readonly pollTimeoutMs?: number
}

export function createBridgeHub(options: BridgeHubOptions) {
  const pollTimeoutMs = options.pollTimeoutMs ?? 25_000
  const queues = new Map<string, BridgeCommand[]>()
  const waiters = new Map<string, Map<string, BridgeWaiter>>()
  const pendingReplies = new Map<string, PendingReply>()
  const snapshots = new Map<string, VsCodeSnapshot>()
  const lastSeenAt = new Map<string, number>()
  const activeClients = new Map<string, Set<string>>()
  const revokedClients = new Set<string>()
  const minActivatedAt = new Map<string, number>()
  const remoteTokens = new Map<string, string>()
  const serverToToken = new Map<string, string>()

  const resolveAuth = (req: http.IncomingMessage, reqUrl: URL): BridgeAuth | undefined => {
    const raw = extractAuthToken(req, reqUrl)

    if (!raw) return undefined

    if (raw === options.token) return { kind: "local" }

    const scopedServer = remoteTokens.get(raw)

    return scopedServer ? { kind: "remote", serverID: scopedServer } : undefined
  }

  const registerServerToken = (serverID: string, token: string) => {
    const prev = serverToToken.get(serverID)

    if (prev) remoteTokens.delete(prev)

    serverToToken.set(serverID, token)
    remoteTokens.set(token, serverID)
  }

  const revokeServerToken = (serverID: string) => {
    const prev = serverToToken.get(serverID)

    if (prev) remoteTokens.delete(prev)

    serverToToken.delete(serverID)
  }

  const hasOpenView = (folderKey: string): boolean => {
    if (!folderKey) return false

    return options.isFolderOpen ? options.isFolderOpen(folderKey) : true
  }

  const revokeFolderClients = (folderKey: string) => {
    const clients = activeClients.get(folderKey)

    if (clients) {
      for (const id of clients) {
        revokedClients.add(id)
      }

      activeClients.delete(folderKey)
    }

    minActivatedAt.set(folderKey, Date.now())

    const folderWaiters = waiters.get(folderKey)

    if (folderWaiters) {
      for (const waiter of folderWaiters.values()) {
        clearTimeout(waiter.timer)
        waiter.resolve([], true)
      }

      waiters.delete(folderKey)
    }

    snapshots.delete(folderKey)
    lastSeenAt.delete(folderKey)
  }

  const validateClient = (folderKey: string, reqUrl: URL): "ok" | "closed" | "gone" => {
    const clientId = reqUrl.searchParams.get("clientId") ?? ""
    const rawAgeMs = reqUrl.searchParams.get("ageMs")
    const ageMs = rawAgeMs !== null ? Number(rawAgeMs) : Number.NaN
    const rawActivatedAt = reqUrl.searchParams.get("activatedAt")
    const activatedAt = rawActivatedAt ? Number(rawActivatedAt) : Number.NaN

    if (clientId && revokedClients.has(clientId)) return "gone"

    // Do not permanently revoke a client that polls before VS Code populates workspaceFolders.
    if (!folderKey) return "closed"

    const minTs = minActivatedAt.get(folderKey)

    if (minTs !== undefined) {
      // Prefer clock-skew-free relative ageMs over remote wall-clock activatedAt when available.
      const isStale = Number.isFinite(ageMs) && ageMs >= 0
        ? Date.now() - ageMs + 1_500 < minTs
        : Number.isFinite(activatedAt) && activatedAt < minTs

      if (isStale) {
        if (clientId) revokedClients.add(clientId)

        return "gone"
      }
    }

    if (!hasOpenView(folderKey)) {
      if (clientId) {
        revokedClients.add(clientId)

        return "gone"
      }

      return "closed"
    }

    if (clientId) {
      const set = activeClients.get(folderKey) ?? new Set<string>()
      set.add(clientId)
      activeClients.set(folderKey, set)
    }

    return "ok"
  }

  const isConnected = (folderKey: string): boolean => {
    if (!hasOpenView(folderKey)) return false

    const folderWaiters = waiters.get(folderKey)

    if (folderWaiters && folderWaiters.size > 0) return true
    const seen = lastSeenAt.get(folderKey)

    return seen !== undefined && Date.now() - seen <= CONNECTION_FRESH_MS
  }

  const deliverToLiveWaiter = (key: string, commands: readonly BridgeCommand[]): boolean => {
    if (!hasOpenView(key)) return false

    const folderWaiters = waiters.get(key)

    if (!folderWaiters || folderWaiters.size === 0) return false

    const entries = Array.from(folderWaiters.entries())
    const latest = entries[entries.length - 1]

    if (!latest) return false

    const [clientKey, waiter] = latest
    folderWaiters.delete(clientKey)

    if (folderWaiters.size === 0) waiters.delete(key)

    clearTimeout(waiter.timer)
    waiter.resolve(commands)

    return true
  }

  const tryDeliverNow = (directory: string, commands: readonly BridgeCommand[], serverID?: string): boolean => {
    if (commands.length === 0) return false
    const key = normalizeBridgeScope(directory, serverID)

    return deliverToLiveWaiter(key, commands)
  }

  const enqueue = (directory: string, commands: readonly BridgeCommand[], serverID?: string): boolean => {
    if (commands.length === 0) return false
    const key = normalizeBridgeScope(directory, serverID)

    if (deliverToLiveWaiter(key, commands)) return true

    const queue = queues.get(key) ?? []
    queue.push(...commands)
    queues.set(key, queue)

    return false
  }

  const broadcastTheme = (theme: "dark" | "light") => {
    const cmd: BridgeCommand = { type: "setTheme", theme }

    for (const [folderKey, folderWaiters] of Array.from(waiters.entries())) {
      if (!hasOpenView(folderKey)) continue

      for (const [clientKey, waiter] of Array.from(folderWaiters.entries())) {
        folderWaiters.delete(clientKey)
        clearTimeout(waiter.timer)
        waiter.resolve([cmd])
      }

      if (folderWaiters.size === 0) waiters.delete(folderKey)
    }
  }

  const execute = (
    directory: string,
    command: BridgeCommandPayload,
    execOptions?: BridgeExecuteOptions,
  ): Promise<BridgeRpcResult> => {
    const serverID = execOptions?.serverID
    const key = normalizeBridgeScope(directory, serverID)

    if (!key) {
      return Promise.resolve({ ok: false, error: "Workspace directory is required" })
    }

    const connected = isConnected(key)

    if (!connected && !execOptions?.autoOpen) {
      return Promise.resolve({ ok: false, error: "VS Code is not connected for this workspace" })
    }

    if (!connected && execOptions?.autoOpen) {
      options.onActivate?.(directory, serverID)
    }

    const id = randomUUID()
    const timeoutMs = execOptions?.timeoutMs ?? (connected ? 8_000 : 25_000)

    return new Promise<BridgeRpcResult>((resolve) => {
      const timer = setTimeout(() => {
        pendingReplies.delete(id)
        const queued = queues.get(key)

        if (queued) {
          const remaining = queued.filter((item) => item.id !== id)

          if (remaining.length > 0) queues.set(key, remaining)
          if (remaining.length === 0) queues.delete(key)
        }

        resolve({ ok: false, error: `Timed out waiting for VS Code (${command.type})` })
      }, timeoutMs)

      const pending: PendingReply = serverID ? { serverID, timer, resolve } : { timer, resolve }
      pendingReplies.set(id, pending)
      enqueue(directory, [{ ...command, id }], serverID)
    })
  }

  const getState = (directory: string, serverID?: string) => {
    const key = normalizeBridgeScope(directory, serverID)
    const connected = isConnected(key)
    const snapshot = key ? (snapshots.get(key) ?? null) : null

    return {
      active: connected && snapshot !== null,
      connected,
      state: connected ? snapshot : null,
    }
  }

  const markFolderOpening = (directory: string, serverID?: string) => {
    const key = normalizeBridgeScope(directory, serverID)

    if (!key) return

    revokeFolderClients(key)
  }

  const markFolderClosed = (directory: string, serverID?: string) => {
    const key = normalizeBridgeScope(directory, serverID)

    if (!key) return

    revokeFolderClients(key)
    queues.delete(key)
  }

  const handlePoll = (auth: BridgeAuth, reqUrl: URL, res: http.ServerResponse) => {
    const serverID = reqUrl.searchParams.get("serverID") ?? undefined

    if (auth.kind === "remote" && serverID !== auth.serverID) {
      res.writeHead(403)
      res.end()

      return
    }

    const folderKey = normalizeBridgeScope(reqUrl.searchParams.get("folder") ?? "", serverID)
    const verdict = validateClient(folderKey, reqUrl)

    if (verdict === "gone") {
      res.writeHead(410)
      res.end()

      return
    }

    if (verdict === "closed") {
      res.writeHead(204)
      res.end()

      return
    }

    lastSeenAt.set(folderKey, Date.now())

    const queued = queues.get(folderKey)

    if (queued && queued.length > 0) {
      queues.delete(folderKey)
      writeJson(res, 200, { commands: queued })

      return
    }

    const clientKey = reqUrl.searchParams.get("clientId") || "__anon__"
    const folderWaiters = waiters.get(folderKey) ?? new Map<string, BridgeWaiter>()
    waiters.set(folderKey, folderWaiters)

    const prev = folderWaiters.get(clientKey)

    if (prev) {
      clearTimeout(prev.timer)
      prev.resolve([])
      folderWaiters.delete(clientKey)
    }

    const reply = (commands: readonly BridgeCommand[], gone?: boolean) => {
      if (res.writableEnded) return

      if (gone) {
        res.writeHead(410)
        res.end()

        return
      }

      if (commands.length === 0) {
        res.writeHead(204)
        res.end()

        return
      }

      writeJson(res, 200, { commands })
    }

    const timer = setTimeout(() => {
      const currentMap = waiters.get(folderKey)

      if (currentMap?.get(clientKey)?.timer === timer) {
        currentMap.delete(clientKey)

        if (currentMap.size === 0) waiters.delete(folderKey)
      }

      reply([])
    }, pollTimeoutMs)

    const waiter: BridgeWaiter = { timer, resolve: reply }
    folderWaiters.set(clientKey, waiter)

    res.once("close", () => {
      const currentMap = waiters.get(folderKey)

      if (currentMap?.get(clientKey) === waiter) {
        clearTimeout(timer)
        currentMap.delete(clientKey)

        if (currentMap.size === 0) waiters.delete(folderKey)
      }
    })
  }

  const handleReply = async (auth: BridgeAuth, req: http.IncomingMessage, res: http.ServerResponse) => {
    const raw = await readRequestBody(req)

    if (!raw) {
      writeJson(res, 400, { ok: false, error: "Invalid reply body" })

      return
    }

    const decoded = decodeReply(raw)

    if (Option.isNone(decoded)) {
      writeJson(res, 400, { ok: false, error: "Malformed reply payload" })

      return
    }

    const pending = pendingReplies.get(decoded.value.id)

    if (pending) {
      if (auth.kind === "remote" && pending.serverID !== auth.serverID) {
        res.writeHead(403)
        res.end()

        return
      }

      pendingReplies.delete(decoded.value.id)
      clearTimeout(pending.timer)
      pending.resolve(
        decoded.value.ok
          ? { ok: true, result: decoded.value.result ?? null }
          : { ok: false, error: decoded.value.error ?? "VS Code command failed" },
      )
    }

    writeJson(res, 200, { ok: true })
  }

  const handleStatePost = async (
    auth: BridgeAuth,
    req: http.IncomingMessage,
    reqUrl: URL,
    res: http.ServerResponse,
  ) => {
    const serverID = reqUrl.searchParams.get("serverID") ?? undefined

    if (auth.kind === "remote" && serverID !== auth.serverID) {
      res.writeHead(403)
      res.end()

      return
    }

    const raw = await readRequestBody(req)

    if (!raw) {
      writeJson(res, 400, { ok: false, error: "Invalid state body" })

      return
    }

    const decoded = decodeState(raw)

    if (Option.isNone(decoded)) {
      writeJson(res, 400, { ok: false, error: "Malformed state payload" })

      return
    }

    const key = normalizeBridgeScope(decoded.value.folder, serverID)
    const verdict = validateClient(key, reqUrl)

    if (verdict === "gone") {
      res.writeHead(410)
      res.end()

      return
    }

    if (key && verdict === "ok") {
      snapshots.set(key, decoded.value)
      lastSeenAt.set(key, Date.now())
    }

    writeJson(res, 200, { ok: true })
  }

  const handleRpc = async (auth: BridgeAuth, req: http.IncomingMessage, res: http.ServerResponse) => {
    const raw = await readRequestBody(req)

    if (!raw) {
      writeJson(res, 400, { ok: false, error: "Invalid RPC body" })

      return
    }

    const decoded = decodeRpcRequest(raw)

    if (Option.isNone(decoded)) {
      writeJson(res, 400, { ok: false, error: "Malformed RPC request" })

      return
    }

    const { directory, serverID, command, autoOpen, timeoutMs } = decoded.value

    if (auth.kind === "remote" && serverID !== auth.serverID) {
      writeJson(res, 403, { ok: false, error: "Bridge token is not authorized for the requested server scope" })

      return
    }

    const execOptions: BridgeExecuteOptions = {}

    if (serverID !== undefined) execOptions.serverID = serverID

    if (autoOpen !== undefined) execOptions.autoOpen = autoOpen

    if (timeoutMs !== undefined) execOptions.timeoutMs = timeoutMs

    const result = await execute(directory, command, execOptions)
    writeJson(res, 200, result)
  }

  const handleHttp = (req: http.IncomingMessage, res: http.ServerResponse): boolean => {
    const rawUrl = req.url ?? "/"

    if (!rawUrl.startsWith("/__pigu_bridge/")) return false

    const reqUrl = new URL(rawUrl, "http://127.0.0.1")
    const auth = resolveAuth(req, reqUrl)

    if (!auth) {
      res.writeHead(403)
      res.end()

      return true
    }

    if (req.method === "GET" && reqUrl.pathname === "/__pigu_bridge/poll") {
      handlePoll(auth, reqUrl, res)

      return true
    }

    if (req.method === "POST" && reqUrl.pathname === "/__pigu_bridge/reply") {
      void handleReply(auth, req, res)

      return true
    }

    if (req.method === "POST" && reqUrl.pathname === "/__pigu_bridge/state") {
      void handleStatePost(auth, req, reqUrl, res)

      return true
    }

    if (req.method === "GET" && reqUrl.pathname === "/__pigu_bridge/state") {
      const folder = reqUrl.searchParams.get("folder") ?? ""
      const serverID = reqUrl.searchParams.get("serverID") ?? undefined

      if (auth.kind === "remote" && serverID !== auth.serverID) {
        res.writeHead(403)
        res.end()

        return true
      }

      writeJson(res, 200, getState(folder, serverID))

      return true
    }

    if (req.method === "POST" && reqUrl.pathname === "/__pigu_bridge/rpc") {
      void handleRpc(auth, req, res)

      return true
    }

    res.writeHead(404)
    res.end()

    return true
  }

  const dispose = () => {
    for (const folderWaiters of waiters.values()) {
      for (const waiter of folderWaiters.values()) {
        clearTimeout(waiter.timer)
        waiter.resolve([])
      }
    }

    for (const pending of pendingReplies.values()) {
      clearTimeout(pending.timer)
      pending.resolve({ ok: false, error: "VS Code bridge closed" })
    }

    waiters.clear()
    pendingReplies.clear()
    queues.clear()
    snapshots.clear()
    lastSeenAt.clear()
    activeClients.clear()
    revokedClients.clear()
    minActivatedAt.clear()
    remoteTokens.clear()
    serverToToken.clear()
  }

  return {
    enqueue,
    tryDeliverNow,
    broadcastTheme,
    execute,
    getState,
    markFolderOpening,
    markFolderClosed,
    registerServerToken,
    revokeServerToken,
    handleHttp,
    dispose,
  }
}
