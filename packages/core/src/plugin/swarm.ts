export * as SwarmPlugin from "./swarm.js"

import path from "node:path"
import { SystemPart } from "@opencode/ai/effect"
import { define } from "@opencode/plugin/effect/plugin"
import type { RpcRegistration } from "@opencode/plugin/effect/rpc"
import { Subagent } from "@opencode/schema/subagent"
import { Swarm } from "@opencode/schema/swarm"
import { Global } from "@opencode/util/global"
import { Cause, Effect, Option, Stream } from "effect"
import { Location } from "../location.js"
import type { Permission } from "../permission.js"
import { RemoteServer } from "../remote-server.js"
import { AbsolutePath } from "../schema.js"
import { Session } from "../session.js"
import type { SessionMessage } from "../session/message.js"
import { SessionSchema } from "../session/schema.js"
import { SubagentCompletion } from "../session/subagent-completion.js"
import type { PluginInternal } from "./internal.js"
import { formatModelRef, parseModelRefString } from "./subagent-config.js"
import { SubagentRemote, type RemoteMessageInfo } from "./subagent-remote.js"
import { SwarmRuntime } from "./swarm-runtime.js"
import { SwarmStore } from "./swarm-store.js"
import { SwarmWorktree } from "./swarm-worktree.js"

const REMOTE_TOOL_POLL_INTERVAL_MS = 2_000

const WORKER_PERMISSIONS: Permission.Ruleset = [
  { action: "subagent", resource: "*", effect: "deny" },
  { action: "question", resource: "*", effect: "deny" },
]

const ensuringSwarms = new Map<string, Promise<SwarmStore.StoredSwarm>>()
const materializingWorkers = new Map<string, Promise<SessionSchema.ID>>()

export function clearRuntime(): void {
  ensuringSwarms.clear()
  materializingWorkers.clear()
  SwarmRuntime.clearRuntime()
}

export const subscribe = SwarmRuntime.subscribe
export const markPostedInTurn = SwarmRuntime.markPostedInTurn
export const recordExternalToolActivity = SwarmRuntime.recordExternalToolActivity

const {
  sessionToMember,
  postedInTurn,
  recordedInboxIDs,
  emitDraftChanged,
  indexSwarmMembers,
  loadSwarm,
  saveAndNotify,
  registerRemoteTurnController,
  clearRemoteTurnController,
  abortRemoteTurn,
  hasRemoteTurnController,
  recordInboxID,
  evictSwarm,
} = SwarmRuntime

interface RemoteToolPart {
  readonly id?: string
  readonly type?: string
  readonly name?: string
  readonly tool?: string
  readonly state?: {
    readonly status?: string
    readonly input?: unknown
  }
}

interface RemoteRichMessageInfo extends RemoteMessageInfo {
  readonly id?: string
  readonly model?: {
    readonly providerID?: string
    readonly id?: string
    readonly variant?: string
  }
  readonly content?: readonly RemoteToolPart[]
}

function formatCauseMessage(cause: Cause.Cause<unknown>): string {
  const squashed = Cause.squash(cause)

  if (squashed instanceof Error) return squashed.message

  return String(squashed)
}

function isLocationNotFoundError(message: string): boolean {
  return message.includes("LocationNotFoundError") || message.includes("Location not found")
}

function deleteRemoteSessionBestEffort(remote: RemoteServer.Target, sessionID: string): Promise<void> {
  if (!sessionID) return Promise.resolve()

  return RemoteServer.fetchJson(
    remote,
    `/api/session/${encodeURIComponent(sessionID)}`,
    { method: "DELETE" },
    5_000,
  )
    .then(() => undefined)
    .catch(() => undefined)
}

async function createRemoteWorkerSession(input: {
  readonly remote: RemoteServer.Target
  readonly swarmID: string
  readonly member: SwarmStore.StoredMember
  readonly targetDirectory: string | undefined
}): Promise<{
  readonly sessionID: string
  readonly directory?: string
  readonly model?: string
}> {
  const remoteModel = parseModelRefString(input.member.model)
  const body: Record<string, unknown> = {
    title: `team:${input.member.name}`,
    permissions: SubagentRemote.buildRemotePermissions(WORKER_PERMISSIONS),
    metadata: {
      piguRemoteTeamWorker: true,
      [Swarm.SWARM_ROOT_SESSION_METADATA_KEY]: input.swarmID,
      [Swarm.SWARM_MEMBER_METADATA_KEY]: input.member.name,
      [Swarm.SWARM_ROLE_METADATA_KEY]: "worker",
    },
  }

  if (input.targetDirectory) body.location = { directory: input.targetDirectory }

  if (remoteModel) body.model = remoteModel

  const created = await RemoteServer.fetchJson<{
    data: {
      id: string
      location?: { directory?: string }
      model?: { providerID: string; id: string; variant?: string }
    }
  }>(
    input.remote,
    "/api/session",
    {
      method: "POST",
      body: JSON.stringify(body),
    },
    30_000,
  )

  const resolvedDir = created.data.location?.directory ?? input.targetDirectory
  const createdModel = created.data.model
  const resolvedModel = createdModel
    ? `${createdModel.providerID}/${createdModel.id}${createdModel.variant ? `#${createdModel.variant}` : ""}`
    : undefined

  return {
    sessionID: created.data.id,
    ...(resolvedDir ? { directory: resolvedDir } : {}),
    ...(resolvedModel ? { model: resolvedModel } : {}),
  }
}

export function resolveRemoteTarget(serverKeyOrName: string | undefined): RemoteServer.Target | undefined {
  const query = serverKeyOrName?.trim()

  if (!query) return undefined
  const direct = RemoteServer.get(query)

  if (direct) return direct
  const lower = query.toLowerCase()

  return RemoteServer.list().find(
    (item) => item.name.toLowerCase() === lower || item.key.toLowerCase() === lower,
  )
}

async function resolveRemoteDirectory(
  remote: RemoteServer.Target,
  rawDir: string | undefined,
): Promise<string | undefined> {
  const trimmed = rawDir?.trim()

  if (!trimmed) return undefined

  if (trimmed !== "~" && !trimmed.startsWith("~/")) return trimmed

  const [locResp, projResp] = await Promise.all([
    RemoteServer.fetchJson<{ directory?: string }>(remote, "/api/location", undefined, 5_000).catch(() => undefined),
    RemoteServer.fetchJson<
      Array<{ canonical?: string; worktree?: string }> | { data?: Array<{ canonical?: string; worktree?: string }> }
    >(remote, "/api/project", undefined, 5_000).catch(() => undefined),
  ])
  const projects = Array.isArray(projResp) ? projResp : (projResp?.data ?? [])

  return SubagentRemote.expandRemoteDirectory(trimmed, [
    locResp?.directory,
    ...projects.map((item) => item.canonical ?? item.worktree),
  ])
}

function mapRemoteToolStatus(raw: string | undefined): Swarm.ToolStatus {
  if (raw === "error" || raw === "failed") return "error"

  if (raw === "running" || raw === "streaming" || raw === "pending") return "running"

  return "completed"
}

function syncRemoteWorkerTools(input: {
  readonly dataDir: string
  readonly swarm: SwarmStore.StoredSwarm
  readonly member: SwarmStore.StoredMember
  readonly messages: readonly RemoteRichMessageInfo[]
}): void {
  const chronological = [...input.messages].reverse()
  const latestUserIndex = chronological.findLastIndex((msg) => msg.type === "user")
  const turnMessages = latestUserIndex >= 0 ? chronological.slice(latestUserIndex + 1) : chronological
  let changed = false

  for (const msg of turnMessages) {
    if (msg.type !== "assistant" && msg.type !== "step") continue

    if (!input.member.model && msg.model?.providerID && msg.model?.id) {
      input.member.model = `${msg.model.providerID}/${msg.model.id}${msg.model.variant ? `#${msg.model.variant}` : ""}`
      changed = true
    }

    const parts = msg.content ?? []

    for (let idx = 0; idx < parts.length; idx += 1) {
      const part = parts[idx]

      if (!part || part.type !== "tool") continue
      const toolName = part.name ?? part.tool ?? "tool"
      const toolID = part.id ?? `${msg.id ?? "remote"}:tool:${idx}`
      const status = mapRemoteToolStatus(part.state?.status)
      const summary = SwarmStore.summarizeToolInput(toolName, part.state?.input)
      const prev = input.member.tools.find((item) => item.id === toolID)

      if (prev && prev.status === status && (summary === undefined || prev.summary === summary)) continue

      SwarmStore.upsertToolActivity(input.member, {
        id: toolID,
        name: toolName,
        status,
        ...(summary ? { summary } : {}),
      })
      changed = true
    }
  }

  if (changed) {
    saveAndNotify(input.dataDir, input.swarm)
  }
}

function interruptRemoteSessionBestEffort(remote: RemoteServer.Target | undefined, sessionID: string): Promise<void> {
  if (!remote || !sessionID) return Promise.resolve()

  return RemoteServer.fetchJson(
    remote,
    `/api/session/${encodeURIComponent(sessionID)}/interrupt`,
    { method: "POST" },
    5_000,
  )
    .then(() => undefined)
    .catch(() => undefined)
}

