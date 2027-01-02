import type {
  AgentInfo,
  AgentUpsertInput,
  FormInfo,
  JsonObject,
  JsonValue,
  ModelInfo,
  ModelRef,
  PermissionHandlerDecision,
  PermissionReplyDecision,
  PermissionRequest,
  PermissionRequestHandler,
  PiguAskResult,
  PiguClientOptions,
  PiguStreamEvent,
  ProviderInfo,
  SdkProviderConfigInput,
  SdkToolCallReply,
  SdkToolCallRequest,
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
import { isJsonObject, PiguApiError } from "./types.js"

interface RegisteredToolEntry {
  readonly spec: SdkToolSpec
  readonly execute: SdkToolHandler<JsonValue, JsonValue | void>
}

export interface RegisteredToolHandle {
  readonly name: string
  readonly unregister: () => Promise<void>
  readonly [Symbol.asyncDispose]: () => Promise<void>
}

export interface PiguClient {
  readonly baseUrl: string
  readonly ownerID: string
  health(): Promise<JsonObject>
  info(): Promise<JsonObject>
  openapi(): Promise<JsonObject>
  readonly providers: {
    list(): Promise<ReadonlyArray<ProviderInfo>>
    get(providerID: string): Promise<ProviderInfo>
    configure(input: SdkProviderConfigInput): Promise<ProviderInfo>
    remove(providerID: string): Promise<void>
  }
  readonly config: {
    get(): Promise<JsonValue>
    update(patch: JsonObject): Promise<void>
  }
  readonly credentials: {
    list(): Promise<ReadonlyArray<JsonObject>>
    create(input: {
      readonly id?: string
      readonly integrationID: string
      readonly label?: string
      readonly value: JsonObject
    }): Promise<JsonObject>
    connectKey(
      integrationID: string,
      input: { readonly key: string; readonly label?: string; readonly metadata?: JsonObject },
    ): Promise<void>
    remove(credentialID: string): Promise<void>
  }
  readonly models: {
    list(types?: ReadonlyArray<string>): Promise<ReadonlyArray<ModelInfo>>
    default(): Promise<ModelInfo | null>
  }
  readonly agents: {
    list(): Promise<ReadonlyArray<AgentInfo>>
    get(agentID: string): Promise<AgentInfo>
    register(input: AgentUpsertInput): Promise<AgentInfo>
    remove(agentID: string): Promise<void>
  }
  readonly tools: {
    list(): Promise<ReadonlyArray<SdkToolSpec>>
    register<TInput = JsonValue, TOutput = JsonValue | void>(
      tool: SdkToolRegistration<TInput, TOutput>,
    ): Promise<RegisteredToolHandle>
    unregister(name: string): Promise<void>
    unregisterAll(): Promise<ReadonlyArray<string>>
    pendingCalls(filter?: { readonly sessionID?: string }): Promise<ReadonlyArray<SdkToolCallRequest>>
    reply(callID: string, reply: SdkToolCallReply): Promise<void>
  }
  readonly sessions: {
    create(input?: SessionCreateInput): Promise<SessionInfo>
    get(sessionID: string): Promise<SessionInfo>
    list(options?: {
      readonly project?: string
      readonly namespace?: string
      readonly directory?: string
      readonly roots?: boolean
      readonly search?: string
      readonly archived?: boolean
      readonly limit?: number
      readonly cursor?: string
    }): Promise<{ readonly data: ReadonlyArray<SessionInfo>; readonly nextCursor?: string }>
    update(sessionID: string, patch: SessionUpdateInput): Promise<void>
    delete(sessionID: string): Promise<void>
    messages(
      sessionID: string,
      options?: { readonly limit?: number; readonly cursor?: string },
    ): Promise<ReadonlyArray<SessionMessage>>
    prompt(sessionID: string, input: string | SessionPromptInput): Promise<{ readonly id: string }>
    wait(sessionID: string): Promise<void>
    interrupt(sessionID: string): Promise<void>
    compact(sessionID: string, input?: { readonly model?: ModelRef; readonly prompt?: string }): Promise<JsonObject>
    switchAgent(sessionID: string, agentID: string): Promise<void>
    switchModel(sessionID: string, model: ModelRef): Promise<void>
    diff(sessionID: string): Promise<ReadonlyArray<JsonObject>>
    fork(sessionID: string, before?: string): Promise<SessionInfo>
    revertStage(sessionID: string, messageID: string, files?: boolean): Promise<JsonObject>
    revertClear(sessionID: string): Promise<void>
    revertCommit(sessionID: string): Promise<void>
    command(sessionID: string, name: string, args?: string): Promise<void>
    shell(sessionID: string, command: string): Promise<JsonObject>
    move(sessionID: string, directory: string): Promise<void>
    generate(sessionID: string, prompt: string): Promise<JsonObject>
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
  readonly forms: {
    list(sessionID?: string): Promise<ReadonlyArray<FormInfo>>
    reply(sessionID: string, formID: string, answers: JsonValue): Promise<void>
    cancel(sessionID: string, formID: string): Promise<void>
  }
  readonly mcp: {
    list(): Promise<JsonObject>
    add(name: string, config: JsonObject): Promise<JsonObject>
    remove(name: string): Promise<void>
    connect(name: string): Promise<void>
    disconnect(name: string): Promise<void>
    resources(): Promise<JsonObject>
  }
  readonly skills: {
    list(directory?: string): Promise<ReadonlyArray<JsonObject>>
    attach(
      sessionID: string,
      skill: { readonly name: string; readonly text?: string; readonly id?: string },
    ): Promise<void>
  }
  readonly fs: {
    list(path?: string): Promise<ReadonlyArray<JsonObject>>
    find(query: string, type?: "file" | "text"): Promise<ReadonlyArray<JsonObject>>
    read(path: string): Promise<string>
    write(path: string, content: string): Promise<JsonObject>
  }
  readonly vcs: {
    status(): Promise<ReadonlyArray<JsonObject>>
    branches(): Promise<ReadonlyArray<JsonObject>>
    diff(): Promise<ReadonlyArray<JsonObject>>
    init(): Promise<JsonObject>
  }
  readonly memory: {
    rpc(method: string, params?: JsonObject): Promise<JsonValue>
    snapshot(input?: {
      readonly scope?: "global" | "project"
      readonly directory?: string
      readonly includeAllProjects?: boolean
      readonly namespace?: string
    }): Promise<JsonObject>
    upsert(input: {
      readonly id?: string
      readonly scope: "global" | "project"
      readonly directory?: string
      readonly fileName?: string
      readonly title: string
      readonly description?: string
      readonly content: string
      readonly category?: "preference" | "architecture" | "convention" | "reference" | "context"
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
  readonly swarm: {
    rpc(method: string, params?: JsonObject): Promise<JsonValue>
    snapshot(sessionID?: string): Promise<JsonObject>
    post(input: JsonObject): Promise<JsonObject>
    addMember(input: JsonObject): Promise<JsonObject>
    removeMember(input: JsonObject): Promise<JsonObject>
    stopAll(sessionID: string): Promise<JsonValue>
  }
  readonly subagent: {
    rpc(method: string, params?: JsonObject): Promise<JsonValue>
    snapshot(): Promise<JsonObject>
    setModel(input: JsonObject): Promise<JsonValue>
    setEnabled(input: JsonObject): Promise<JsonValue>
  }
  readonly websearch: {
    providers(): Promise<ReadonlyArray<JsonObject>>
    search(query: string, options?: JsonObject): Promise<JsonObject>
  }
  readonly mobile: {
    listRobots(): Promise<ReadonlyArray<JsonObject>>
    importRobot(code: string): Promise<JsonObject>
    settings(): Promise<JsonObject>
  }
  readonly events: {
    subscribe(options?: {
      readonly types?: ReadonlyArray<string>
      readonly signal?: AbortSignal
    }): AsyncGenerator<ServerEvent, void, void>
  }
  close(): Promise<void>
  readonly [Symbol.asyncDispose]: () => Promise<void>
}

export function createPiguClient(options: PiguClientOptions): PiguClient {
  const baseUrl = options.baseUrl.replace(/\/+$/, "")
  const fetchFn = options.fetch ?? globalThis.fetch
  const ownerID = options.ownerID ?? generateOwnerId()
  const authHeader = options.password
    ? `Basic ${encodeBase64(`pigu:${options.password}`)}`
    : undefined

  const registeredTools = new Map<string, RegisteredToolEntry>()
  const permissionHandlers = new Set<PermissionRequestHandler>()
  let callbackLoopAbort: AbortController | null = null
  let callbackLoopReady: Promise<void> | null = null
  let closed = false

  function buildHeaders(extra?: Record<string, string>, directory?: string): Record<string, string> {
    const headers: Record<string, string> = { ...extra }
    if (authHeader) headers.Authorization = authHeader
    const dir = directory ?? options.directory
    if (dir) headers["x-pigu-directory"] = encodeURIComponent(dir)
    return headers
  }

  async function requestJson<T>(
    method: string,
    path: string,
    body?: unknown,
    opts?: { readonly directory?: string; readonly signal?: AbortSignal },
  ): Promise<T> {
    const headers = buildHeaders(
      body !== undefined ? { "Content-Type": "application/json" } : undefined,
      opts?.directory,
    )
    const response = await fetchFn(`${baseUrl}${path}`, {
      method,
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
      signal: opts?.signal,
    })
    if (response.status === 204) return undefined as T
    const text = await response.text()
    const parsed = parseJsonSafe(text)
    if (!response.ok) {
      throw new PiguApiError(response.status, extractErrorMessage(parsed, response.status, text), parsed)
    }
    return parsed as T
  }

  async function* subscribeEvents(subscribeOptions?: {
    readonly types?: ReadonlyArray<string>
    readonly signal?: AbortSignal
  }): AsyncGenerator<ServerEvent, void, void> {
    const query = subscribeOptions?.types?.length
      ? `?types=${encodeURIComponent(subscribeOptions.types.join(","))}`
      : ""
    const response = await fetchFn(`${baseUrl}/api/event${query}`, {
      method: "GET",
      headers: buildHeaders({ Accept: "text/event-stream" }),
      signal: subscribeOptions?.signal,
    })
    if (!response.ok) {
      const text = await response.text()
      throw new PiguApiError(response.status, extractErrorMessage(parseJsonSafe(text), response.status, text))
    }
    if (!response.body) return

    const reader = response.body.getReader()
    const decoder = new TextDecoder()
    let buffer = ""

    try {
      while (true) {
        const chunk = await reader.read()
        if (chunk.done) break
        buffer += decoder.decode(chunk.value, { stream: true })
        const frames = buffer.split(/\r?\n\r?\n/)
        buffer = frames.pop() ?? ""
        for (const frame of frames) {
          const event = parseSseFrame(frame)
          if (event) yield event
        }
      }
    } finally {
      reader.releaseLock()
    }
  }

  function ensureCallbackLoop(): Promise<void> {
    if (callbackLoopReady) return callbackLoopReady
    const controller = new AbortController()
    callbackLoopAbort = controller

    let resolveReady: () => void = () => {}
    callbackLoopReady = new Promise<void>((resolve) => {
      resolveReady = resolve
    })

    const handledCalls = new Set<string>()
    const handledPermissions = new Set<string>()

    void (async () => {
      let resolved = false
      let wasConnected = false
      let backoffMs = 300
      const markReady = () => {
        if (resolved) return
        resolved = true
        resolveReady()
      }

      while (!closed && !controller.signal.aborted) {
        try {
          for await (const event of subscribeEvents({
            types: ["sdk.tool.requested", "permission.asked"],
            signal: controller.signal,
          })) {
            if (event.type === "server.connected") {
              backoffMs = 300
              if (wasConnected && registeredTools.size > 0) {
                for (const entry of registeredTools.values()) {
                  await requestJson<{ readonly data: SdkToolSpec }>(
                    "POST",
                    "/api/sdk/tool",
                    entry.spec,
                  ).catch(() => undefined)
                }
              }
              wasConnected = true
              markReady()
              continue
            }
            if (event.type === "sdk.tool.requested") {
              void handleIncomingToolCall(event.data, handledCalls, controller.signal)
              continue
            }
            if (event.type === "permission.asked") {
              void handleIncomingPermission(event.data, handledPermissions)
            }
          }
          if (closed || controller.signal.aborted) break
          await delay(backoffMs)
          backoffMs = Math.min(backoffMs * 2, 5_000)
        } catch {
          markReady()
          if (closed || controller.signal.aborted) break
          await delay(backoffMs)
          backoffMs = Math.min(backoffMs * 2, 5_000)
        }
      }
      markReady()
    })()

    return callbackLoopReady
  }

  async function handleIncomingToolCall(
    data: JsonObject,
    handledCalls: Set<string>,
    signal: AbortSignal,
  ): Promise<void> {
    const callID = typeof data.callID === "string" ? data.callID : ""
    const name = typeof data.name === "string" ? data.name : ""
    const sessionID = typeof data.sessionID === "string" ? data.sessionID : ""
    const callOwner = typeof data.ownerID === "string" ? data.ownerID : undefined
    if (!callID || !name || handledCalls.has(callID)) return
    if (callOwner && callOwner !== ownerID) return
    const entry = registeredTools.get(name)
    if (!entry) return
    handledCalls.add(callID)

    try {
      const toolInput = data.input ?? null
      await options.hooks?.onToolCall?.({
        sessionID,
        callID,
        name,
        input: toolInput,
      })
      const result = await entry.execute(toolInput, {
        callID,
        sessionID,
        name,
        signal,
      })
      const reply: SdkToolCallReply = { output: result === undefined ? "OK" : result }
      await requestJson<void>("POST", `/api/sdk/tool/call/${encodeURIComponent(callID)}/reply`, reply)
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err)
      await requestJson<void>("POST", `/api/sdk/tool/call/${encodeURIComponent(callID)}/reply`, {
        error: message,
      }).catch(() => undefined)
    } finally {
      handledCalls.delete(callID)
    }
  }

  async function handleIncomingPermission(data: JsonObject, handledPermissions: Set<string>): Promise<void> {
    if (permissionHandlers.size === 0) return
    const id = typeof data.id === "string" ? data.id : ""
    const sessionID = typeof data.sessionID === "string" ? data.sessionID : ""
    if (!id || !sessionID || handledPermissions.has(id)) return
    handledPermissions.add(id)

    const request = data as unknown as PermissionRequest
    const handler = permissionHandlers.values().next().value
    if (!handler) {
      handledPermissions.delete(id)
      return
    }
    try {
      const raw = await handler(request)
      const resolved: PermissionHandlerDecision =
        typeof raw === "string" ? { decision: raw } : raw
      await requestJson<void>(
        "POST",
        `/api/session/${encodeURIComponent(sessionID)}/permission/${encodeURIComponent(id)}/reply`,
        resolved,
      )
    } catch {
      // Allow manual resolution if handler throws.
    } finally {
      handledPermissions.delete(id)
    }
  }

  async function preparePromptPayload(
    sessionID: string,
    input: string | SessionPromptInput,
  ): Promise<SessionPromptInput> {
    const initial: SessionPromptInput = typeof input === "string" ? { text: input } : input
    const hooked = await options.hooks?.beforePrompt?.({ sessionID, input: initial })
    return hooked ?? initial
  }

  async function* streamSession(
    sessionID: string,
    input: string | SessionPromptInput,
    streamOptions?: { readonly signal?: AbortSignal },
  ): AsyncGenerator<PiguStreamEvent, void, void> {
    const payload = await preparePromptPayload(sessionID, input)
    const controller = new AbortController()
    const onAbort = () => controller.abort()
    streamOptions?.signal?.addEventListener("abort", onAbort, { once: true })

    const iterator = subscribeEvents({ signal: controller.signal })
    try {
      // Wait for SSE handshake (`server.connected`) before sending prompt so zero deltas are missed.
      const first = await iterator.next()
      if (first.done) return

      await requestJson<{ readonly data: { readonly id: string } }>(
        "POST",
        `/api/session/${encodeURIComponent(sessionID)}/prompt`,
        payload,
        { signal: controller.signal },
      )

      while (true) {
        const next = await iterator.next()
        if (next.done) break
        const event = next.value
        if (event.data.sessionID !== sessionID) continue
        const mapped = mapServerEventToStreamEvent(sessionID, event)
        if (!mapped) continue
        yield mapped
        if (mapped.type === "completed" || mapped.type === "failed" || mapped.type === "interrupted") {
          break
        }
      }
    } finally {
      controller.abort()
      streamOptions?.signal?.removeEventListener("abort", onAbort)
      await iterator.return().catch(() => undefined)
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
    closed = true
    callbackLoopAbort?.abort()
    callbackLoopAbort = null
    callbackLoopReady = null
    permissionHandlers.clear()
    if (registeredTools.size > 0) {
      registeredTools.clear()
      await requestJson<JsonObject>(
        "DELETE",
        `/api/sdk/tool?ownerID=${encodeURIComponent(ownerID)}`,
      ).catch(() => undefined)
    }
    await options.onClose?.()
  }

  return {
    baseUrl,
    ownerID,
    health: () => requestJson<JsonObject>("GET", "/global/health"),
    info: () => requestJson<JsonObject>("GET", "/api/info"),
    openapi: () => requestJson<JsonObject>("GET", "/api/openapi.json"),
    providers: {
      list: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<ProviderInfo> }>("GET", "/api/provider")).data,
      get: async (providerID) =>
        (
          await requestJson<{ readonly data: ProviderInfo }>(
            "GET",
            `/api/provider/${encodeURIComponent(providerID)}`,
          )
        ).data,
      configure: async (input) =>
        (await requestJson<{ readonly data: ProviderInfo }>("POST", "/api/sdk/provider", input)).data,
      remove: (providerID) =>
        requestJson<void>("DELETE", `/api/sdk/provider/${encodeURIComponent(providerID)}`),
    },
    config: {
      get: () => requestJson<JsonValue>("GET", "/api/config"),
      update: (patch) => requestJson<void>("PATCH", "/api/experimental/config", patch),
    },
    credentials: {
      list: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>("GET", "/api/credential")).data,
      create: async (input) =>
        (await requestJson<{ readonly data: JsonObject }>("POST", "/api/credential", input)).data,
      connectKey: (integrationID, input) =>
        requestJson<void>(
          "POST",
          `/api/integration/${encodeURIComponent(integrationID)}/connect/key`,
          input,
        ),
      remove: (credentialID) =>
        requestJson<void>("DELETE", `/api/credential/${encodeURIComponent(credentialID)}`),
    },
    models: {
      list: async (types) => {
        const q = types?.length ? `?types=${encodeURIComponent(types.join(","))}` : ""
        return (await requestJson<{ readonly data: ReadonlyArray<ModelInfo> }>("GET", `/api/model${q}`)).data
      },
      default: async () =>
        (await requestJson<{ readonly data: ModelInfo | null }>("GET", "/api/model/default")).data,
    },
    agents: {
      list: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<AgentInfo> }>("GET", "/api/agent")).data,
      get: async (agentID) =>
        (
          await requestJson<{ readonly data: AgentInfo }>(
            "GET",
            `/api/agent/${encodeURIComponent(agentID)}`,
          )
        ).data,
      register: async (input) =>
        (await requestJson<{ readonly data: AgentInfo }>("POST", "/api/agent", input)).data,
      remove: (agentID) => requestJson<void>("DELETE", `/api/agent/${encodeURIComponent(agentID)}`),
    },
    tools: {
      list: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<SdkToolSpec> }>("GET", "/api/sdk/tool")).data,
      register: async <TInput = JsonValue, TOutput = JsonValue | void>(
        tool: SdkToolRegistration<TInput, TOutput>,
      ): Promise<RegisteredToolHandle> => {
        await ensureCallbackLoop()
        const spec: SdkToolSpec = {
          name: tool.name,
          description: tool.description,
          parameters: tool.parameters ?? { type: "object", properties: {} },
          sessionID: tool.sessionID,
          ownerID,
          timeoutMs: tool.timeoutMs,
        }
        registeredTools.set(tool.name, {
          spec,
          execute: tool.execute as unknown as SdkToolHandler<JsonValue, JsonValue | void>,
        })
        await requestJson<{ readonly data: SdkToolSpec }>("POST", "/api/sdk/tool", spec)
        const unregister = async () => {
          registeredTools.delete(tool.name)
          await requestJson<void>("DELETE", `/api/sdk/tool/${encodeURIComponent(tool.name)}`)
        }
        return {
          name: tool.name,
          unregister,
          [Symbol.asyncDispose]: unregister,
        }
      },
      unregister: async (name) => {
        registeredTools.delete(name)
        await requestJson<void>("DELETE", `/api/sdk/tool/${encodeURIComponent(name)}`)
      },
      unregisterAll: async () => {
        registeredTools.clear()
        const res = await requestJson<{ readonly data: { readonly removed: ReadonlyArray<string> } }>(
          "DELETE",
          `/api/sdk/tool?ownerID=${encodeURIComponent(ownerID)}`,
        )
        return res.data.removed
      },
      pendingCalls: async (filter) => {
        const params = new URLSearchParams()
        params.set("ownerID", ownerID)
        if (filter?.sessionID) params.set("sessionID", filter.sessionID)
        const res = await requestJson<{ readonly data: ReadonlyArray<SdkToolCallRequest> }>(
          "GET",
          `/api/sdk/tool/call?${params.toString()}`,
        )
        return res.data
      },
      reply: (callID, reply) =>
        requestJson<void>("POST", `/api/sdk/tool/call/${encodeURIComponent(callID)}/reply`, reply),
    },
    sessions: {
      create: async (input) => {
        const location =
          input?.location ?? (input?.directory ? { directory: input.directory } : undefined)
        const payload = {
          id: input?.id,
          parentID: input?.parentID,
          namespace: input?.namespace,
          toolProfile: input?.toolProfile,
          allowedTools: input?.allowedTools,
          disabledTools: input?.disabledTools,
          responseFormat: input?.responseFormat,
          location,
          title: input?.title,
          agent: input?.agent,
          model: input?.model,
          system: input?.system,
          metadata: input?.metadata,
          permissions: input?.permissions,
        }
        return (await requestJson<{ readonly data: SessionInfo }>("POST", "/api/session", payload)).data
      },
      get: async (sessionID) =>
        (
          await requestJson<{ readonly data: SessionInfo }>(
            "GET",
            `/api/session/${encodeURIComponent(sessionID)}`,
          )
        ).data,
      list: async (listOptions) => {
        const params = new URLSearchParams()
        if (listOptions?.project) params.set("project", listOptions.project)
        if (listOptions?.namespace) params.set("namespace", listOptions.namespace)
        if (listOptions?.directory) params.set("directory", listOptions.directory)
        if (listOptions?.roots) params.set("roots", "true")
        if (listOptions?.search) params.set("search", listOptions.search)
        if (listOptions?.archived) params.set("archived", "true")
        if (listOptions?.limit !== undefined) params.set("limit", String(listOptions.limit))
        if (listOptions?.cursor) params.set("cursor", listOptions.cursor)
        const q = params.toString()
        const res = await requestJson<{
          readonly data: ReadonlyArray<SessionInfo>
          readonly cursor?: { readonly next?: string }
        }>("GET", q ? `/api/session?${q}` : "/api/session")
        return { data: res.data, nextCursor: res.cursor?.next }
      },
      update: (sessionID, patch) =>
        requestJson<void>("PATCH", `/api/session/${encodeURIComponent(sessionID)}`, patch),
      delete: (sessionID) =>
        requestJson<void>("DELETE", `/api/session/${encodeURIComponent(sessionID)}`),
      messages: async (sessionID, msgOptions) => {
        const params = new URLSearchParams()
        if (msgOptions?.limit !== undefined) params.set("limit", String(msgOptions.limit))
        if (msgOptions?.cursor) params.set("cursor", msgOptions.cursor)
        const q = params.toString()
        const path = q
          ? `/api/session/${encodeURIComponent(sessionID)}/message?${q}`
          : `/api/session/${encodeURIComponent(sessionID)}/message`
        return (await requestJson<{ readonly data: ReadonlyArray<SessionMessage> }>("GET", path)).data
      },
      prompt: async (sessionID, input) => {
        const payload = await preparePromptPayload(sessionID, input)
        const res = await requestJson<{ readonly data: { readonly id: string } }>(
          "POST",
          `/api/session/${encodeURIComponent(sessionID)}/prompt`,
          payload,
        )
        return res.data
      },
      wait: (sessionID) =>
        requestJson<void>("POST", `/api/session/${encodeURIComponent(sessionID)}/wait`),
      interrupt: (sessionID) =>
        requestJson<void>("POST", `/api/session/${encodeURIComponent(sessionID)}/interrupt`),
      compact: (sessionID, input) =>
        requestJson<JsonObject>(
          "POST",
          `/api/session/${encodeURIComponent(sessionID)}/compact`,
          input ?? {},
        ),
      switchAgent: (sessionID, agentID) =>
        requestJson<void>("POST", `/api/session/${encodeURIComponent(sessionID)}/agent`, {
          agent: agentID,
        }),
      switchModel: (sessionID, model) =>
        requestJson<void>("POST", `/api/session/${encodeURIComponent(sessionID)}/model`, { model }),
      diff: async (sessionID) =>
        (
          await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>(
            "GET",
            `/api/session/${encodeURIComponent(sessionID)}/diff`,
          )
        ).data,
      fork: async (sessionID, before) =>
        (
          await requestJson<{ readonly data: SessionInfo }>(
            "POST",
            `/api/session/${encodeURIComponent(sessionID)}/fork`,
            before ? { before } : {},
          )
        ).data,
      revertStage: async (sessionID, messageID, files) =>
        (
          await requestJson<{ readonly data: JsonObject }>(
            "POST",
            `/api/session/${encodeURIComponent(sessionID)}/revert/stage`,
            { messageID, files },
          )
        ).data,
      revertClear: (sessionID) =>
        requestJson<void>("DELETE", `/api/session/${encodeURIComponent(sessionID)}/revert`),
      revertCommit: (sessionID) =>
        requestJson<void>("POST", `/api/session/${encodeURIComponent(sessionID)}/revert/commit`),
      command: (sessionID, name, args) =>
        requestJson<void>("POST", `/api/session/${encodeURIComponent(sessionID)}/command`, {
          name,
          arguments: args,
        }),
      shell: (sessionID, command) =>
        requestJson<JsonObject>("POST", `/api/session/${encodeURIComponent(sessionID)}/shell`, {
          command,
        }),
      move: (sessionID, directory) =>
        requestJson<void>("POST", `/api/session/${encodeURIComponent(sessionID)}/move`, {
          directory,
        }),
      generate: async (sessionID, prompt) =>
        (
          await requestJson<{ readonly data: JsonObject }>(
            "POST",
            `/api/session/${encodeURIComponent(sessionID)}/generate`,
            { prompt },
          )
        ).data,
      stream: streamSession,
      ask: askSession,
    },
    permissions: {
      list: async (sessionID) => {
        const path = sessionID
          ? `/api/session/${encodeURIComponent(sessionID)}/permission`
          : "/api/permission/request"
        return (await requestJson<{ readonly data: ReadonlyArray<PermissionRequest> }>("GET", path)).data
      },
      reply: (sessionID, requestID, decision, message) =>
        requestJson<void>(
          "POST",
          `/api/session/${encodeURIComponent(sessionID)}/permission/${encodeURIComponent(requestID)}/reply`,
          message ? { decision, message } : { decision },
        ),
      onRequest: (handler) => {
        permissionHandlers.add(handler)
        void ensureCallbackLoop()
        return () => {
          permissionHandlers.delete(handler)
        }
      },
    },
    forms: {
      list: async (sessionID) => {
        const path = sessionID
          ? `/api/session/${encodeURIComponent(sessionID)}/form`
          : "/api/form"
        return (await requestJson<{ readonly data: ReadonlyArray<FormInfo> }>("GET", path)).data
      },
      reply: (sessionID, formID, answers) =>
        requestJson<void>(
          "POST",
          `/api/session/${encodeURIComponent(sessionID)}/form/${encodeURIComponent(formID)}/reply`,
          { answers },
        ),
      cancel: (sessionID, formID) =>
        requestJson<void>(
          "POST",
          `/api/session/${encodeURIComponent(sessionID)}/form/${encodeURIComponent(formID)}/cancel`,
        ),
    },
    mcp: {
      list: async () => (await requestJson<{ readonly data: JsonObject }>("GET", "/api/mcp")).data,
      add: (name, config) =>
        requestJson<JsonObject>("PUT", `/api/mcp/${encodeURIComponent(name)}`, config),
      remove: (name) => requestJson<void>("DELETE", `/api/mcp/${encodeURIComponent(name)}`),
      connect: (name) => requestJson<void>("POST", `/api/mcp/${encodeURIComponent(name)}/connect`),
      disconnect: (name) => requestJson<void>("POST", `/api/mcp/${encodeURIComponent(name)}/disconnect`),
      resources: async () =>
        (await requestJson<{ readonly data: JsonObject }>("GET", "/api/mcp/resource")).data,
    },
    skills: {
      list: async (directory) =>
        (
          await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>(
            "GET",
            "/api/skill",
            undefined,
            { directory },
          )
        ).data,
      attach: (sessionID, skill) =>
        requestJson<void>(
          "POST",
          `/api/experimental/session/${encodeURIComponent(sessionID)}/skill`,
          skill,
        ),
    },
    fs: {
      list: async (dirPath = ".") => {
        const q = `?path=${encodeURIComponent(dirPath || ".")}`
        return (await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>("GET", `/api/fs/list${q}`)).data
      },
      find: async (query, type) => {
        const params = new URLSearchParams({ query })
        if (type) params.set("type", type)
        return (
          await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>(
            "GET",
            `/api/fs/find?${params.toString()}`,
          )
        ).data
      },
      read: async (filePath) => {
        const clean = filePath
          .replace(/^\/+/, "")
          .split("/")
          .map(encodeURIComponent)
          .join("/")
        const response = await fetchFn(`${baseUrl}/api/fs/read/${clean}`, {
          method: "GET",
          headers: buildHeaders(),
        })
        const text = await response.text()
        if (!response.ok) {
          throw new PiguApiError(
            response.status,
            extractErrorMessage(parseJsonSafe(text), response.status, text),
            parseJsonSafe(text),
          )
        }
        return text
      },
      write: async (filePath, content) => {
        const response = await fetchFn(
          `${baseUrl}/api/experimental/fs/write?path=${encodeURIComponent(filePath)}`,
          {
            method: "POST",
            headers: buildHeaders({ "Content-Type": "application/octet-stream" }),
            body: content,
          },
        )
        const text = await response.text()
        const parsed = parseJsonSafe(text)
        if (!response.ok) {
          throw new PiguApiError(response.status, extractErrorMessage(parsed, response.status, text), parsed)
        }
        if (isJsonObject(parsed) && isJsonObject(parsed.data)) return parsed.data
        return isJsonObject(parsed) ? parsed : {}
      },
    },
    vcs: {
      status: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>("GET", "/api/vcs/status")).data,
      branches: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>("GET", "/api/vcs/branch")).data,
      diff: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>("GET", "/api/vcs/diff")).data,
      init: () => requestJson<JsonObject>("POST", "/api/vcs/init"),
    },
    memory: {
      rpc: async (method, params) => {
        const res = await requestJson<{ readonly output?: JsonValue }>(
          "POST",
          `/api/rpc/pigu.memory/${encodeURIComponent(method)}`,
          { input: params ?? {} },
        )
        return res.output ?? null
      },
      snapshot: async (input) => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.memory/snapshot",
          { input: input ?? {} },
        )
        return res.output ?? {}
      },
      upsert: async (input) => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.memory/upsert",
          { input },
        )
        return res.output ?? {}
      },
      toggle: async (input) => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.memory/toggle",
          { input },
        )
        return res.output ?? {}
      },
      remove: async (id, removeOptions) => {
        const res = await requestJson<{ readonly output?: boolean }>(
          "POST",
          "/api/rpc/pigu.memory/remove",
          { input: removeOptions?.namespace ? { id, namespace: removeOptions.namespace } : { id } },
        )
        return Boolean(res.output)
      },
    },
    swarm: {
      rpc: async (method, params) => {
        const res = await requestJson<{ readonly output?: JsonValue }>(
          "POST",
          `/api/rpc/pigu.swarm/${encodeURIComponent(method)}`,
          { input: params ?? {} },
        )
        return res.output ?? null
      },
      snapshot: async (sessionID) => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.swarm/snapshot",
          { input: sessionID ? { sessionID } : {} },
        )
        return res.output ?? {}
      },
      post: async (input) => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.swarm/post",
          { input },
        )
        return res.output ?? {}
      },
      addMember: async (input) => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.swarm/addMember",
          { input },
        )
        return res.output ?? {}
      },
      removeMember: async (input) => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.swarm/removeMember",
          { input },
        )
        return res.output ?? {}
      },
      stopAll: async (sessionID) => {
        const res = await requestJson<{ readonly output?: JsonValue }>(
          "POST",
          "/api/rpc/pigu.swarm/stopAll",
          { input: { sessionID } },
        )
        return res.output ?? null
      },
    },
    subagent: {
      rpc: async (method, params) => {
        const res = await requestJson<{ readonly output?: JsonValue }>(
          "POST",
          `/api/rpc/pigu.subagent/${encodeURIComponent(method)}`,
          { input: params ?? {} },
        )
        return res.output ?? null
      },
      snapshot: async () => {
        const res = await requestJson<{ readonly output?: JsonObject }>(
          "POST",
          "/api/rpc/pigu.subagent/snapshot",
          { input: {} },
        )
        return res.output ?? {}
      },
      setModel: async (input) => {
        const res = await requestJson<{ readonly output?: JsonValue }>(
          "POST",
          "/api/rpc/pigu.subagent/setModel",
          { input },
        )
        return res.output ?? null
      },
      setEnabled: async (input) => {
        const res = await requestJson<{ readonly output?: JsonValue }>(
          "POST",
          "/api/rpc/pigu.subagent/setEnabled",
          { input },
        )
        return res.output ?? null
      },
    },
    websearch: {
      providers: async () =>
        (await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>("GET", "/api/websearch/provider")).data,
      search: async (query, searchOptions) =>
        (
          await requestJson<{ readonly data: JsonObject }>("POST", "/api/websearch", {
            query,
            ...searchOptions,
          })
        ).data,
    },
    mobile: {
      listRobots: async () =>
        (
          await requestJson<{ readonly data: ReadonlyArray<JsonObject> }>(
            "GET",
            "/api/experimental/mobile/robots",
          )
        ).data,
      importRobot: (code) =>
        requestJson<JsonObject>("POST", "/api/experimental/mobile/import", { code }),
      settings: async () =>
        (await requestJson<{ readonly data: JsonObject }>("GET", "/api/experimental/mobile/settings")).data,
    },
    events: {
      subscribe: subscribeEvents,
    },
    close,
    [Symbol.asyncDispose]: close,
  }
}

