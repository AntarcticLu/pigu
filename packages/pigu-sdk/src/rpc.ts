import { spawn } from "node:child_process"
import { createInterface } from "node:readline"

import { mapServerEventToStreamEvent } from "./client.js"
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
    list(options?: { readonly limit?: number; readonly offset?: number; readonly search?: string }): Promise<{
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
  const bin = options.bin ?? process.env.PIGU_BIN ?? "pigu"
  const args = ["rpc"]
  if (options.directory) args.push("--dir", options.directory)
  if (options.dataDir) args.push("--data-dir", options.dataDir)
  if (options.autoApprove) args.push("--auto-approve")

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
      const result = await handler(event.data.input ?? null, {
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
      const payload: SessionPromptInput = typeof input === "string" ? { text: input } : input
      await call("session.prompt", {
        sessionID,
        text: payload.text,
        id: payload.id,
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
          name: item.name,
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
          name: item.name,
          input: existing?.input,
          error: item.error,
        }
        if (item.callID) toolsByCall.set(item.callID, updated)
        else anonymousTools.push(updated)
        continue
      }
      if (item.type === "failed") {
        outcome = "failed"
        error = item.message
        continue
      }
      if (item.type === "interrupted") {
        outcome = "interrupted"
      }
    }

    return {
      sessionID,
      text,
      reasoning,
      toolCalls: [...toolsByCall.values(), ...anonymousTools],
      outcome,
      error,
    }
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

  return {
    call,
    initialize: () => call<JsonObject>("initialize", {}),
    ping: async () => (await call<{ readonly ok: boolean }>("ping", {})).ok,
    providers: {
      list: async () =>
        (await call<{ readonly providers: ReadonlyArray<ProviderInfo> }>("provider.list", {})).providers,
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
      prompt: (sessionID, input) => {
        const payload: SessionPromptInput = typeof input === "string" ? { text: input } : input
        return call<{ readonly id: string; readonly sessionID: string }>("session.prompt", {
          sessionID,
          text: payload.text,
          id: payload.id,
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
      stream: streamSession,
      ask: askSession,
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