function readMetadataString(metadata: Record<string, unknown> | undefined, key: string): string | undefined {
  const raw = metadata?.[key]

  return typeof raw === "string" && raw.trim() ? raw.trim() : undefined
}

const resolveRootSession = Effect.fn("Swarm.resolveRootSession")(function* (input: {
  readonly sessions: Session.Interface
  readonly sessionID: string
}) {
  const mapped = sessionToMember.get(input.sessionID)

  if (mapped && mapped.swarmID !== input.sessionID) {
    return yield* input.sessions.get(SessionSchema.ID.make(mapped.swarmID))
  }

  const info = yield* input.sessions.get(SessionSchema.ID.make(input.sessionID))
  const rootFromMeta = readMetadataString(info.metadata, Swarm.SWARM_ROOT_SESSION_METADATA_KEY)

  if (rootFromMeta && rootFromMeta !== info.id) {
    return yield* input.sessions.get(SessionSchema.ID.make(rootFromMeta))
  }

  return info
})

export const ensureSwarmForRootSession = Effect.fn("Swarm.ensureSwarmForRootSession")(function* (input: {
  readonly dataDir: string
  readonly session: SessionSchema.Info
}) {
  const existing = loadSwarm(input.dataDir, input.session.id)

  if (existing) {
    const leader = existing.members.find((item) => item.name === Swarm.LEADER_NAME)
    const modelStr = formatModelRef(input.session.model)

    if (leader && modelStr && leader.model !== modelStr) {
      leader.model = modelStr
      saveAndNotify(input.dataDir, existing)
    }

    return existing
  }

  const inflight = ensuringSwarms.get(input.session.id)

  if (inflight) {
    return yield* Effect.promise(() => inflight)
  }

  const createPromise = (async (): Promise<SwarmStore.StoredSwarm> => {
    const directory = SwarmStore.normalizeDirectory(input.session.location.directory)
    const gitAvailable = await SwarmWorktree.isGitRepoWithHead(directory)

    // Re-check synchronously after async git check in case another fiber loaded/created it first.
    const raced = loadSwarm(input.dataDir, input.session.id)

    if (raced) return raced

    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, directory)
    const now = Date.now()
    const leaderModel = formatModelRef(input.session.model) ?? draft.leaderModel

    const members: SwarmStore.StoredMember[] = [
      {
        name: Swarm.LEADER_NAME,
        role: "leader",
        sessionID: input.session.id,
        ...(leaderModel ? { model: leaderModel } : {}),
        workspace: "inherit",
        status: "idle",
        tools: [],
        lastSeenMessageIndex: 0,
        createdAt: now,
        updatedAt: now,
      },
      ...draft.workers.map(
        (worker): SwarmStore.StoredMember => ({
          name: worker.name,
          role: "worker",
          sessionID: "",
          ...(worker.model ? { model: worker.model } : {}),
          ...(worker.brief ? { brief: worker.brief } : {}),
          workspace: !worker.target && worker.workspace === "worktree" && gitAvailable ? "worktree" : "inherit",
          ...(worker.target ? { target: { ...worker.target } } : {}),
          status: "waiting",
          tools: [],
          lastSeenMessageIndex: 0,
          createdAt: worker.createdAt,
          updatedAt: now,
        }),
      ),
    ]

    // Consume pre-added draft workers so the next fresh team starts clean while keeping leader model preference.
    if (draft.workers.length > 0 && directory) {
      draftStore.projects[directory] = {
        ...(draft.leaderModel ? { leaderModel: draft.leaderModel } : {}),
        workers: [],
      }
      SwarmStore.writeDraftStoreSync(input.dataDir, draftStore)
    }

    const swarm: SwarmStore.StoredSwarm = {
      version: 1,
      swarmID: input.session.id,
      directory,
      ...(input.session.title ? { title: input.session.title } : {}),
      gitAvailable,
      members,
      messages: [],
      tasks: [],
      autoWakeChainCount: 0,
      createdAt: now,
      updatedAt: now,
    }

    saveAndNotify(input.dataDir, swarm)

    return swarm
  })()

  ensuringSwarms.set(input.session.id, createPromise)

  return yield* Effect.promise(() =>
    createPromise.finally(() => {
      if (ensuringSwarms.get(input.session.id) === createPromise) {
        ensuringSwarms.delete(input.session.id)
      }
    }),
  )
})

export const resolveSwarmForSession = Effect.fn("Swarm.resolveSwarmForSession")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly sessionID: string
}) {
  const mapped = sessionToMember.get(input.sessionID)

  if (mapped) {
    const swarm = loadSwarm(input.dataDir, mapped.swarmID)
    const member = swarm?.members.find((item) => item.name === mapped.memberName)

    if (swarm && member) return { swarm, member }
  }

  const session = yield* input.sessions.get(SessionSchema.ID.make(input.sessionID)).pipe(Effect.option)

  if (Option.isNone(session)) return undefined
  const info = session.value
  const rootID = readMetadataString(info.metadata, Swarm.SWARM_ROOT_SESSION_METADATA_KEY)
  const memberName = readMetadataString(info.metadata, Swarm.SWARM_MEMBER_METADATA_KEY)

  if (rootID && memberName) {
    const swarm = loadSwarm(input.dataDir, rootID)
    const member = swarm?.members.find((item) => item.name === memberName)

    if (
      swarm &&
      member &&
      !member.target &&
      member.status !== "killed" &&
      (!member.sessionID || member.sessionID === info.id)
    ) {
      if (!member.sessionID) member.sessionID = info.id
      indexSwarmMembers(swarm)

      return { swarm, member }
    }
  }

  if (!info.parentID && Subagent.readCollaborationMode(info.metadata) === "swarm") {
    const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: info })
    const member = swarm.members.find((item) => item.name === Swarm.LEADER_NAME)

    if (member) return { swarm, member }
  }

  return undefined
})

export const materializeWorkerSession = Effect.fn("Swarm.materializeWorkerSession")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly swarm: SwarmStore.StoredSwarm
  readonly member: SwarmStore.StoredMember
}) {
  const { swarm, member } = input

  if (member.sessionID) return SessionSchema.ID.make(member.sessionID)

  const lockKey = `${swarm.swarmID}\u0000${member.name}`
  const existingPromise = materializingWorkers.get(lockKey)

  if (existingPromise) {
    return yield* Effect.tryPromise({
      try: () => existingPromise,
      catch: (error) => (error instanceof Error ? error : new Error(String(error))),
    })
  }

  const deferred = Promise.withResolvers<SessionSchema.ID>()
  materializingWorkers.set(lockKey, deferred.promise)

  const work = Effect.gen(function* () {
    if (member.sessionID) return SessionSchema.ID.make(member.sessionID)

    if (member.target) {
      const remote = resolveRemoteTarget(member.target.serverKey) ?? resolveRemoteTarget(member.target.serverName)

      if (!remote) {
        const label = member.target.serverName ?? member.target.serverKey

        return yield* Effect.fail(
          new Error(`Remote SSH server "${label}" is not connected. Connect it in Pigu before waking @${member.name}.`),
        )
      }

      const targetDir = yield* Effect.promise(() => resolveRemoteDirectory(remote, member.target?.directory))
      const created = yield* Effect.tryPromise({
        try: () =>
          createRemoteWorkerSession({
            remote,
            swarmID: swarm.swarmID,
            member,
            targetDirectory: targetDir,
          }),
        catch: (error) =>
          new Error(
            `Failed to create remote Team worker "${member.name}" on "${remote.name}": ${error instanceof Error ? error.message : String(error)}`,
          ),
      })

      member.sessionID = created.sessionID
      member.workspace = "inherit"
      member.target = {
        serverKey: remote.key,
        serverName: remote.name,
        ...(created.directory ? { directory: created.directory } : {}),
      }

      if (!member.model && created.model) {
        member.model = created.model
      }

      member.updatedAt = Date.now()
      saveAndNotify(input.dataDir, swarm)

      return SessionSchema.ID.make(created.sessionID)
    }

    const rootSession = yield* input.sessions.get(SessionSchema.ID.make(swarm.swarmID))
    let createdWorktree: SwarmWorktree.CreatedWorktree | undefined

    if (member.workspace === "worktree" && swarm.gitAvailable && !member.worktree) {
      createdWorktree = yield* Effect.tryPromise({
        try: () =>
          SwarmWorktree.create({
            baseDirectory: swarm.directory,
            dataDirectory: input.dataDir,
            swarmID: swarm.swarmID,
            workerName: member.name,
          }),
        catch: (error) => new Error(error instanceof Error ? error.message : String(error)),
      })

      member.worktree = {
        directory: createdWorktree.directory,
        branch: createdWorktree.branch,
        changedFiles: 0,
        files: [],
        merged: false,
      }
      member.worktreeBaseCommit = createdWorktree.baseCommit
    }

    const parsedModel = parseModelRefString(member.model) ?? rootSession.model
    const child = yield* input.sessions.create({
      parentID: SessionSchema.ID.make(swarm.swarmID),
      title: `swarm:${member.name}`,
      agent: rootSession.agent,
      model: parsedModel,
      permissions: WORKER_PERMISSIONS,
      metadata: {
        [Subagent.COLLABORATION_MODE_METADATA_KEY]: "swarm",
        [Swarm.SWARM_ROOT_SESSION_METADATA_KEY]: swarm.swarmID,
        [Swarm.SWARM_MEMBER_METADATA_KEY]: member.name,
        [Swarm.SWARM_ROLE_METADATA_KEY]: "worker",
      },
    })

    if (member.worktree?.directory) {
      const moved = yield* input.sessions
        .move({
          sessionID: child.id,
          directory: AbsolutePath.make(member.worktree.directory),
        })
        .pipe(
          Effect.andThen(input.sessions.wait(child.id)),
          Effect.as(true),
          Effect.catchCause((cause) =>
            Effect.gen(function* () {
              yield* Effect.logWarning("failed to move swarm worker to worktree", { cause })

              if (createdWorktree) {
                yield* Effect.promise(() =>
                  SwarmWorktree.remove({
                    baseDirectory: swarm.directory,
                    worktreeDirectory: createdWorktree!.directory,
                    branch: createdWorktree!.branch,
                  }),
                )
                member.worktree = undefined
                member.worktreeBaseCommit = undefined
              }

              return false
            }),
          ),
        )

      if (!moved) {
        return yield* Effect.fail(new Error(`Failed to move worker "${member.name}" into its isolated Git worktree.`))
      }
    }

    member.sessionID = child.id

    if (!member.model) {
      member.model = formatModelRef(child.model)
    }

    member.updatedAt = Date.now()
    saveAndNotify(input.dataDir, swarm)

    return child.id
  })

  return yield* work.pipe(
    Effect.tap((sessionID) =>
      Effect.sync(() => {
        if (materializingWorkers.get(lockKey) === deferred.promise) {
          materializingWorkers.delete(lockKey)
        }

        deferred.resolve(sessionID)
      }),
    ),
    Effect.tapCause((cause) =>
      Effect.sync(() => {
        if (materializingWorkers.get(lockKey) === deferred.promise) {
          materializingWorkers.delete(lockKey)
        }

        deferred.reject(new Error(formatCauseMessage(cause)))
      }),
    ),
  )
})

