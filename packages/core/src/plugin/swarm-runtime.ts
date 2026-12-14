export * as SwarmRuntime from "./swarm-runtime.js"

import fs from "node:fs"
import path from "node:path"
import type { SessionMetadata } from "@opencode/schema/session-metadata"
import { Subagent } from "@opencode/schema/subagent"
import { Swarm } from "@opencode/schema/swarm"
import { Option } from "effect"
import { RemoteServer } from "../remote-server.js"
import { SwarmStore } from "./swarm-store.js"

const MAX_RECORDED_INBOX_IDS = 2_000

export type SessionMemberRef = {
  readonly swarmID: string
  readonly memberName: string
}

export type SwarmChangeListener = (event: Swarm.ChangedEvent) => void

export const activeSwarms = new Map<string, SwarmStore.StoredSwarm>()
export const swarmDataDirs = new Map<string, string>()
export const sessionToMember = new Map<string, SessionMemberRef>()
export const postedInTurn = new Set<string>()
export const recordedInboxIDs = new Set<string>()
const remoteTurnControllers = new Map<string, AbortController>()
const listeners = new Set<SwarmChangeListener>()

function remoteTurnKey(swarmID: string, memberName: string): string {
  return `${swarmID}\u0000${memberName}`
}

export function registerRemoteTurnController(
  swarmID: string,
  memberName: string,
  controller: AbortController,
): void {
  const key = remoteTurnKey(swarmID, memberName)
  const existing = remoteTurnControllers.get(key)

  // Superseding an active watcher (e.g. steering a busy remote worker) must not interrupt the remote session.
  if (existing && existing !== controller) existing.abort("superseded")
  remoteTurnControllers.set(key, controller)
}

export function clearRemoteTurnController(swarmID: string, memberName: string, controller: AbortController): void {
  const key = remoteTurnKey(swarmID, memberName)

  if (remoteTurnControllers.get(key) === controller) {
    remoteTurnControllers.delete(key)
  }
}

export function abortRemoteTurn(swarmID: string, memberName: string): void {
  const key = remoteTurnKey(swarmID, memberName)
  const existing = remoteTurnControllers.get(key)

  if (!existing) return
  remoteTurnControllers.delete(key)
  existing.abort()
}

export function hasRemoteTurnController(swarmID: string, memberName: string): boolean {
  return remoteTurnControllers.has(remoteTurnKey(swarmID, memberName))
}

export function recordInboxID(inboxID: string): void {
  recordedInboxIDs.add(inboxID)

  if (recordedInboxIDs.size > MAX_RECORDED_INBOX_IDS) {
    const excess = recordedInboxIDs.size - MAX_RECORDED_INBOX_IDS
    let removed = 0

    for (const id of recordedInboxIDs) {
      recordedInboxIDs.delete(id)
      removed += 1

      if (removed >= excess) break
    }
  }
}

export function evictSwarm(swarmID: string, dataDir?: string): void {
  const swarm = activeSwarms.get(swarmID)

  if (swarm) {
    for (const member of swarm.members) {
      abortRemoteTurn(swarmID, member.name)

      if (member.sessionID) {
        sessionToMember.delete(member.sessionID)
        postedInTurn.delete(member.sessionID)
      }
    }
  }

  for (const [key, controller] of Array.from(remoteTurnControllers.entries())) {
    if (key.startsWith(`${swarmID}\u0000`)) {
      remoteTurnControllers.delete(key)
      controller.abort()
    }
  }

  for (const [sid, ref] of Array.from(sessionToMember.entries())) {
    if (ref.swarmID === swarmID) {
      sessionToMember.delete(sid)
      postedInTurn.delete(sid)
    }
  }

  const effectiveDataDir = dataDir ?? swarmDataDirs.get(swarmID)
  activeSwarms.delete(swarmID)
  swarmDataDirs.delete(swarmID)

  if (effectiveDataDir) {
    Option.liftThrowable(() => SwarmStore.deleteSwarmSync(effectiveDataDir, swarmID))()
  }
}

export function clearRuntime(): void {
  for (const controller of remoteTurnControllers.values()) {
    controller.abort()
  }

  remoteTurnControllers.clear()
  activeSwarms.clear()
  swarmDataDirs.clear()
  sessionToMember.clear()
  postedInTurn.clear()
  recordedInboxIDs.clear()
}

export function subscribe(listener: SwarmChangeListener): () => void {
  listeners.add(listener)

  return () => {
    listeners.delete(listener)
  }
}

export function markPostedInTurn(sessionID: string): void {
  if (sessionID) postedInTurn.add(sessionID)
}

export function emitChanged(swarm: SwarmStore.StoredSwarm): void {
  const snapshot = SwarmStore.toSnapshot(swarm)
  const event: Swarm.ChangedEvent = {
    directory: swarm.directory,
    swarmID: swarm.swarmID,
    snapshot,
  }

  for (const listener of listeners) {
    listener(event)
  }
}

export function emitDraftChanged(directory: string, snapshot: Swarm.Snapshot): void {
  const event: Swarm.ChangedEvent = {
    directory: SwarmStore.normalizeDirectory(directory),
    swarmID: "",
    snapshot,
  }

  for (const listener of listeners) {
    listener(event)
  }
}

