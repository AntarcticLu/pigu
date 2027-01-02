import { spawn } from "node:child_process"
import { createInterface } from "node:readline"

import { resolvePiguBinary } from "./binary.js"
import {
  addTurnUsage,
  emptyTurnUsage,
  mapServerEventToStreamEvent,
  tryParseStructuredJson,
} from "./client.js"
import { isJsonObject } from "./types.js"
import type {
  AgentInfo,
  AgentUpsertInput,
  JsonObject,
  JsonValue,
  ModelInfo,
  ModelRef,
  PermissionHandlerDecision,
  PermissionReplyDecision,
  PermissionRequest,
  PermissionRequestHandler,
  PiguAskResult,
  PiguStreamEvent,
  ProviderInfo,
  RpcSpawnOptions,
  SdkProviderConfigInput,
  SdkToolCallReply,
  SdkToolHandler,
  SdkToolRegistration,
  SdkToolSpec,
  ServerEvent,
  SessionCreateInput,
  SessionInfo,
  SessionMessage,
  SessionPromptInput,
  SessionUpdateInput,
  StreamToolRecord,
  TurnUsage,
} from "./types.js"

interface PendingRpc {
  readonly resolve: (value: JsonValue) => void
  readonly reject: (err: Error) => void
  readonly timer: ReturnType<typeof setTimeout>
}