async function runRemoteWorkerWaitAndBridge(input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly swarm: SwarmStore.StoredSwarm
  readonly member: SwarmStore.StoredMember
  readonly remote: RemoteServer.Target
  readonly sessionID: string
  readonly controller: AbortController
}): Promise<void> {
  const { dataDir, sessions, swarm, member, remote, sessionID, controller } = input

  const isStillCurrentTurn = () =>
    !controller.signal.aborted && member.status !== "killed" && member.sessionID === sessionID

  const pollTools = () =>
    RemoteServer.fetchJson<{ data?: RemoteRichMessageInfo[] }>(
      remote,
      `/api/session/${encodeURIComponent(sessionID)}/message?order=desc&limit=8`,
      { signal: controller.signal },
      10_000,
    )
      .then((resp) => {
        if (!isStillCurrentTurn()) return
        syncRemoteWorkerTools({ dataDir, swarm, member, messages: resp.data ?? [] })
      })
      .catch(() => undefined)

  const timer = setInterval(() => {
    void pollTools()
  }, REMOTE_TOOL_POLL_INTERVAL_MS)

  const waitOutcome = await RemoteServer.fetchJson(
    remote,
    `/api/experimental/session/${encodeURIComponent(sessionID)}/wait`,
    { method: "POST", signal: controller.signal },
    600_000,
  )
    .then(() => ({ ok: true as const }))
    .catch((error) => ({ ok: false as const, error }))

  clearInterval(timer)

  if (!isStillCurrentTurn()) {
    clearRemoteTurnController(swarm.swarmID, member.name, controller)

    if (controller.signal.reason !== "superseded") {
      await interruptRemoteSessionBestEffort(remote, sessionID)
    }

    return
  }

  if (!waitOutcome.ok) {
    clearRemoteTurnController(swarm.swarmID, member.name, controller)
    controller.abort()
    await interruptRemoteSessionBestEffort(remote, sessionID)

    if (member.status === "killed" || member.sessionID !== sessionID) return

    const message = waitOutcome.error instanceof Error ? waitOutcome.error.message : String(waitOutcome.error)
    member.status = "error"
    member.lastError = message
    member.updatedAt = Date.now()
    SwarmStore.appendBoardMessage(swarm, {
      from: "system",
      kind: "system",
      explicitMentions: [],
      text: `@${member.name} (${remote.name}) 执行失败：${message}`,
    })
    saveAndNotify(dataDir, swarm)

    return
  }

  const messagesResp = await RemoteServer.fetchJson<{ data?: RemoteRichMessageInfo[] }>(
    remote,
    `/api/session/${encodeURIComponent(sessionID)}/message?order=desc&limit=12`,
    { signal: controller.signal },
    30_000,
  ).catch((error) => ({ error }))

  clearRemoteTurnController(swarm.swarmID, member.name, controller)

  if (!isStillCurrentTurn()) return

  controller.abort()

  if ("error" in messagesResp) {
    const message = messagesResp.error instanceof Error ? messagesResp.error.message : String(messagesResp.error)
    member.status = "error"
    member.lastError = message
    member.updatedAt = Date.now()
    SwarmStore.appendBoardMessage(swarm, {
      from: "system",
      kind: "system",
      explicitMentions: [],
      text: `@${member.name} (${remote.name}) 读取结果失败：${message}`,
    })
    saveAndNotify(dataDir, swarm)

    return
  }

  const remoteMessages = messagesResp.data ?? []
  syncRemoteWorkerTools({ dataDir, swarm, member, messages: remoteMessages })
  const extracted = SubagentRemote.extractRemoteAssistantResult(remoteMessages)

  if (extracted.error) {
    member.status = "error"
    member.lastError = extracted.error
    member.updatedAt = Date.now()
    SwarmStore.appendBoardMessage(swarm, {
      from: "system",
      kind: "system",
      explicitMentions: [],
      text: `@${member.name} (${remote.name}) 执行失败：${extracted.error}`,
    })
    saveAndNotify(dataDir, swarm)

    return
  }

  member.status = "waiting"
  member.lastError = undefined
  member.updatedAt = Date.now()
  saveAndNotify(dataDir, swarm)

  const replyText = extracted.text?.trim()

  if (!replyText || replyText === SubagentCompletion.NO_TEXT) return

  await Effect.runPromise(
    postAndWake({
      dataDir,
      sessions,
      swarmID: swarm.swarmID,
      from: member.name,
      text: replyText,
      kind: "chat",
      skipWakeForSessionID: sessionID,
    }).pipe(Effect.ignore),
  )
}