export function emptyTurnUsage(): TurnUsage {
  return { input: 0, output: 0, reasoning: 0, cacheRead: 0, cacheWrite: 0, total: 0, cost: 0 }
}

export function addTurnUsage(a: TurnUsage, b: TurnUsage): TurnUsage {
  return {
    input: a.input + b.input,
    output: a.output + b.output,
    reasoning: a.reasoning + b.reasoning,
    cacheRead: a.cacheRead + b.cacheRead,
    cacheWrite: a.cacheWrite + b.cacheWrite,
    total: a.total + b.total,
    cost: a.cost + b.cost,
  }
}

export function extractTurnUsage(data: JsonObject): TurnUsage | undefined {
  const tokens = data.tokens
  if (!isJsonObject(tokens)) return undefined
  const input = typeof tokens.input === "number" ? tokens.input : 0
  const output = typeof tokens.output === "number" ? tokens.output : 0
  const reasoning = typeof tokens.reasoning === "number" ? tokens.reasoning : 0
  const cache = isJsonObject(tokens.cache) ? tokens.cache : undefined
  const cacheRead = cache && typeof cache.read === "number" ? cache.read : 0
  const cacheWrite = cache && typeof cache.write === "number" ? cache.write : 0
  const cost = typeof data.cost === "number" ? data.cost : 0
  return {
    input,
    output,
    reasoning,
    cacheRead,
    cacheWrite,
    total: input + output + reasoning + cacheRead + cacheWrite,
    cost,
  }
}

