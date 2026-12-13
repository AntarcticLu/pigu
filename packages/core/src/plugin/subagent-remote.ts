export * as SubagentRemote from "./subagent-remote.js"

import path from "node:path"
import type { Permission } from "@opencode/schema/permission"
import type { Subagent } from "@opencode/schema/subagent"
import { SubagentCompletion } from "../session/subagent-completion.js"

export interface RemoteRunRecord {
  readonly sessionID: string
  readonly parentSessionID: string
  readonly parentDirectory: string
  readonly serverKey: string
  readonly serverName: string
  readonly directory?: string
  readonly agent: string
  readonly model?: string
  readonly title: string
  readonly status: Subagent.RunStatus
  readonly error?: string
  readonly createdAt: number
  readonly updatedAt: number
}

export interface RemoteMessagePart {
  readonly type?: string
  readonly text?: string
}

export interface RemoteMessageInfo {
  readonly type?: string
  readonly time?: { readonly completed?: number | string }
  readonly error?: unknown
  readonly content?: readonly RemoteMessagePart[]
}

type RunListener = (record: RemoteRunRecord) => void

const runsBySession = new Map<string, RemoteRunRecord>()
const listeners = new Set<RunListener>()

function notify(record: RemoteRunRecord): void {
  for (const listener of listeners) {
    listener(record)
  }
}

export function upsertRun(record: RemoteRunRecord): RemoteRunRecord {
  runsBySession.set(record.sessionID, record)
  notify(record)

  return record
}

export function updateRun(
  sessionID: string,
  patch: Partial<Pick<RemoteRunRecord, "status" | "model" | "title" | "directory" | "error" | "updatedAt">>,
): RemoteRunRecord | undefined {
  const existing = runsBySession.get(sessionID)

  if (!existing) return undefined
  const next: RemoteRunRecord = {
    ...existing,
    ...patch,
    updatedAt: patch.updatedAt ?? Date.now(),
  }
  runsBySession.set(sessionID, next)
  notify(next)

  return next
}

export function getRun(sessionID: string): RemoteRunRecord | undefined {
  return runsBySession.get(sessionID)
}

export function listRunsForParent(parentSessionID: string): readonly RemoteRunRecord[] {
  return Array.from(runsBySession.values())
    .filter((item) => item.parentSessionID === parentSessionID)
    .toSorted((a, b) => b.updatedAt - a.updatedAt)
}

export function subscribe(listener: RunListener): () => void {
  listeners.add(listener)

  return () => {
    listeners.delete(listener)
  }
}

export function clearRuns(): void {
  runsBySession.clear()
}

/**
 * Translates a local subagent's permission ruleset for autonomous cross-device execution:
 * - Starts with wildcard allow so permitted remote operations do not block on unattended approval dialogs.
 * - Replays the subagent's explicit rules afterward (last-match-wins), converting `ask` to `deny` so
 *   restricted resources (such as `.env` on read-only explore) stay protected without hanging.
 */
export function buildRemotePermissions(permissions: Permission.Ruleset): Permission.Rule[] {
  return [
    { action: "*", resource: "*", effect: "allow" },
    ...permissions.map(
      (rule): Permission.Rule => ({
        action: rule.action,
        resource: rule.resource,
        effect: rule.effect === "ask" ? "deny" : rule.effect,
      }),
    ),
  ]
}

export function formatRemotePrompt(input: {
  readonly system?: string
  readonly prompt: string
  readonly isFirstTurn: boolean
}): string {
  if (!input.isFirstTurn) return input.prompt
  const roleBlock = input.system?.trim()
    ? `<subagent_role_instructions>\n${input.system.trim()}\n</subagent_role_instructions>\n\n`
    : ""

  return `${roleBlock}You are a subagent spawned by another session.\n${input.prompt}`
}

export function inferRemoteHomeDir(candidates: readonly (string | undefined)[]): string | undefined {
  for (const raw of candidates) {
    const clean = (raw ?? "").trim().replaceAll("\\", "/")

    if (!clean) continue

    if (clean === "/root" || clean.startsWith("/root/")) return "/root"
    const unixHome = /^\/(home|Users)\/([^/]+)/.exec(clean)

    if (unixHome) return `/${unixHome[1]}/${unixHome[2]}`
    const winHome = /^([a-zA-Z]:\/Users\/[^/]+)/.exec(clean)

    if (winHome) return winHome[1]
  }

  return undefined
}

export function expandRemoteDirectory(
  rawDirectory: string | undefined,
  remoteCandidates: readonly (string | undefined)[],
): string | undefined {
  const trimmed = rawDirectory?.trim().replaceAll("\\", "/")

  if (!trimmed) return undefined

  if (trimmed === "~" || trimmed.startsWith("~/")) {
    const remoteHome = inferRemoteHomeDir(remoteCandidates) ?? "/root"

    return trimmed === "~" ? remoteHome : path.posix.join(remoteHome, trimmed.slice(2))
  }

  return trimmed
}

function formatRemoteError(error: unknown): string {
  if (typeof error === "string") return error

  if (error && typeof error === "object") {
    const record = error as Record<string, unknown>

    if (typeof record.message === "string" && record.message.trim()) return record.message.trim()

    if (record.data && typeof record.data === "object") {
      const data = record.data as Record<string, unknown>

      if (typeof data.message === "string" && data.message.trim()) return data.message.trim()
    }

    if (typeof record.name === "string" && record.name.trim()) return record.name.trim()
  }

  return "Remote subagent execution failed"
}

export function extractRemoteAssistantResult(messages: readonly RemoteMessageInfo[]): {
  readonly text?: string
  readonly error?: string
} {
  const assistant = messages.find((msg) => msg.type === "assistant" && msg.time?.completed !== undefined)

  if (!assistant) {
    const latestAssistant = messages.find((msg) => msg.type === "assistant")

    if (latestAssistant?.error !== undefined) {
      return { error: formatRemoteError(latestAssistant.error) }
    }

    return { text: SubagentCompletion.NO_TEXT }
  }

  if (assistant.error !== undefined) {
    return { error: formatRemoteError(assistant.error) }
  }

  const text = (assistant.content ?? [])
    .filter((part) => part.type === "text" && typeof part.text === "string" && part.text.length > 0)
    .map((part) => part.text ?? "")
    .join("\n\n")

  return { text: text || SubagentCompletion.NO_TEXT }
}