const wakeRecipients = (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly swarm: SwarmStore.StoredSwarm
  readonly messageID: string
  readonly recipients: readonly SwarmStore.StoredMember[]
}): Effect.Effect<string[]> =>
  Effect.gen(function* () {
    const deliveredTo: string[] = []

    for (const recipient of input.recipients) {
      const sessionID = yield* materializeWorkerSession({
        dataDir: input.dataDir,
        sessions: input.sessions,
        swarm: input.swarm,
        member: recipient,
      }).pipe(
        Effect.catchCause((cause) =>
          Effect.sync(() => {
            const message = formatCauseMessage(cause)
            recipient.status = "error"
            recipient.lastError = message
            recipient.updatedAt = Date.now()
            SwarmStore.appendBoardMessage(input.swarm, {
              from: "system",
              kind: "system",
              explicitMentions: [],
              text: `@${recipient.name} 启动失败：${message}`,
            })
            saveAndNotify(input.dataDir, input.swarm)

            return undefined
          }),
        ),
      )

      if (!sessionID) continue
      const { delta, nextIndex } = SwarmStore.peekUnreadBoardDelta(input.swarm, recipient)

      if (!delta) continue

      if (recipient.target) {
        const remote = resolveRemoteTarget(recipient.target.serverKey) ?? resolveRemoteTarget(recipient.target.serverName)

        if (!remote) {
          const message = `Remote SSH server "${recipient.target.serverName ?? recipient.target.serverKey}" is offline.`
          recipient.status = "error"
          recipient.lastError = message
          recipient.updatedAt = Date.now()
          SwarmStore.appendBoardMessage(input.swarm, {
            from: "system",
            kind: "system",
            explicitMentions: [],
            text: `@${recipient.name} 启动失败：${message}`,
          })
          saveAndNotify(input.dataDir, input.swarm)
          continue
        }

        const isFirstTurn = !recipient.remoteInitialized
        const requestedDir = recipient.target.directory
        const remotePrompt = SwarmStore.buildRemoteWorkerPrompt({
          swarm: input.swarm,
          member: recipient,
          serverName: remote.name,
          remoteDirectory: requestedDir,
          delta,
          isFirstTurn,
        })

        recipient.status = "working"
        recipient.lastError = undefined
        recipient.remoteInitialized = true
        recipient.updatedAt = Date.now()
        saveAndNotify(input.dataDir, input.swarm)

        const promptOutcome = yield* Effect.tryPromise({
          try: () =>
            RemoteServer.fetchJson(
              remote,
              `/api/session/${encodeURIComponent(sessionID)}/prompt`,
              {
                method: "POST",
                body: JSON.stringify({ text: remotePrompt }),
              },
              30_000,
            ),
          catch: (error) => new Error(error instanceof Error ? error.message : String(error)),
        }).pipe(
          Effect.as({ ok: true as const, sessionID }),
          Effect.catchCause((cause) => Effect.succeed({ ok: false as const, message: formatCauseMessage(cause) })),
        )

        let activeRemoteSessionID: string | undefined = promptOutcome.ok ? promptOutcome.sessionID : undefined
        let promptError = promptOutcome.ok ? undefined : promptOutcome.message

        // If the requested remote directory does not exist yet on the SSH host,
        // recreate the remote session from its nearest existing parent (or host default) and retry once.
        if (!activeRemoteSessionID && isFirstTurn && requestedDir && promptError && isLocationNotFoundError(promptError)) {
          yield* Effect.promise(() => deleteRemoteSessionBestEffort(remote, sessionID))
          const parentDir = path.posix.dirname(requestedDir.replaceAll("\\", "/"))
          const fallbacks: Array<string | undefined> =
            parentDir && parentDir !== "." && parentDir !== requestedDir ? [parentDir, undefined] : [undefined]

          for (const fallbackDir of fallbacks) {
            const retried = yield* Effect.tryPromise({
              try: async () => {
                const recreated = await createRemoteWorkerSession({
                  remote,
                  swarmID: input.swarm.swarmID,
                  member: recipient,
                  targetDirectory: fallbackDir,
                })
                const fallbackNotice = `[Note: Requested directory "${requestedDir}" does not exist yet on ${remote.name}; starting in "${recreated.directory ?? "remote default"}" instead. Create "${requestedDir}" first if your task writes there.]`
                const retryPrompt = SwarmStore.buildRemoteWorkerPrompt({
                  swarm: input.swarm,
                  member: recipient,
                  serverName: remote.name,
                  remoteDirectory: recreated.directory,
                  delta: `${fallbackNotice}\n\n${delta}`,
                  isFirstTurn: true,
                })

                await RemoteServer.fetchJson(
                  remote,
                  `/api/session/${encodeURIComponent(recreated.sessionID)}/prompt`,
                  {
                    method: "POST",
                    body: JSON.stringify({ text: retryPrompt }),
                  },
                  30_000,
                ).catch(async (err) => {
                  await deleteRemoteSessionBestEffort(remote, recreated.sessionID)
                  throw err
                })

                return recreated
              },
              catch: (error) => new Error(error instanceof Error ? error.message : String(error)),
            }).pipe(
              Effect.map((recreated) => ({ ok: true as const, recreated })),
              Effect.catchCause((cause) => Effect.succeed({ ok: false as const, message: formatCauseMessage(cause) })),
            )

            if (retried.ok) {
              activeRemoteSessionID = retried.recreated.sessionID
              promptError = undefined
              recipient.sessionID = retried.recreated.sessionID
              recipient.target = {
                serverKey: remote.key,
                serverName: remote.name,
                ...(retried.recreated.directory ? { directory: retried.recreated.directory } : {}),
              }
              if (!recipient.model && retried.recreated.model) {
                recipient.model = retried.recreated.model
              }
              recipient.updatedAt = Date.now()
              saveAndNotify(input.dataDir, input.swarm)
              break
            }

            promptError = retried.message
          }
        }

        if (!activeRemoteSessionID) {
          const message = promptError ?? "Failed to prompt remote Team worker."
          recipient.status = "error"
          recipient.lastError = message
          recipient.remoteInitialized = !isFirstTurn
          recipient.updatedAt = Date.now()
          SwarmStore.appendBoardMessage(input.swarm, {
            from: "system",
            kind: "system",
            explicitMentions: [],
            text: `@${recipient.name} (${remote.name}) 启动失败：${message}`,
          })
          saveAndNotify(input.dataDir, input.swarm)
          continue
        }

        recipient.lastSeenMessageIndex = nextIndex
        saveAndNotify(input.dataDir, input.swarm)

        const controller = new AbortController()
        registerRemoteTurnController(input.swarm.swarmID, recipient.name, controller)
        void runRemoteWorkerWaitAndBridge({
          dataDir: input.dataDir,
          sessions: input.sessions,
          swarm: input.swarm,
          member: recipient,
          remote,
          sessionID: activeRemoteSessionID,
          controller,
        })

        deliveredTo.push(recipient.name)
        continue
      }

      const promptText =
        recipient.role === "worker" && recipient.brief && recipient.tools.length === 0
          ? [`[Your assignment (@${recipient.name}): ${recipient.brief}]`, "", delta].join("\n")
          : delta

      recipient.status = "working"
      recipient.lastError = undefined
      recipient.updatedAt = Date.now()
      postedInTurn.delete(sessionID)
      saveAndNotify(input.dataDir, input.swarm)

      const prompted = yield* input.sessions
        .prompt({
          sessionID,
          text: promptText,
          metadata: {
            [Swarm.SWARM_BOARD_MSG_METADATA_KEY]: input.messageID,
          },
        })
        .pipe(
          Effect.as(true),
          Effect.catchCause((cause) =>
            Effect.sync(() => {
              recipient.status = "error"
              recipient.lastError = formatCauseMessage(cause)
              recipient.updatedAt = Date.now()
              saveAndNotify(input.dataDir, input.swarm)

              return false
            }),
          ),
        )

      if (prompted) {
        recipient.lastSeenMessageIndex = nextIndex
        deliveredTo.push(recipient.name)
      }
    }

    return deliveredTo
  }).pipe(Effect.withSpan("Swarm.wakeRecipients"))

export const postAndWake = Effect.fn("Swarm.postAndWake")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly swarmID: string
  readonly from: string
  readonly text: string
  readonly kind?: Swarm.MessageKind
  readonly explicitMentions?: readonly string[]
  readonly skipWakeForSessionID?: string
}) {
  const text = input.text.trim()

  if (!text) {
    const existing = loadSwarm(input.dataDir, input.swarmID)

    return {
      deliveredTo: [] as string[],
      snapshot: existing
        ? SwarmStore.toSnapshot(existing)
        : SwarmStore.draftToSnapshot({ directory: "", gitAvailable: false, draft: { workers: [] } }),
    }
  }

  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.swarmID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const message = SwarmStore.appendBoardMessage(swarm, {
    from: input.from,
    text,
    kind: input.kind,
    explicitMentions: input.explicitMentions,
  })

  if (input.from === "user") {
    swarm.autoWakeChainCount = 0
  }

  const senderMember = swarm.members.find((item) => item.name === input.from)

  if (senderMember) {
    senderMember.lastSeenMessageIndex = swarm.messages.length

    // Only chat posts satisfy the turn's visible response; addWorker briefs must not silence leader's final reply.
    if (senderMember.sessionID && input.kind !== "brief") {
      markPostedInTurn(senderMember.sessionID)
    }
  }

  const recipients = SwarmStore.resolveWakeRecipients(swarm, message).filter(
    (member) => !input.skipWakeForSessionID || member.sessionID !== input.skipWakeForSessionID,
  )

  if (input.from !== "user" && recipients.length > 0) {
    if (swarm.autoWakeChainCount >= SwarmStore.MAX_AUTO_WAKE_CHAIN) {
      SwarmStore.appendBoardMessage(swarm, {
        from: "system",
        kind: "system",
        explicitMentions: [],
        text: `已达到单轮自动协作上限（${SwarmStore.MAX_AUTO_WAKE_CHAIN} 次唤醒），请发送消息继续。`,
      })

      return {
        deliveredTo: [] as string[],
        snapshot: saveAndNotify(input.dataDir, swarm),
      }
    }

    swarm.autoWakeChainCount += recipients.length
  }

  saveAndNotify(input.dataDir, swarm)
  const deliveredTo = yield* wakeRecipients({
    dataDir: input.dataDir,
    sessions: input.sessions,
    swarm,
    messageID: message.id,
    recipients,
  })

  return {
    deliveredTo,
    snapshot: saveAndNotify(input.dataDir, swarm),
  }
})