export function indexSwarmMembers(swarm: SwarmStore.StoredSwarm): void {
  for (const member of swarm.members) {
    if (member.sessionID && member.status !== "killed") {
      sessionToMember.set(member.sessionID, { swarmID: swarm.swarmID, memberName: member.name })
    }
  }
}

export function loadSwarm(dataDir: string, swarmID: string): SwarmStore.StoredSwarm | undefined {
  if (!swarmID) return undefined
  const cached = activeSwarms.get(swarmID)

  if (cached) {
    swarmDataDirs.set(swarmID, dataDir)

    return cached
  }

  const disk = SwarmStore.readSwarmSync(dataDir, swarmID)

  if (!disk) return undefined
  activeSwarms.set(swarmID, disk)
  swarmDataDirs.set(swarmID, dataDir)
  indexSwarmMembers(disk)

  return disk
}

export function saveAndNotify(dataDir: string, swarm: SwarmStore.StoredSwarm): Swarm.Snapshot {
  activeSwarms.set(swarm.swarmID, swarm)
  swarmDataDirs.set(swarm.swarmID, dataDir)
  indexSwarmMembers(swarm)
  SwarmStore.writeSwarmSync(dataDir, swarm)
  emitChanged(swarm)

  return SwarmStore.toSnapshot(swarm)
}

export function recordExternalToolActivity(
  sessionID: string,
  activity: {
    readonly id: string
    readonly name: string
    readonly status: Swarm.ToolStatus
    readonly summary?: string
  },
): void {
  const mapped = sessionToMember.get(sessionID)

  if (!mapped) return
  const swarm = activeSwarms.get(mapped.swarmID)
  const dataDir = swarmDataDirs.get(mapped.swarmID)
  const member = swarm?.members.find((item) => item.name === mapped.memberName)

  if (!swarm || !dataDir || !member) return
  SwarmStore.upsertToolActivity(member, activity)
  saveAndNotify(dataDir, swarm)
}

/**
 * Synchronous Swarm system prompt lookup for native CLI providers (avoids importing Session/SwarmPlugin).
 */
export function buildPromptForSessionInfoSync(input: {
  readonly dataDir: string
  readonly sessionID: string
  readonly directory: string
  readonly parentID?: string
  readonly metadata?: SessionMetadata
}): string | undefined {
  const mapped = sessionToMember.get(input.sessionID)

  if (mapped) {
    const swarm = loadSwarm(input.dataDir, mapped.swarmID)
    const member = swarm?.members.find((item) => item.name === mapped.memberName)

    if (swarm && member) {
      return member.role === "leader"
        ? SwarmStore.buildLeaderSystemPrompt(swarm, RemoteServer.list())
        : SwarmStore.buildWorkerSystemPrompt(swarm, member)
    }
  }

  const rootID =
    typeof input.metadata?.[Swarm.SWARM_ROOT_SESSION_METADATA_KEY] === "string"
      ? input.metadata[Swarm.SWARM_ROOT_SESSION_METADATA_KEY].trim()
      : undefined
  const memberName =
    typeof input.metadata?.[Swarm.SWARM_MEMBER_METADATA_KEY] === "string"
      ? input.metadata[Swarm.SWARM_MEMBER_METADATA_KEY].trim()
      : undefined

  if (rootID && memberName) {
    const swarm = loadSwarm(input.dataDir, rootID)
    const member = swarm?.members.find((item) => item.name === memberName)

    if (
      swarm &&
      member &&
      !member.target &&
      member.status !== "killed" &&
      (!member.sessionID || member.sessionID === input.sessionID)
    ) {
      return member.role === "leader"
        ? SwarmStore.buildLeaderSystemPrompt(swarm, RemoteServer.list())
        : SwarmStore.buildWorkerSystemPrompt(swarm, member)
    }
  }

  if (!input.parentID && Subagent.readCollaborationMode(input.metadata) === "swarm") {
    const existing = loadSwarm(input.dataDir, input.sessionID)

    if (existing) return SwarmStore.buildLeaderSystemPrompt(existing, RemoteServer.list())

    const dir = SwarmStore.normalizeDirectory(input.directory)
    const draftStore = SwarmStore.readDraftStoreSync(input.dataDir)
    const draft = SwarmStore.getDraftProject(draftStore, dir)
    const gitAvailable = Boolean(dir && fs.existsSync(path.join(dir, ".git")))
    const now = Date.now()
    const synthetic: SwarmStore.StoredSwarm = {
      version: 1,
      swarmID: input.sessionID,
      directory: dir,
      gitAvailable,
      members: [
        {
          name: Swarm.LEADER_NAME,
          role: "leader",
          sessionID: input.sessionID,
          workspace: "inherit",
          status: "working",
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
      ],
      messages: [],
      tasks: [],
      autoWakeChainCount: 0,
      createdAt: now,
      updatedAt: now,
    }

    return SwarmStore.buildLeaderSystemPrompt(synthetic, RemoteServer.list())
  }

  return undefined
}