export function tryParseStructuredJson(text: string): JsonValue | undefined {
  const trimmed = text.trim()
  if (!trimmed) return undefined
  const candidate =
    trimmed.startsWith("```") && trimmed.endsWith("```")
      ? trimmed.replace(/^```(?:json)?\s*/i, "").replace(/\s*```$/, "").trim()
      : trimmed
  if (!candidate.startsWith("{") && !candidate.startsWith("[")) return undefined
  try {
    return JSON.parse(candidate) as JsonValue
  } catch {
    return undefined
  }
}

export function mapServerEventToStreamEvent(
  sessionID: string,
  event: ServerEvent,
): PiguStreamEvent | null {
  if (event.type === "session.text.delta") {
    const delta = typeof event.data.delta === "string" ? event.data.delta : ""
    return { type: "text", delta, event }
  }
  if (event.type === "session.reasoning.delta") {
    const delta = typeof event.data.delta === "string" ? event.data.delta : ""
    return { type: "reasoning", delta, event }
  }
  if (event.type === "session.tool.called") {
    const callID =
      typeof event.data.callID === "string"
        ? event.data.callID
        : typeof event.data.id === "string"
          ? event.data.id
          : undefined
    return {
      type: "tool_called",
      name: typeof event.data.name === "string" ? event.data.name : "",
      callID,
      input: event.data.input,
      event,
    }
  }
  if (event.type === "session.tool.success") {
    const callID =
      typeof event.data.callID === "string"
        ? event.data.callID
        : typeof event.data.id === "string"
          ? event.data.id
          : undefined
    return {
      type: "tool_success",
      name: typeof event.data.name === "string" ? event.data.name : "",
      callID,
      output: event.data.output ?? event.data.content,
      event,
    }
  }
  if (event.type === "session.tool.failed") {
    const callID =
      typeof event.data.callID === "string"
        ? event.data.callID
        : typeof event.data.id === "string"
          ? event.data.id
          : undefined
    const errObj = event.data.error
    const errMsg =
      typeof errObj === "string"
        ? errObj
        : isJsonObject(errObj) && typeof errObj.message === "string"
          ? errObj.message
          : undefined
    return {
      type: "tool_failed",
      name: typeof event.data.name === "string" ? event.data.name : "",
      callID,
      error: errMsg,
      event,
    }
  }
  if (event.type === "session.step.ended") {
    const usage = extractTurnUsage(event.data)
    if (usage) return { type: "usage", usage, event }
    return { type: "event", event }
  }
  if (event.type === "permission.asked") {
    return {
      type: "permission_asked",
      request: event.data as unknown as PermissionRequest,
      event,
    }
  }
  if (event.type === "session.execution.succeeded") {
    return { type: "completed", sessionID, usage: extractTurnUsage(event.data), event }
  }
  if (event.type === "session.execution.failed") {
    const errObj = event.data.error
    const message =
      isJsonObject(errObj) && typeof errObj.message === "string"
        ? errObj.message
        : "Session execution failed"
    return { type: "failed", sessionID, message, usage: extractTurnUsage(event.data), event }
  }
  if (event.type === "session.execution.interrupted") {
    return { type: "interrupted", sessionID, usage: extractTurnUsage(event.data), event }
  }
  return { type: "event", event }
}