export const addWorker = Effect.fn("Swarm.addWorker")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly directory: string
  readonly sessionID?: string
  readonly callerName?: string
  readonly name: string
  readonly brief?: string
  readonly model?: string
  readonly workspace?: Swarm.WorkspaceMode
  readonly serverKey?: string
  readonly serverName?: string
  readonly targetDirectory?: string
}) {
  const normalizedName = Swarm.normalizeWorkerName(input.name)

  if (!Swarm.isValidWorkerName(normalizedName)) {
    return yield* Effect.fail(
      new Error(
        `Invalid worker name "${input.name}". Use 1-24 lowercase letters, digits, '-' or '_' (cannot be leader/all/user).`,
      ),
    )
  }

  const rawServer = input.serverKey?.trim() || input.serverName?.trim()
  let resolvedTarget: Swarm.Target | undefined

  if (rawServer) {
    const remote = resolveRemoteTarget(rawServer)

    if (!remote) {
      const available = RemoteServer.list().map((item) => item.name)
      const hint = available.length > 0 ? ` Connected SSH servers: ${available.join(", ")}.` : " No SSH servers connected."

      return yield* Effect.fail(new Error(`Remote SSH server "${rawServer}" is not connected.${hint}`))
    }

    const cleanDir = input.targetDirectory?.trim()
    resolvedTarget = {
      serverKey: remote.key,
      serverName: remote.name,
      ...(cleanDir ? { directory: cleanDir } : {}),
    }
  }

  const dir = SwarmStore.normalizeDirectory(input.directory)

  if (!input.sessionID) {
    const gitAvailable = yield* Effect.promise(() => SwarmWorktree.isGitRepoWithHead(dir))
    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, dir)

    if (draft.workers.some((item) => item.name === normalizedName)) {
      return yield* Effect.fail(new Error(`Worker "${normalizedName}" already exists.`))
    }

    draft.workers.push({
      name: normalizedName,
      ...(input.model?.trim() ? { model: input.model.trim() } : {}),
      ...(input.brief?.trim() ? { brief: input.brief.trim() } : {}),
      workspace: !resolvedTarget && input.workspace === "worktree" && gitAvailable ? "worktree" : "inherit",
      ...(resolvedTarget ? { target: resolvedTarget } : {}),
      createdAt: Date.now(),
    })

    if (dir) {
      draftStore.projects[dir] = draft
      SwarmStore.writeDraftStoreSync(input.dataDir, draftStore)
    }

    const snapshot = SwarmStore.draftToSnapshot({ directory: dir, gitAvailable, draft })
    emitDraftChanged(dir, snapshot)

    return snapshot
  }

  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })

  if (swarm.members.some((item) => item.name === normalizedName && item.status !== "killed")) {
    return yield* Effect.fail(new Error(`Worker "${normalizedName}" already exists in this team.`))
  }

  const now = Date.now()
  const desiredWorkspace: Swarm.WorkspaceMode =
    !resolvedTarget && input.workspace === "worktree" && swarm.gitAvailable ? "worktree" : "inherit"

  const worker: SwarmStore.StoredMember = {
    name: normalizedName,
    role: "worker",
    sessionID: "",
    ...(input.model?.trim() ? { model: input.model.trim() } : {}),
    ...(input.brief?.trim() ? { brief: input.brief.trim() } : {}),
    workspace: desiredWorkspace,
    ...(resolvedTarget ? { target: resolvedTarget } : {}),
    status: "waiting",
    tools: [],
    lastSeenMessageIndex: swarm.messages.length,
    createdAt: now,
    updatedAt: now,
  }

  // Replace previously killed worker with the same name cleanly so roster stays tidy.
  const killedIndex = swarm.members.findIndex((item) => item.name === normalizedName && item.status === "killed")
  const previousKilled = killedIndex >= 0 ? swarm.members[killedIndex] : undefined

  if (killedIndex >= 0) swarm.members.splice(killedIndex, 1)
  swarm.members.push(worker)
  saveAndNotify(input.dataDir, swarm)

  yield* materializeWorkerSession({
    dataDir: input.dataDir,
    sessions: input.sessions,
    swarm,
    member: worker,
  }).pipe(
    Effect.tapCause(() =>
      Effect.sync(() => {
        const addedIndex = swarm.members.indexOf(worker)

        if (addedIndex >= 0) swarm.members.splice(addedIndex, 1)

        if (previousKilled) swarm.members.push(previousKilled)
        saveAndNotify(input.dataDir, swarm)
      }),
    ),
  )

  if (worker.brief) {
    const res = yield* postAndWake({
      dataDir: input.dataDir,
      sessions: input.sessions,
      swarmID: swarm.swarmID,
      from: input.callerName ?? Swarm.LEADER_NAME,
      kind: "brief",
      explicitMentions: [worker.name],
      text: `@${worker.name} ${worker.brief}`,
    })

    return res.snapshot
  }

  return saveAndNotify(input.dataDir, swarm)
})

export const removeWorker = Effect.fn("Swarm.removeWorker")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly directory: string
  readonly sessionID?: string
  readonly name: string
}) {
  const normalizedName = Swarm.normalizeWorkerName(input.name)

  if (normalizedName === Swarm.LEADER_NAME) {
    return yield* Effect.fail(new Error("Cannot remove leader."))
  }

  const dir = SwarmStore.normalizeDirectory(input.directory)

  if (!input.sessionID) {
    const gitAvailable = yield* Effect.promise(() => SwarmWorktree.isGitRepoWithHead(dir))
    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, dir)
    draft.workers = draft.workers.filter((item) => item.name !== normalizedName)

    if (dir) {
      draftStore.projects[dir] = draft
      SwarmStore.writeDraftStoreSync(input.dataDir, draftStore)
    }

    const snapshot = SwarmStore.draftToSnapshot({ directory: dir, gitAvailable, draft })
    emitDraftChanged(dir, snapshot)

    return snapshot
  }

  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const member = swarm.members.find((item) => item.name === normalizedName)

  if (!member) return SwarmStore.toSnapshot(swarm)

  if (member.target) {
    abortRemoteTurn(swarm.swarmID, member.name)

    if (member.sessionID) {
      const remote = resolveRemoteTarget(member.target.serverKey) ?? resolveRemoteTarget(member.target.serverName)
      yield* Effect.promise(() => interruptRemoteSessionBestEffort(remote, member.sessionID))
    }
  }

  if (!member.target && member.sessionID) {
    const childID = SessionSchema.ID.make(member.sessionID)
    yield* input.sessions.interrupt(childID).pipe(Effect.ignore)
    yield* input.sessions.wait(childID).pipe(Effect.timeoutOption("5 seconds"), Effect.ignore)
    sessionToMember.delete(member.sessionID)
  }

  if (member.worktree?.directory) {
    yield* Effect.promise(() =>
      SwarmWorktree.remove({
        baseDirectory: swarm.directory,
        worktreeDirectory: member.worktree!.directory,
        branch: member.worktree!.branch,
      }),
    )
    member.worktree = undefined
  }

  member.status = "killed"
  member.updatedAt = Date.now()
  SwarmStore.appendBoardMessage(swarm, {
    from: "system",
    kind: "system",
    explicitMentions: [],
    text: `@${member.name} 已离开 Team`,
  })

  return saveAndNotify(input.dataDir, swarm)
})

export const setMemberModel = Effect.fn("Swarm.setMemberModel")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly directory: string
  readonly sessionID?: string
  readonly name: string
  readonly model: string
}) {
  const normalizedName = Swarm.normalizeWorkerName(input.name)
  const model = input.model.trim()
  const dir = SwarmStore.normalizeDirectory(input.directory)

  if (!input.sessionID) {
    const gitAvailable = yield* Effect.promise(() => SwarmWorktree.isGitRepoWithHead(dir))
    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, dir)

    if (normalizedName === Swarm.LEADER_NAME) {
      draft.leaderModel = model || undefined
    }

    if (normalizedName !== Swarm.LEADER_NAME) {
      const target = draft.workers.find((item) => item.name === normalizedName)

      if (target) target.model = model || undefined
    }

    if (dir) {
      draftStore.projects[dir] = draft
      SwarmStore.writeDraftStoreSync(input.dataDir, draftStore)
    }

    const snapshot = SwarmStore.draftToSnapshot({ directory: dir, gitAvailable, draft })
    emitDraftChanged(dir, snapshot)

    return snapshot
  }

  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const member = swarm.members.find((item) => item.name === normalizedName)

  if (!member) return SwarmStore.toSnapshot(swarm)
  member.model = model || undefined
  member.updatedAt = Date.now()

  const parsed = parseModelRefString(model)

  if (parsed && member.sessionID) {
    if (member.target) {
      const remote = resolveRemoteTarget(member.target.serverKey) ?? resolveRemoteTarget(member.target.serverName)

      if (remote) {
        yield* Effect.promise(() =>
          RemoteServer.fetchJson(
            remote,
            `/api/session/${encodeURIComponent(member.sessionID)}/model`,
            {
              method: "POST",
              body: JSON.stringify({ model: parsed }),
            },
            15_000,
          ).catch(() => undefined),
        )
      }
    }

    if (!member.target) {
      yield* input.sessions
        .switchModel({ sessionID: SessionSchema.ID.make(member.sessionID), model: parsed })
        .pipe(Effect.ignore)
    }
  }

  return saveAndNotify(input.dataDir, swarm)
})