export interface PiguRpcClient {
  call<T = JsonValue>(method: string, params?: JsonObject): Promise<T>
  initialize(): Promise<JsonObject>
  ping(): Promise<boolean>
  readonly providers: {
    list(): Promise<ReadonlyArray<ProviderInfo>>
    configure(input: SdkProviderConfigInput): Promise<ProviderInfo>
    remove(id: string): Promise<boolean>
  }
  readonly config: {
    get(): Promise<JsonObject>
    update(patch: JsonObject): Promise<JsonObject>
  }
  readonly models: {
    list(types?: ReadonlyArray<string>): Promise<ReadonlyArray<ModelInfo>>
    default(): Promise<ModelRef | null>
  }
  readonly agents: {
    list(): Promise<ReadonlyArray<AgentInfo>>
    get(id: string): Promise<AgentInfo>
    register(input: AgentUpsertInput): Promise<AgentInfo>
    remove(id: string): Promise<void>
  }
  readonly tools: {
    list(): Promise<ReadonlyArray<SdkToolSpec>>
    register<TInput = JsonValue, TOutput = JsonValue | void>(
      tool: SdkToolRegistration<TInput, TOutput>,
    ): Promise<{ readonly name: string; readonly unregister: () => Promise<void> }>
    unregister(name: string): Promise<void>
    reply(callID: string, reply: SdkToolCallReply): Promise<void>
  }
  readonly sessions: {
    create(input?: SessionCreateInput): Promise<SessionInfo>
    get(sessionID: string): Promise<SessionInfo>
    list(options?: {
      readonly limit?: number
      readonly offset?: number
      readonly search?: string
      readonly namespace?: string
      readonly directory?: string
      readonly roots?: boolean
      readonly archived?: boolean
    }): Promise<{
      readonly sessions: ReadonlyArray<SessionInfo>
      readonly hasMore: boolean
    }>
    update(sessionID: string, patch: SessionUpdateInput): Promise<SessionInfo>
    delete(sessionID: string): Promise<void>
    messages(sessionID: string, options?: { readonly limit?: number; readonly offset?: number }): Promise<ReadonlyArray<SessionMessage>>
    prompt(sessionID: string, input: string | SessionPromptInput): Promise<{ readonly id: string; readonly sessionID: string }>
    wait(sessionID: string): Promise<void>
    interrupt(sessionID: string): Promise<void>
    switchAgent(sessionID: string, agent: string): Promise<void>
    switchModel(sessionID: string, model: ModelRef): Promise<void>
    fork(sessionID: string, before?: string): Promise<SessionInfo>
    revertStage(sessionID: string, messageID: string, files?: boolean): Promise<JsonObject>
    revertClear(sessionID: string): Promise<void>
    revertCommit(sessionID: string): Promise<void>
    generate(sessionID: string, prompt: string, system?: string): Promise<string>
    move(sessionID: string, directory: string): Promise<SessionInfo>
    stream(
      sessionID: string,
      input: string | SessionPromptInput,
      options?: { readonly signal?: AbortSignal },
    ): AsyncGenerator<PiguStreamEvent, void, void>
    ask(
      sessionID: string,
      input: string | SessionPromptInput,
      options?: { readonly signal?: AbortSignal },
    ): Promise<PiguAskResult>
  }
  readonly memory: {
    snapshot(input?: {
      readonly scope?: "global" | "project"
      readonly directory?: string
      readonly namespace?: string
    }): Promise<JsonObject>
    upsert(input: {
      readonly id?: string
      readonly scope: "global" | "project"
      readonly directory?: string
      readonly title: string
      readonly content: string
      readonly category?: string
      readonly tags?: ReadonlyArray<string>
      readonly enabled?: boolean
      readonly pinned?: boolean
      readonly namespace?: string
    }): Promise<JsonObject>
    toggle(input: {
      readonly id: string
      readonly enabled?: boolean
      readonly pinned?: boolean
      readonly namespace?: string
    }): Promise<JsonObject>
    remove(id: string, options?: { readonly namespace?: string }): Promise<boolean>
  }
  readonly skills: {
    list(directory?: string): Promise<ReadonlyArray<JsonObject>>
  }
  readonly mcp: {
    list(): Promise<ReadonlyArray<JsonObject>>
    add(name: string, config: JsonObject): Promise<JsonObject>
    remove(name: string): Promise<void>
    connect(name: string): Promise<void>
    disconnect(name: string): Promise<void>
    resources(): Promise<JsonObject>
  }
  readonly websearch: {
    providers(): Promise<ReadonlyArray<JsonObject>>
    search(query: string, limit?: number): Promise<JsonObject>
  }
  readonly fs: {
    list(path?: string): Promise<ReadonlyArray<JsonObject>>
    find(query: string, type?: "file" | "text"): Promise<ReadonlyArray<JsonObject>>
    read(path: string): Promise<string>
    write(path: string, content: string): Promise<JsonObject>
  }
  readonly vcs: {
    status(): Promise<ReadonlyArray<JsonObject>>
    branches(): Promise<ReadonlyArray<string>>
    diff(): Promise<ReadonlyArray<JsonObject>>
  }
  readonly permissions: {
    list(sessionID?: string): Promise<ReadonlyArray<PermissionRequest>>
    reply(
      sessionID: string,
      requestID: string,
      decision: PermissionReplyDecision,
      message?: string,
    ): Promise<void>
    onRequest(handler: PermissionRequestHandler): () => void
  }
  onEvent(listener: (event: ServerEvent) => void): () => void
  close(): Promise<void>
  readonly [Symbol.asyncDispose]: () => Promise<void>
}