function parseSseFrame(frame: string): ServerEvent | null {
  const dataLines: string[] = []
  for (const line of frame.split(/\r?\n/)) {
    if (line.startsWith("data:")) {
      dataLines.push(line.slice(5).trimStart())
    }
  }
  if (dataLines.length === 0) return null
  const parsed = parseJsonSafe(dataLines.join("\n"))
  if (!isJsonObject(parsed)) return null
  if (typeof parsed.type !== "string") return null
  const data = isJsonObject(parsed.data) ? parsed.data : {}
  return {
    id: typeof parsed.id === "string" ? parsed.id : "",
    type: parsed.type,
    created: typeof parsed.created === "number" ? parsed.created : undefined,
    data,
  }
}

function parseJsonSafe(text: string): JsonValue | undefined {
  const trimmed = text.trim()
  if (!trimmed) return undefined
  try {
    return JSON.parse(trimmed) as JsonValue
  } catch {
    return undefined
  }
}

function extractErrorMessage(parsed: JsonValue | undefined, status: number, raw: string): string {
  if (isJsonObject(parsed)) {
    if (typeof parsed.message === "string" && parsed.message) return parsed.message
    const data = parsed.data
    if (isJsonObject(data) && typeof data.message === "string") {
      return data.message
    }
  }
  return raw.trim() || `HTTP ${status}`
}

function encodeBase64(input: string): string {
  if (typeof globalThis.btoa === "function") return globalThis.btoa(input)
  return Buffer.from(input, "utf8").toString("base64")
}

function generateOwnerId(): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return `pigu-sdk-${globalThis.crypto.randomUUID()}`
  }
  return `pigu-sdk-${Date.now()}-${Math.random().toString(16).slice(2)}`
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}