export const setMemberWorkspace = Effect.fn("Swarm.setMemberWorkspace")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly directory: string
  readonly sessionID?: string
  readonly name: string
  readonly workspace: Swarm.WorkspaceMode
}) {
  const normalizedName = Swarm.normalizeWorkerName(input.name)
  const dir = SwarmStore.normalizeDirectory(input.directory)

  if (!input.sessionID) {
    const gitAvailable = yield* Effect.promise(() => SwarmWorktree.isGitRepoWithHead(dir))
    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, dir)
    const target = draft.workers.find((item) => item.name === normalizedName)

    if (target && !target.target) {
      target.workspace = input.workspace === "worktree" && gitAvailable ? "worktree" : "inherit"
    }

    if (dir) {
      draftStore.projects[dir] = draft
      SwarmStore.writeDraftStoreSync(input.dataDir, draftStore)
    }

    const snapshot = SwarmStore.draftToSnapshot({ directory: dir, gitAvailable, draft })
    emitDraftChanged(dir, snapshot)

    return snapshot
  }

  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const member = swarm.members.find((item) => item.name === normalizedName)

  if (!member || member.role === "leader" || member.sessionID || member.target) {
    return SwarmStore.toSnapshot(swarm)
  }

  member.workspace = input.workspace === "worktree" && swarm.gitAvailable ? "worktree" : "inherit"
  member.updatedAt = Date.now()

  return saveAndNotify(input.dataDir, swarm)
})

export const setMemberTarget = Effect.fn("Swarm.setMemberTarget")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly directory: string
  readonly sessionID?: string
  readonly name: string
  readonly serverKey?: string
  readonly serverName?: string
  readonly targetDirectory?: string
}) {
  const normalizedName = Swarm.normalizeWorkerName(input.name)

  if (normalizedName === Swarm.LEADER_NAME) {
    return yield* Effect.fail(new Error("Leader runs on the local device and cannot be moved to SSH."))
  }

  const cleanKey = input.serverKey?.trim()
  const cleanDir = input.targetDirectory?.trim()
  const nextTarget: Swarm.Target | undefined = cleanKey
    ? {
        serverKey: cleanKey,
        ...(input.serverName?.trim() ? { serverName: input.serverName.trim() } : {}),
        ...(cleanDir ? { directory: cleanDir } : {}),
      }
    : undefined

  const dir = SwarmStore.normalizeDirectory(input.directory)

  if (!input.sessionID) {
    const gitAvailable = yield* Effect.promise(() => SwarmWorktree.isGitRepoWithHead(dir))
    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, dir)
    const worker = draft.workers.find((item) => item.name === normalizedName)

    if (worker) {
      const hostChanged = (worker.target?.serverKey ?? "") !== (nextTarget?.serverKey ?? "")
      worker.target = nextTarget

      if (nextTarget) worker.workspace = "inherit"

      if (hostChanged) worker.model = undefined
    }

    if (dir) {
      draftStore.projects[dir] = draft
      SwarmStore.writeDraftStoreSync(input.dataDir, draftStore)
    }

    const snapshot = SwarmStore.draftToSnapshot({ directory: dir, gitAvailable, draft })
    emitDraftChanged(dir, snapshot)

    return snapshot
  }

  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const member = swarm.members.find((item) => item.name === normalizedName)

  if (!member || member.role === "leader") return SwarmStore.toSnapshot(swarm)

  const prevServerKey = member.target?.serverKey ?? ""
  const prevDir = member.target?.directory ?? ""
  const nextServerKey = nextTarget?.serverKey ?? ""
  const nextDir = nextTarget?.directory ?? ""

  if (prevServerKey === nextServerKey && prevDir === nextDir) {
    if (member.target && nextTarget?.serverName && member.target.serverName !== nextTarget.serverName) {
      member.target = nextTarget
      member.updatedAt = Date.now()

      return saveAndNotify(input.dataDir, swarm)
    }

    return SwarmStore.toSnapshot(swarm)
  }

  // Interrupt active run before reassigning device or remote directory.
  if (member.target) {
    abortRemoteTurn(swarm.swarmID, member.name)

    if (member.sessionID) {
      const prevRemote = resolveRemoteTarget(member.target.serverKey) ?? resolveRemoteTarget(member.target.serverName)
      yield* Effect.promise(() => interruptRemoteSessionBestEffort(prevRemote, member.sessionID))
    }
  }

  if (!member.target && member.sessionID) {
    const childID = SessionSchema.ID.make(member.sessionID)
    yield* input.sessions.interrupt(childID).pipe(Effect.ignore)
    yield* input.sessions.wait(childID).pipe(Effect.timeoutOption("5 seconds"), Effect.ignore)
    sessionToMember.delete(member.sessionID)
  }

  if (nextTarget && member.worktree?.directory) {
    yield* Effect.promise(() =>
      SwarmWorktree.remove({
        baseDirectory: swarm.directory,
        worktreeDirectory: member.worktree!.directory,
        branch: member.worktree!.branch,
      }),
    )
    member.worktree = undefined
    member.worktreeBaseCommit = undefined
  }

  const hostChanged = prevServerKey !== nextServerKey
  member.target = nextTarget
  member.sessionID = ""
  member.remoteInitialized = false
  member.status = "waiting"
  member.lastError = undefined

  if (nextTarget) member.workspace = "inherit"

  if (hostChanged) member.model = undefined
  member.updatedAt = Date.now()

  return saveAndNotify(input.dataDir, swarm)
})

export const stopAll = Effect.fn("Swarm.stopAll")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly sessionID: string
}) {
  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })

  for (const member of swarm.members) {
    if (member.status === "killed" || !member.sessionID) continue

    if (member.target) {
      abortRemoteTurn(swarm.swarmID, member.name)
      const remote = resolveRemoteTarget(member.target.serverKey) ?? resolveRemoteTarget(member.target.serverName)
      yield* Effect.promise(() => interruptRemoteSessionBestEffort(remote, member.sessionID))
    }

    if (!member.target) {
      yield* input.sessions.interrupt(SessionSchema.ID.make(member.sessionID)).pipe(Effect.ignore)
    }

    if (member.status === "working") {
      member.status = "waiting"
      member.updatedAt = Date.now()
    }
  }

  SwarmStore.appendBoardMessage(swarm, {
    from: "system",
    kind: "system",
    explicitMentions: [],
    text: "已暂停 Team 内全部运行中的成员。",
  })

  return saveAndNotify(input.dataDir, swarm)
})

export const mergeWorktree = Effect.fn("Swarm.mergeWorktree")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly sessionID: string
  readonly name: string
}) {
  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const normalizedName = Swarm.normalizeWorkerName(input.name)
  const member = swarm.members.find((item) => item.name === normalizedName)

  if (!member?.worktree) {
    return {
      ok: false,
      message: `Member "${input.name}" does not have an isolated Git worktree.`,
      snapshot: SwarmStore.toSnapshot(swarm),
    } satisfies Swarm.MergeWorktreeResult
  }

  const outcome = yield* Effect.promise(() =>
    SwarmWorktree.merge({
      baseDirectory: swarm.directory,
      worktreeDirectory: member.worktree!.directory,
      branch: member.worktree!.branch,
      baseCommit: member.worktreeBaseCommit,
      workerName: member.name,
    }),
  )

  if (outcome.ok && outcome.mergedCommit) {
    member.worktreeBaseCommit = outcome.mergedCommit
  }

  const refreshed = yield* Effect.promise(() =>
    SwarmWorktree.inspect({
      directory: member.worktree!.directory,
      branch: member.worktree!.branch,
      baseCommit: member.worktreeBaseCommit,
      merged: outcome.ok ? true : member.worktree!.merged,
    }),
  )
  member.worktree = refreshed
  member.updatedAt = Date.now()

  if (outcome.ok && outcome.changedFiles.length > 0) {
    SwarmStore.appendBoardMessage(swarm, {
      from: "system",
      kind: "system",
      explicitMentions: [],
      text: `已将 @${member.name} 的 ${outcome.changedFiles.length} 个变更文件合并回主工作区。`,
    })
  }

  return {
    ok: outcome.ok,
    message: outcome.message,
    snapshot: saveAndNotify(input.dataDir, swarm),
  } satisfies Swarm.MergeWorktreeResult
})

export const worktreeDiff = Effect.fn("Swarm.worktreeDiff")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly sessionID: string
  readonly name: string
}) {
  const rootSession = yield* resolveRootSession({ sessions: input.sessions, sessionID: input.sessionID })
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const normalizedName = Swarm.normalizeWorkerName(input.name)
  const member = swarm.members.find((item) => item.name === normalizedName)

  if (!member?.worktree) {
    return { diff: "", files: [] } satisfies Swarm.WorktreeDiffResult
  }

  const result = yield* Effect.promise(() =>
    SwarmWorktree.diff({
      directory: member.worktree!.directory,
      baseCommit: member.worktreeBaseCommit,
    }),
  )

  return {
    diff: result.diff,
    files: [...result.files],
  } satisfies Swarm.WorktreeDiffResult
})

export const setTitle = Effect.fn("Swarm.setTitle")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly swarmID: string
  readonly title: string
}) {
  const rootSession = yield* input.sessions.get(SessionSchema.ID.make(input.swarmID))
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })
  const clean = input.title.trim()

  if (!clean) return SwarmStore.toSnapshot(swarm)
  swarm.title = clean
  swarm.updatedAt = Date.now()
  yield* input.sessions.rename({ sessionID: SessionSchema.ID.make(swarm.swarmID), title: clean }).pipe(Effect.ignore)

  return saveAndNotify(input.dataDir, swarm)
})