export async function spawnPiguRpc(options: RpcSpawnOptions = {}): Promise<PiguRpcClient> {
  const bin = await resolvePiguBinary({
    bin: options.bin,
    autoDownload: options.autoDownload,
    downloadBaseUrl: options.downloadBaseUrl,
    version: options.version,
  })
  const args = ["rpc"]
  if (options.directory) args.push("--dir", options.directory)
  if (options.dataDir) args.push("--data-dir", options.dataDir)
  if (options.configDir) args.push("--config-dir", options.configDir)
  if (options.autoApprove) args.push("--auto-approve")
  if (options.toolProfile) args.push("--tool-profile", options.toolProfile)
  if (options.namespace) args.push("--namespace", options.namespace)

  const env: NodeJS.ProcessEnv = { ...process.env, ...options.env }
  if (options.configDir) env.PIGU_CONFIG_DIR = options.configDir

  const child = spawn(bin, args, {
    stdio: ["pipe", "pipe", "pipe"],
    env,
    cwd: options.directory,
  })

  if (!child.stdin || !child.stdout) {
    child.kill()
    throw new Error("Failed to open stdio pipes for `pigu rpc`")
  }

  const requestTimeoutMs = options.requestTimeoutMs ?? 120_000
  const pending = new Map<number, PendingRpc>()
  const eventListeners = new Set<(event: ServerEvent) => void>()
  const toolHandlers = new Map<string, SdkToolHandler<JsonValue, JsonValue | void>>()
  const permissionHandlers = new Set<PermissionRequestHandler>()
  const closeAbort = new AbortController()
  let nextId = 1
  let subscribed = false
  let closed = false
  let stderrTail = ""

  child.stderr?.on("data", (chunk: Buffer) => {
    stderrTail = (stderrTail + chunk.toString("utf8")).slice(-4096)
  })

  const rl = createInterface({ input: child.stdout, crlfDelay: Infinity })
  rl.on("line", (line) => {
    const trimmed = line.trim()
    if (!trimmed) return
    let msg: JsonObject
    try {
      const parsed = JSON.parse(trimmed) as JsonValue
      if (!isJsonObject(parsed)) return
      msg = parsed
    } catch {
      return
    }

    if (typeof msg.id === "number") {
      const waiter = pending.get(msg.id)
      if (!waiter) return
      pending.delete(msg.id)
      clearTimeout(waiter.timer)
      const errObj = msg.error
      if (isJsonObject(errObj)) {
        const message = typeof errObj.message === "string" ? errObj.message : "JSON-RPC error"
        waiter.reject(new Error(message))
        return
      }
      waiter.resolve(msg.result ?? null)
      return
    }

    if (msg.method === "event" && isJsonObject(msg.params)) {
      const event = msg.params as unknown as ServerEvent
      if (event.type === "sdk.tool.requested") {
        void handleRpcToolCall(event)
      }
      if (event.type === "permission.asked") {
        void handleRpcPermission(event)
      }
      for (const listener of eventListeners) {
        listener(event)
      }
    }
  })

  child.on("exit", (code, signal) => {
    closed = true
    closeAbort.abort()
    const reason = new Error(
      `pigu rpc exited unexpectedly (code=${String(code)}, signal=${String(signal)})${stderrTail ? `: ${stderrTail.trim()}` : ""}`,
    )
    for (const waiter of pending.values()) {
      clearTimeout(waiter.timer)
      waiter.reject(reason)
    }
    pending.clear()
  })

  function call<T = JsonValue>(method: string, params?: JsonObject): Promise<T> {
    if (closed || !child.stdin?.writable) {
      return Promise.reject(new Error("pigu rpc process is closed"))
    }
    const id = nextId++
    const frame = JSON.stringify({
      jsonrpc: "2.0",
      id,
      method,
      params: params ?? {},
    })
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id)
        reject(new Error(`pigu rpc request \`${method}\` timed out after ${requestTimeoutMs}ms`))
      }, requestTimeoutMs)
      pending.set(id, {
        resolve: (value) => resolve(value as T),
        reject,
        timer,
      })
      child.stdin?.write(`${frame}\n`)
    })
  }

  async function ensureSubscribed(): Promise<void> {
    if (subscribed) return
    subscribed = true
    await call("events.subscribe", {})
  }

  async function handleRpcToolCall(event: ServerEvent): Promise<void> {
    const callID = typeof event.data.callID === "string" ? event.data.callID : ""
    const name = typeof event.data.name === "string" ? event.data.name : ""
    const sessionID = typeof event.data.sessionID === "string" ? event.data.sessionID : ""
    if (!callID || !name) return
    const handler = toolHandlers.get(name)
    if (!handler) return
    try {
      const toolInput = event.data.input ?? null
      await options.hooks?.onToolCall?.({
        sessionID,
        callID,
        name,
        input: toolInput,
      })
      const result = await handler(toolInput, {
        callID,
        sessionID,
        name,
        signal: closeAbort.signal,
      })
      await call("tool.reply", {
        callID,
        output: result === undefined ? "OK" : result,
      })
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err)
      await call("tool.reply", { callID, error: message }).catch(() => undefined)
    }
  }

  async function handleRpcPermission(event: ServerEvent): Promise<void> {
    if (permissionHandlers.size === 0) return
    const id = typeof event.data.id === "string" ? event.data.id : ""
    const sessionID = typeof event.data.sessionID === "string" ? event.data.sessionID : ""
    if (!id || !sessionID) return
    const handler = permissionHandlers.values().next().value
    if (!handler) return
    try {
      const raw = await handler(event.data as unknown as PermissionRequest)
      const resolved: PermissionHandlerDecision =
        typeof raw === "string" ? { decision: raw } : raw
      await call("permission.reply", {
        sessionID,
        requestID: id,
        decision: resolved.decision,
        message: resolved.message,
      })
    } catch {
      // Allow caller to reply manually if handler fails.
    }
  }

  async function* streamSession(
    sessionID: string,
    input: string | SessionPromptInput,
    streamOptions?: { readonly signal?: AbortSignal },
  ): AsyncGenerator<PiguStreamEvent, void, void> {
    await ensureSubscribed()
    const queue: PiguStreamEvent[] = []
    let notify: (() => void) | null = null
    let done = false

    const push = (item: PiguStreamEvent) => {
      queue.push(item)
      if (item.type === "completed" || item.type === "failed" || item.type === "interrupted") {
        done = true
      }
      notify?.()
      notify = null
    }

    const unsubscribe = (event: ServerEvent) => {
      if (event.data.sessionID !== sessionID) return
      const mapped = mapServerEventToStreamEvent(sessionID, event)
      if (mapped) push(mapped)
    }
    eventListeners.add(unsubscribe)

    const onAbort = () => {
      done = true
      notify?.()
      notify = null
    }
    streamOptions?.signal?.addEventListener("abort", onAbort, { once: true })

    try {
      const initial: SessionPromptInput = typeof input === "string" ? { text: input } : input
      const hooked = await options.hooks?.beforePrompt?.({ sessionID, input: initial })
      const payload = hooked ?? initial
      await call("session.prompt", {
        sessionID,
        text: payload.text,
        id: payload.id,
        files: payload.files as unknown as JsonValue,
        skills: payload.skills as unknown as JsonValue,
        reasoningEffort: payload.reasoningEffort,
        responseFormat: payload.responseFormat as unknown as JsonValue,
        delivery: payload.delivery,
        resume: payload.resume,
        metadata: payload.metadata,
      })

      while (true) {
        if (queue.length > 0) {
          const item = queue.shift()
          if (item) {
            yield item
            if (item.type === "completed" || item.type === "failed" || item.type === "interrupted") {
              break
            }
          }
          continue
        }
        if (done) break
        await new Promise<void>((resolve) => {
          notify = resolve
        })
      }
    } finally {
      eventListeners.delete(unsubscribe)
      streamOptions?.signal?.removeEventListener("abort", onAbort)
    }
  }

  async function askSession(
    sessionID: string,
    input: string | SessionPromptInput,
    askOptions?: { readonly signal?: AbortSignal },
  ): Promise<PiguAskResult> {
    let text = ""
    let reasoning = ""
    let outcome: "succeeded" | "failed" | "interrupted" = "succeeded"
    let error: string | undefined
    let usage: TurnUsage = emptyTurnUsage()
    const toolsByCall = new Map<string, StreamToolRecord>()
    const anonymousTools: StreamToolRecord[] = []

    for await (const item of streamSession(sessionID, input, askOptions)) {
      if (item.type === "text") {
        text += item.delta
        continue
      }
      if (item.type === "reasoning") {
        reasoning += item.delta
        continue
      }
      if (item.type === "usage") {
        usage = addTurnUsage(usage, item.usage)
        continue
      }
      if (item.type === "tool_called") {
        const record: StreamToolRecord = { callID: item.callID, name: item.name, input: item.input }
        if (item.callID) toolsByCall.set(item.callID, record)
        else anonymousTools.push(record)
        continue
      }
      if (item.type === "tool_success") {
        const existing = item.callID ? toolsByCall.get(item.callID) : undefined
        const updated: StreamToolRecord = {
          callID: item.callID,
          name: item.name || existing?.name || "",
          input: existing?.input,
          output: item.output,
        }
        if (item.callID) toolsByCall.set(item.callID, updated)
        else anonymousTools.push(updated)
        continue
      }
      if (item.type === "tool_failed") {
        const existing = item.callID ? toolsByCall.get(item.callID) : undefined
        const updated: StreamToolRecord = {
          callID: item.callID,
          name: item.name || existing?.name || "",
          input: existing?.input,
          error: item.error,
        }
        if (item.callID) toolsByCall.set(item.callID, updated)
        else anonymousTools.push(updated)
        continue
      }
      if (item.type === "completed") {
        if (item.usage && item.usage.total > 0) usage = item.usage
        continue
      }
      if (item.type === "failed") {
        outcome = "failed"
        error = item.message
        if (item.usage && item.usage.total > 0) usage = item.usage
        continue
      }
      if (item.type === "interrupted") {
        outcome = "interrupted"
        if (item.usage && item.usage.total > 0) usage = item.usage
      }
    }

    const result: PiguAskResult = {
      sessionID,
      text,
      reasoning,
      toolCalls: [...toolsByCall.values(), ...anonymousTools],
      usage,
      json: tryParseStructuredJson(text),
      outcome,
      error,
    }
    await options.hooks?.afterTurn?.(result)
    return result
  }

  async function close(): Promise<void> {
    if (closed) return
    try {
      await call("shutdown", {})
    } catch {
      // Child may already be exiting.
    }
    closed = true
    closeAbort.abort()
    rl.close()
    child.stdin?.end()
    await new Promise<void>((resolve) => {
      if (child.exitCode !== null || child.killed) {
        resolve()
        return
      }
      const killTimer = setTimeout(() => {
        child.kill()
        resolve()
      }, 2_000)
      child.once("exit", () => {
        clearTimeout(killTimer)
        resolve()
      })
    })
  }

  await call("initialize", {})
  if (options.providers?.length) {
    try {
      for (const providerCfg of options.providers) {
        await call("provider.configure", providerCfg as unknown as JsonObject)
      }
    } catch (err) {
      await close()
      throw err
    }
  }

  return {
    call,
    initialize: () => call<JsonObject>("initialize", {}),
    ping: async () => (await call<{ readonly ok: boolean }>("ping", {})).ok,
    providers: {
      list: async () =>
        (await call<{ readonly providers: ReadonlyArray<ProviderInfo> }>("provider.list", {})).providers,
      configure: async (input) =>
        (
          await call<{ readonly provider: ProviderInfo }>(
            "provider.configure",
            input as unknown as JsonObject,
          )
        ).provider,
      remove: async (id) => (await call<{ readonly removed: boolean }>("provider.remove", { id })).removed,
    },
    config: {
      get: () => call<JsonObject>("config.get", {}),
      update: (patch) => call<JsonObject>("config.update", { patch }),
    },
    models: {
      list: async (types) =>
        (
          await call<{ readonly models: ReadonlyArray<ModelInfo> }>(
            "model.list",
            types ? { types } : {},
          )
        ).models,
      default: async () =>
        (await call<{ readonly model: ModelRef | null }>("model.default", {})).model,
    },
    agents: {
      list: async () =>
        (await call<{ readonly agents: ReadonlyArray<AgentInfo> }>("agent.list", {})).agents,
      get: async (id) =>
        (await call<{ readonly agent: AgentInfo }>("agent.get", { id })).agent,
      register: async (input) =>
        (await call<{ readonly agent: AgentInfo }>("agent.register", input as unknown as JsonObject)).agent,
      remove: async (id) => {
        await call("agent.remove", { id })
      },
    },
    tools: {
      list: async () =>
        (await call<{ readonly tools: ReadonlyArray<SdkToolSpec> }>("tool.list", {})).tools,
      register: async <TInput = JsonValue, TOutput = JsonValue | void>(
        tool: SdkToolRegistration<TInput, TOutput>,
      ) => {
        await ensureSubscribed()
        toolHandlers.set(tool.name, tool.execute as unknown as SdkToolHandler<JsonValue, JsonValue | void>)
        await call("tool.register", {
          name: tool.name,
          description: tool.description,
          parameters: tool.parameters ?? { type: "object", properties: {} },
          sessionID: tool.sessionID,
          timeoutMs: tool.timeoutMs,
        })
        return {
          name: tool.name,
          unregister: async () => {
            toolHandlers.delete(tool.name)
            await call("tool.unregister", { name: tool.name })
          },
        }
      },
      unregister: async (name) => {
        toolHandlers.delete(name)
        await call("tool.unregister", { name })
      },
      reply: async (callID, reply) => {
        await call("tool.reply", {
          callID,
          output: reply.output,
          content: reply.content,
          metadata: reply.metadata,
          error: reply.error,
        })
      },
    },
    sessions: {
      create: async (input) => {
        const location =
          input?.location ?? (input?.directory ? { directory: input.directory } : undefined)
        const res = await call<{ readonly session: SessionInfo }>("session.create", {
          id: input?.id,
          parentID: input?.parentID,
          namespace: input?.namespace,
          toolProfile: input?.toolProfile,
          allowedTools: input?.allowedTools as unknown as JsonValue,
          disabledTools: input?.disabledTools as unknown as JsonValue,
          responseFormat: input?.responseFormat as unknown as JsonValue,
          location: location as unknown as JsonValue,
          title: input?.title,
          agent: input?.agent,
          model: input?.model as unknown as JsonValue,
          system: input?.system,
          metadata: input?.metadata,
          permissions: input?.permissions as unknown as JsonValue,
        })
        return res.session
      },
      get: async (sessionID) =>
        (await call<{ readonly session: SessionInfo }>("session.get", { sessionID })).session,
      list: (listOptions) =>
        call<{ readonly sessions: ReadonlyArray<SessionInfo>; readonly hasMore: boolean }>(
          "session.list",
          (listOptions ?? {}) as unknown as JsonObject,
        ),
      update: async (sessionID, patch) =>
        (
          await call<{ readonly session: SessionInfo }>("session.update", {
            sessionID,
            ...(patch as unknown as JsonObject),
          })
        ).session,
      delete: async (sessionID) => {
        await call("session.delete", { sessionID })
      },
      messages: async (sessionID, msgOptions) =>
        (
          await call<{ readonly messages: ReadonlyArray<SessionMessage> }>("session.messages", {
            sessionID,
            limit: msgOptions?.limit,
            offset: msgOptions?.offset,
          })
        ).messages,
      prompt: async (sessionID, input) => {
        const initial: SessionPromptInput = typeof input === "string" ? { text: input } : input
        const hooked = await options.hooks?.beforePrompt?.({ sessionID, input: initial })
        const payload = hooked ?? initial
        return call<{ readonly id: string; readonly sessionID: string }>("session.prompt", {
          sessionID,
          text: payload.text,
          id: payload.id,
          files: payload.files as unknown as JsonValue,
          skills: payload.skills as unknown as JsonValue,
          reasoningEffort: payload.reasoningEffort,
          responseFormat: payload.responseFormat as unknown as JsonValue,
          delivery: payload.delivery,
          resume: payload.resume,
          metadata: payload.metadata,
        })
      },
      wait: async (sessionID) => {
        await call("session.wait", { sessionID })
      },
      interrupt: async (sessionID) => {
        await call("session.interrupt", { sessionID })
      },
      switchAgent: async (sessionID, agent) => {
        await call("session.switch_agent", { sessionID, agent })
      },
      switchModel: async (sessionID, model) => {
        await call("session.switch_model", {
          sessionID,
          model: model as unknown as JsonValue,
        })
      },
      fork: async (sessionID, before) =>
        (
          await call<{ readonly session: SessionInfo }>(
            "session.fork",
            before ? { sessionID, before } : { sessionID },
          )
        ).session,
      revertStage: async (sessionID, messageID, files) =>
        (
          await call<{ readonly revert: JsonObject }>("session.revert_stage", {
            sessionID,
            messageID,
            files,
          })
        ).revert,
      revertClear: async (sessionID) => {
        await call("session.revert_clear", { sessionID })
      },
      revertCommit: async (sessionID) => {
        await call("session.revert_commit", { sessionID })
      },
      generate: async (sessionID, prompt, system) =>
        (
          await call<{ readonly text: string }>(
            "session.generate",
            system ? { sessionID, prompt, system } : { sessionID, prompt },
          )
        ).text,
      move: async (sessionID, directory) =>
        (await call<{ readonly session: SessionInfo }>("session.move", { sessionID, directory })).session,
      stream: streamSession,
      ask: askSession,
    },
    memory: {
      snapshot: (input) => call<JsonObject>("memory.snapshot", (input ?? {}) as unknown as JsonObject),
      upsert: (input) => call<JsonObject>("memory.upsert", input as unknown as JsonObject),
      toggle: (input) => call<JsonObject>("memory.toggle", input as unknown as JsonObject),
      remove: async (id, removeOptions) =>
        (
          await call<{ readonly removed: boolean }>(
            "memory.remove",
            removeOptions?.namespace ? { id, namespace: removeOptions.namespace } : { id },
          )
        ).removed,
    },
    skills: {
      list: async (directory) =>
        (
          await call<{ readonly skills: ReadonlyArray<JsonObject> }>(
            "skill.list",
            directory ? { directory } : {},
          )
        ).skills,
    },
    mcp: {
      list: async () =>
        (await call<{ readonly servers: ReadonlyArray<JsonObject> }>("mcp.list", {})).servers,
      add: (name, config) => call<JsonObject>("mcp.add", { name, config }),
      remove: async (name) => {
        await call("mcp.remove", { name })
      },
      connect: async (name) => {
        await call("mcp.connect", { name })
      },
      disconnect: async (name) => {
        await call("mcp.disconnect", { name })
      },
      resources: () => call<JsonObject>("mcp.resources", {}),
    },
    websearch: {
      providers: async () =>
        (await call<{ readonly providers: ReadonlyArray<JsonObject> }>("websearch.providers", {})).providers,
      search: (query, limit) =>
        call<JsonObject>("websearch.search", limit !== undefined ? { query, limit } : { query }),
    },
    fs: {
      list: async (dirPath) =>
        (
          await call<{ readonly entries: ReadonlyArray<JsonObject> }>(
            "fs.list",
            dirPath ? { path: dirPath } : {},
          )
        ).entries,
      find: async (query, type) =>
        (
          await call<{ readonly entries: ReadonlyArray<JsonObject> }>(
            "fs.find",
            type ? { query, type } : { query },
          )
        ).entries,
      read: async (filePath) =>
        (await call<{ readonly content: string }>("fs.read", { path: filePath })).content,
      write: (filePath, content) => call<JsonObject>("fs.write", { path: filePath, content }),
    },
    vcs: {
      status: async () =>
        (await call<{ readonly files: ReadonlyArray<JsonObject> }>("vcs.status", {})).files,
      branches: async () =>
        (await call<{ readonly branches: ReadonlyArray<string> }>("vcs.branches", {})).branches,
      diff: async () =>
        (await call<{ readonly files: ReadonlyArray<JsonObject> }>("vcs.diff", {})).files,
    },
    permissions: {
      list: async (sessionID) =>
        (
          await call<{ readonly requests: ReadonlyArray<PermissionRequest> }>(
            "permission.list",
            sessionID ? { sessionID } : {},
          )
        ).requests,
      reply: async (sessionID, requestID, decision, message) => {
        await call("permission.reply", { sessionID, requestID, decision, message })
      },
      onRequest: (handler) => {
        permissionHandlers.add(handler)
        void ensureSubscribed()
        return () => {
          permissionHandlers.delete(handler)
        }
      },
    },
    onEvent: (listener) => {
      eventListeners.add(listener)
      void ensureSubscribed()
      return () => {
        eventListeners.delete(listener)
      }
    },
    close,
    [Symbol.asyncDispose]: close,
  }
}