export const manageTask = Effect.fn("Swarm.manageTask")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly swarmID: string
  readonly callerName: string
  readonly action: "list" | "create" | "claim" | "update" | "complete"
  readonly id?: string
  readonly title?: string
  readonly description?: string
  readonly owner?: string
  readonly status?: Swarm.TaskStatus
  readonly dependsOn?: readonly string[]
}) {
  const rootSession = yield* input.sessions.get(SessionSchema.ID.make(input.swarmID))
  const swarm = yield* ensureSwarmForRootSession({ dataDir: input.dataDir, session: rootSession })

  if (input.action === "list") {
    return { tasks: swarm.tasks, snapshot: SwarmStore.toSnapshot(swarm) }
  }

  const now = Date.now()

  if (input.action === "create") {
    const title = input.title?.trim()

    if (!title) return yield* Effect.fail(new Error("Task title is required for create."))
    const task: Swarm.TaskItem = {
      id: SwarmStore.createTaskID(),
      title,
      ...(input.description?.trim() ? { description: input.description.trim() } : {}),
      status: input.status ?? "pending",
      ...(input.owner?.trim() ? { owner: Swarm.normalizeWorkerName(input.owner) } : {}),
      ...(input.dependsOn && input.dependsOn.length > 0 ? { dependsOn: [...input.dependsOn] } : {}),
      updatedAt: now,
    }
    swarm.tasks.push(task)
    swarm.updatedAt = now

    return { task, tasks: swarm.tasks, snapshot: saveAndNotify(input.dataDir, swarm) }
  }

  const target = swarm.tasks.find((item) => item.id === input.id)

  if (!target) {
    return yield* Effect.fail(new Error(`Task "${input.id ?? ""}" not found.`))
  }

  if (input.action === "claim") {
    const next: Swarm.TaskItem = {
      ...target,
      owner: Swarm.normalizeWorkerName(input.owner ?? input.callerName),
      status: target.status === "pending" ? "in_progress" : target.status,
      updatedAt: now,
    }
    swarm.tasks[swarm.tasks.indexOf(target)] = next
    swarm.updatedAt = now

    return { task: next, tasks: swarm.tasks, snapshot: saveAndNotify(input.dataDir, swarm) }
  }

  if (input.action === "complete") {
    const next: Swarm.TaskItem = {
      ...target,
      status: "completed",
      owner: target.owner ?? input.callerName,
      updatedAt: now,
    }
    swarm.tasks[swarm.tasks.indexOf(target)] = next
    swarm.updatedAt = now

    return { task: next, tasks: swarm.tasks, snapshot: saveAndNotify(input.dataDir, swarm) }
  }

  const next: Swarm.TaskItem = {
    ...target,
    ...(input.title?.trim() ? { title: input.title.trim() } : {}),
    ...(input.description?.trim() ? { description: input.description.trim() } : {}),
    ...(input.owner?.trim() ? { owner: Swarm.normalizeWorkerName(input.owner) } : {}),
    ...(input.status ? { status: input.status } : {}),
    updatedAt: now,
  }
  swarm.tasks[swarm.tasks.indexOf(target)] = next
  swarm.updatedAt = now

  return { task: next, tasks: swarm.tasks, snapshot: saveAndNotify(input.dataDir, swarm) }
})

export const getSnapshot = Effect.fn("Swarm.getSnapshot")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly directory: string
  readonly sessionID?: string
}) {
  const dir = SwarmStore.normalizeDirectory(input.directory)

  if (!input.sessionID) {
    const gitAvailable = yield* Effect.promise(() => SwarmWorktree.isGitRepoWithHead(dir))
    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, dir)

    return SwarmStore.draftToSnapshot({ directory: dir, gitAvailable, draft })
  }

  const resolved = yield* resolveSwarmForSession({
    dataDir: input.dataDir,
    sessions: input.sessions,
    sessionID: input.sessionID,
  })

  if (resolved) {
    const active = yield* input.sessions.active
    let reconciled = false

    for (const member of resolved.swarm.members) {
      if (member.status === "killed") continue

      if (member.target) {
        if (member.status === "working" && !hasRemoteTurnController(resolved.swarm.swarmID, member.name)) {
          member.status = "waiting"
          reconciled = true
        }

        continue
      }

      if (!member.sessionID) continue

      const running = active.has(SessionSchema.ID.make(member.sessionID))

      if (running && member.status !== "working") {
        member.status = "working"
        reconciled = true
        continue
      }

      if (!running && member.status === "working") {
        member.status = "waiting"
        reconciled = true
      }
    }

    if (reconciled) {
      saveAndNotify(input.dataDir, resolved.swarm)
    }

    return SwarmStore.toSnapshot(resolved.swarm)
  }

  const gitAvailable = yield* Effect.promise(() => SwarmWorktree.isGitRepoWithHead(dir))

  return SwarmStore.draftToSnapshot({ directory: dir, gitAvailable, draft: { workers: [] } })
})

export const getSystemPromptForSession = Effect.fn("Swarm.getSystemPromptForSession")(function* (input: {
  readonly dataDir: string
  readonly sessions: Session.Interface
  readonly sessionID: string
}) {
  const resolved = yield* resolveSwarmForSession(input)

  if (!resolved) return undefined

  if (resolved.member.role === "leader") {
    return SwarmStore.buildLeaderSystemPrompt(resolved.swarm, RemoteServer.list())
  }

  return SwarmStore.buildWorkerSystemPrompt(resolved.swarm, resolved.member)
})

function extractLatestAssistantText(messages: readonly SessionMessage.Info[]): string {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const message = messages[i]

    if (!message) continue

    if (message.type === "user") break

    if (message.type !== "assistant") continue

    const text = message.content
      .filter((part): part is Extract<SessionMessage.AssistantContent, { type: "text" }> => part.type === "text")
      .map((part) => part.text.trim())
      .filter(Boolean)
      .join("\n\n")
      .trim()

    if (text) return text
  }

  return ""
}

export const Plugin: PluginInternal.InternalPlugin = define({
  id: "pigu.swarm",
  effect: Effect.fn("SwarmPlugin.Plugin")(function* (ctx) {
    const global = yield* Global.Service
    const location = yield* Location.Service
    const sessions = yield* Session.Service
    const dataDir = global.data
    const localDir = SwarmStore.normalizeDirectory(location.directory)

    let emitRpcChanged: (event: Swarm.ChangedEvent) => Effect.Effect<void> = () => Effect.void

    const rpc: RpcRegistration<typeof Swarm.Definition> = yield* ctx.rpc
      .register(Swarm.Definition, {
        snapshot: (input) =>
          getSnapshot({
            dataDir,
            sessions,
            directory: input.directory ?? location.directory,
            sessionID: input.sessionID,
          }).pipe(Effect.orDie),
        post: (input) =>
          postAndWake({
            dataDir,
            sessions,
            swarmID: input.sessionID,
            from: input.from ?? "user",
            text: input.text,
          }).pipe(Effect.map((res) => res.snapshot), Effect.orDie),
        addMember: (input) =>
          addWorker({
            dataDir,
            sessions,
            directory: input.directory ?? location.directory,
            sessionID: input.sessionID,
            callerName: "user",
            name: input.name,
            brief: input.brief,
            model: input.model,
            workspace: input.workspace,
            serverKey: input.serverKey,
            serverName: input.serverName,
            targetDirectory: input.targetDirectory,
          }).pipe(Effect.orDie),
        removeMember: (input) =>
          removeWorker({
            dataDir,
            sessions,
            directory: input.directory ?? location.directory,
            sessionID: input.sessionID,
            name: input.name,
          }).pipe(Effect.orDie),
        setMemberModel: (input) =>
          setMemberModel({
            dataDir,
            sessions,
            directory: input.directory ?? location.directory,
            sessionID: input.sessionID,
            name: input.name,
            model: input.model,
          }).pipe(Effect.orDie),
        setMemberWorkspace: (input) =>
          setMemberWorkspace({
            dataDir,
            sessions,
            directory: input.directory ?? location.directory,
            sessionID: input.sessionID,
            name: input.name,
            workspace: input.workspace,
          }).pipe(Effect.orDie),
        setMemberTarget: (input) =>
          setMemberTarget({
            dataDir,
            sessions,
            directory: input.directory ?? location.directory,
            sessionID: input.sessionID,
            name: input.name,
            serverKey: input.serverKey,
            serverName: input.serverName,
            targetDirectory: input.targetDirectory,
          }).pipe(Effect.orDie),
        stopAll: (input) =>
          stopAll({
            dataDir,
            sessions,
            sessionID: input.sessionID,
          }).pipe(Effect.orDie),
        mergeWorktree: (input) =>
          mergeWorktree({
            dataDir,
            sessions,
            sessionID: input.sessionID,
            name: input.name,
          }).pipe(Effect.orDie),
        worktreeDiff: (input) =>
          worktreeDiff({
            dataDir,
            sessions,
            sessionID: input.sessionID,
            name: input.name,
          }).pipe(Effect.orDie),
      })
      .pipe(Effect.orDie)

    emitRpcChanged = (event) =>
      rpc.events
        .emit("changed", event)
        .pipe(Effect.catchCause((cause) => Effect.logWarning("failed to publish swarm change", { cause })))

    const runtimeContext = yield* Effect.context<never>()
    const unsubscribeChanges = subscribe((event) => {
      if (SwarmStore.normalizeDirectory(event.directory) !== localDir) return
      void Effect.runPromiseWith(runtimeContext)(emitRpcChanged(event)).catch(() => undefined)
    })
    yield* Effect.addFinalizer(() => Effect.sync(() => unsubscribeChanges()))

    // Inject dynamic Swarm Coordinator / Worker instructions for API models.
    yield* ctx.session.hook("context", (event) =>
      Effect.gen(function* () {
        const prompt = yield* getSystemPromptForSession({
          dataDir,
          sessions,
          sessionID: event.sessionID,
        }).pipe(Effect.orElseSucceed(() => undefined))

        if (!prompt) return
        event.system.push(SystemPart.make(prompt))
      }),
    )

    // Subscribe to process-global session events; only the root Swarm directory processes events for its Swarms.
    yield* ctx.event
      .subscribe({
        types: [
          "session.deleted",
          "session.inbox.enqueued",
          "session.execution.started",
          "session.execution.succeeded",
          "session.execution.failed",
          "session.execution.interrupted",
          "session.tool.input.started",
          "session.tool.called",
          "session.tool.success",
          "session.tool.failed",
          "session.model.selected",
        ],
      })
      .pipe(
        Stream.runForEach((event) =>
          Effect.gen(function* () {
            const sessionID = event.data.sessionID

            if (event.type === "session.deleted") {
              const deletedSwarm = loadSwarm(dataDir, sessionID)

              if (!deletedSwarm) return

              if (SwarmStore.normalizeDirectory(deletedSwarm.directory) !== localDir) return

              for (const member of deletedSwarm.members) {
                if (member.target) {
                  abortRemoteTurn(deletedSwarm.swarmID, member.name)

                  if (member.sessionID) {
                    const remote =
                      resolveRemoteTarget(member.target.serverKey) ?? resolveRemoteTarget(member.target.serverName)
                    yield* Effect.promise(() => interruptRemoteSessionBestEffort(remote, member.sessionID))
                  }
                }

                if (!member.target && member.sessionID && member.sessionID !== sessionID) {
                  const childID = SessionSchema.ID.make(member.sessionID)
                  yield* sessions.interrupt(childID).pipe(Effect.ignore)
                  yield* sessions.wait(childID).pipe(Effect.timeoutOption("5 seconds"), Effect.ignore)
                }

                if (member.worktree?.directory) {
                  yield* Effect.promise(() =>
                    SwarmWorktree.remove({
                      baseDirectory: deletedSwarm.directory,
                      worktreeDirectory: member.worktree!.directory,
                      branch: member.worktree!.branch,
                    }),
                  )
                }
              }

              evictSwarm(sessionID, dataDir)

              return
            }

            const resolved = yield* resolveSwarmForSession({
              dataDir,
              sessions,
              sessionID,
            }).pipe(Effect.orElseSucceed(() => undefined))

            if (!resolved) return

            // Each Location has its own EventBus: worktree workers emit events on their worktree Location,
            // while coordinator and shared-directory workers emit on swarm.directory.
            const memberDir = SwarmStore.normalizeDirectory(
              resolved.member.worktree?.directory ?? resolved.swarm.directory,
            )

            if (memberDir !== localDir) return

            const { swarm, member } = resolved

            if (event.type === "session.inbox.enqueued") {
              const item = event.data.item

              if (item.type !== "user" || member.role !== "leader") return

              if (readMetadataString(item.payload.metadata, Swarm.SWARM_BOARD_MSG_METADATA_KEY)) return

              if (recordedInboxIDs.has(event.data.inboxID)) return
              recordInboxID(event.data.inboxID)

              const text = item.payload.text.trim()

              if (!text) return
              swarm.autoWakeChainCount = 0
              const boardMsg = SwarmStore.appendBoardMessage(swarm, {
                from: "user",
                text,
                kind: "chat",
              })
              member.lastSeenMessageIndex = swarm.messages.length
              saveAndNotify(dataDir, swarm)

              // If the user's opening prompt also @mentioned pre-configured draft workers, wake them too.
              const extraTargets = SwarmStore.resolveWakeRecipients(swarm, boardMsg).filter(
                (target) => target.name !== Swarm.LEADER_NAME,
              )

              if (extraTargets.length > 0) {
                yield* wakeRecipients({
                  dataDir,
                  sessions,
                  swarm,
                  messageID: boardMsg.id,
                  recipients: extraTargets,
                }).pipe(Effect.ignore)
                saveAndNotify(dataDir, swarm)
              }

              return
            }

            if (event.type === "session.model.selected") {
              const formatted = formatModelRef(event.data.model)

              if (formatted && member.model !== formatted) {
                member.model = formatted
                member.updatedAt = Date.now()
                saveAndNotify(dataDir, swarm)
              }

              return
            }

            if (event.type === "session.execution.started") {
              if (member.status === "killed") return
              postedInTurn.delete(sessionID)
              member.status = "working"
              member.lastError = undefined
              member.updatedAt = Date.now()
              saveAndNotify(dataDir, swarm)

              return
            }

            if (event.type === "session.tool.input.started") {
              SwarmStore.upsertToolActivity(member, {
                id: event.data.id,
                name: event.data.name,
                status: "running",
              })
              saveAndNotify(dataDir, swarm)

              return
            }

            if (event.type === "session.tool.called") {
              const existingTool = member.tools.find((item) => item.id === event.data.id)
              const toolName = existingTool?.name ?? "tool"
              SwarmStore.upsertToolActivity(member, {
                id: event.data.id,
                name: toolName,
                status: "running",
                summary: SwarmStore.summarizeToolInput(toolName, event.data.input),
              })
              saveAndNotify(dataDir, swarm)

              return
            }

            if (event.type === "session.tool.success") {
              const existingTool = member.tools.find((item) => item.id === event.data.id)

              if (existingTool) {
                SwarmStore.upsertToolActivity(member, {
                  id: event.data.id,
                  name: existingTool.name,
                  status: "completed",
                })
                saveAndNotify(dataDir, swarm)
              }

              return
            }

            if (event.type === "session.tool.failed") {
              const existingTool = member.tools.find((item) => item.id === event.data.id)

              if (existingTool) {
                SwarmStore.upsertToolActivity(member, {
                  id: event.data.id,
                  name: existingTool.name,
                  status: "error",
                })
                saveAndNotify(dataDir, swarm)
              }

              return
            }

            if (event.type === "session.execution.interrupted") {
              if (member.status !== "killed") {
                member.status = "waiting"
                member.updatedAt = Date.now()
                saveAndNotify(dataDir, swarm)
              }

              return
            }

            if (event.type === "session.execution.failed") {
              if (member.status !== "killed") {
                member.status = "error"
                member.lastError = event.data.error.message
                member.updatedAt = Date.now()
                SwarmStore.appendBoardMessage(swarm, {
                  from: "system",
                  kind: "system",
                  explicitMentions: [],
                  text: `@${member.name} 执行失败：${event.data.error.message}`,
                })
                saveAndNotify(dataDir, swarm)
              }

              return
            }

            if (event.type === "session.execution.succeeded") {
              if (member.status === "killed") return
              member.status = "waiting"
              member.updatedAt = Date.now()

              if (member.worktree?.directory) {
                const inspected = yield* Effect.promise(() =>
                  SwarmWorktree.inspect({
                    directory: member.worktree!.directory,
                    branch: member.worktree!.branch,
                    baseCommit: member.worktreeBaseCommit,
                  }),
                )
                const merged = inspected.changedFiles > 0 ? false : member.worktree.merged
                member.worktree = merged ? { ...inspected, merged: true } : inspected
              }

              const alreadyPosted = postedInTurn.has(sessionID)
              postedInTurn.delete(sessionID)

              if (!alreadyPosted) {
                const messages = yield* sessions
                  .messages({ sessionID: SessionSchema.ID.make(sessionID), limit: 12, order: "desc" })
                  .pipe(Effect.orElseSucceed(() => [] as SessionMessage.Info[]))
                const chronological = [...messages].reverse()
                const fallbackText = extractLatestAssistantText(chronological)

                if (fallbackText) {
                  yield* postAndWake({
                    dataDir,
                    sessions,
                    swarmID: swarm.swarmID,
                    from: member.name,
                    text: fallbackText,
                    kind: "chat",
                    skipWakeForSessionID: sessionID,
                  }).pipe(Effect.ignore)

                  return
                }
              }

              saveAndNotify(dataDir, swarm)
            }
          }).pipe(Effect.catchCause((cause) => Effect.logWarning("swarm event handler failed", { cause }))),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
  }),
})
