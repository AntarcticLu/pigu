export * as SwarmStore from "./swarm-store.js"

import crypto from "node:crypto"
import fs from "node:fs"
import path from "node:path"
import { Swarm } from "@opencode/schema/swarm"
import { Option, Schema } from "effect"

const SWARMS_DIRNAME = "pigu-swarms"
const DRAFTS_FILENAME = "drafts.json"
const MAX_TOOL_HISTORY = 30
const MAX_BOARD_MESSAGES = 300
export const MAX_AUTO_WAKE_CHAIN = 24

const StoredRoleSchema = Schema.Literals(["leader", "coordinator", "worker"])

const StoredMemberSchema = Schema.Struct({
  name: Schema.String,
  role: StoredRoleSchema,
  sessionID: Schema.String,
  model: Schema.optionalKey(Schema.String),
  brief: Schema.optionalKey(Schema.String),
  workspace: Swarm.WorkspaceMode,
  worktree: Schema.optionalKey(Swarm.WorktreeStats),
  worktreeBaseCommit: Schema.optionalKey(Schema.String),
  target: Schema.optionalKey(Swarm.Target),
  remoteInitialized: Schema.optionalKey(Schema.Boolean),
  status: Swarm.MemberStatus,
  tools: Schema.Array(Swarm.ToolActivity),
  lastError: Schema.optionalKey(Schema.String),
  lastSeenMessageIndex: Schema.Number,
  createdAt: Schema.Number,
  updatedAt: Schema.Number,
})

const StoredSwarmSchema = Schema.Struct({
  version: Schema.Number,
  swarmID: Schema.String,
  directory: Schema.String,
  title: Schema.optionalKey(Schema.String),
  gitAvailable: Schema.Boolean,
  members: Schema.Array(StoredMemberSchema),
  messages: Schema.Array(Swarm.BoardMessage),
  tasks: Schema.Array(Swarm.TaskItem),
  autoWakeChainCount: Schema.Number,
  createdAt: Schema.Number,
  updatedAt: Schema.Number,
})

const DraftWorkerSchema = Schema.Struct({
  name: Schema.String,
  model: Schema.optionalKey(Schema.String),
  brief: Schema.optionalKey(Schema.String),
  workspace: Swarm.WorkspaceMode,
  target: Schema.optionalKey(Swarm.Target),
  createdAt: Schema.Number,
})

const DraftProjectSchema = Schema.Struct({
  leaderModel: Schema.optionalKey(Schema.String),
  coordinatorModel: Schema.optionalKey(Schema.String),
  workers: Schema.Array(DraftWorkerSchema),
})

const DraftStoreSchema = Schema.Struct({
  version: Schema.Number,
  projects: Schema.Record(Schema.String, DraftProjectSchema),
})

const decodeSwarmFile = Schema.decodeUnknownOption(Schema.fromJsonString(StoredSwarmSchema))
const decodeDraftFile = Schema.decodeUnknownOption(Schema.fromJsonString(DraftStoreSchema))

export type StoredMember = {
  name: string
  role: Swarm.MemberRole
  sessionID: string
  model?: string
  brief?: string
  workspace: Swarm.WorkspaceMode
  worktree?: Swarm.WorktreeStats
  worktreeBaseCommit?: string
  target?: Swarm.Target
  remoteInitialized?: boolean
  status: Swarm.MemberStatus
  tools: Swarm.ToolActivity[]
  lastError?: string
  lastSeenMessageIndex: number
  createdAt: number
  updatedAt: number
}

export type StoredSwarm = {
  version: number
  swarmID: string
  directory: string
  title?: string
  gitAvailable: boolean
  members: StoredMember[]
  messages: Swarm.BoardMessage[]
  tasks: Swarm.TaskItem[]
  autoWakeChainCount: number
  createdAt: number
  updatedAt: number
}

export type DraftWorker = {
  name: string
  model?: string
  brief?: string
  workspace: Swarm.WorkspaceMode
  target?: Swarm.Target
  createdAt: number
}

export type DraftProject = {
  leaderModel?: string
  workers: DraftWorker[]
}

export type DraftStore = {
  version: number
  projects: Record<string, DraftProject>
}

export function normalizeDirectory(directory: string | undefined): string {
  const trimmed = directory?.trim() ?? ""

  if (!trimmed) return ""

  return trimmed.replace(/[\\/]+$/, "") || trimmed
}

function swarmsDir(dataDir: string): string {
  return path.join(dataDir, SWARMS_DIRNAME)
}

function safeFileName(id: string): string {
  return id.replace(/[^a-zA-Z0-9_-]/g, "_")
}

function swarmFilePath(dataDir: string, swarmID: string): string {
  return path.join(swarmsDir(dataDir), `${safeFileName(swarmID)}.json`)
}

function draftFilePath(dataDir: string): string {
  return path.join(swarmsDir(dataDir), DRAFTS_FILENAME)
}

function atomicWriteJson(filePath: string, value: unknown): void {
  fs.mkdirSync(path.dirname(filePath), { recursive: true })
  const tmpPath = `${filePath}.${process.pid}.${Date.now()}.${Math.random().toString(36).slice(2, 6)}.tmp`
  fs.writeFileSync(tmpPath, `${JSON.stringify(value, null, 2)}\n`, "utf8")
  fs.renameSync(tmpPath, filePath)
}

export function readSwarmSync(dataDir: string, swarmID: string): StoredSwarm | undefined {
  if (!swarmID) return undefined
  const filePath = swarmFilePath(dataDir, swarmID)

  if (!fs.existsSync(filePath)) return undefined
  const raw = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(filePath, "utf8"))())

  if (!raw?.trim()) return undefined
  const decoded = decodeSwarmFile(raw)

  if (Option.isNone(decoded)) return undefined

  return {
    ...decoded.value,
    members: decoded.value.members.map((member) => {
      const isLeader = member.role === "leader" || member.role === "coordinator"

      return {
        ...member,
        name: isLeader ? Swarm.LEADER_NAME : member.name,
        role: isLeader ? ("leader" as const) : ("worker" as const),
        tools: [...member.tools],
        ...(member.worktree ? { worktree: { ...member.worktree, files: [...member.worktree.files] } } : {}),
        ...(member.target ? { target: { ...member.target } } : {}),
      }
    }),
    messages: decoded.value.messages.map((msg) => ({
      ...msg,
      from: msg.from === "coordinator" ? Swarm.LEADER_NAME : msg.from,
      mentions: msg.mentions.map((item) => (item === "coordinator" ? Swarm.LEADER_NAME : item)),
    })),
    tasks: decoded.value.tasks.map((task) => ({
      ...task,
      ...(task.owner ? { owner: task.owner === "coordinator" ? Swarm.LEADER_NAME : task.owner } : {}),
      ...(task.dependsOn ? { dependsOn: [...task.dependsOn] } : {}),
    })),
  }
}

export function writeSwarmSync(dataDir: string, swarm: StoredSwarm): void {
  atomicWriteJson(swarmFilePath(dataDir, swarm.swarmID), swarm)
}

export function deleteSwarmSync(dataDir: string, swarmID: string): void {
  if (!swarmID) return
  const filePath = swarmFilePath(dataDir, swarmID)

  if (fs.existsSync(filePath)) {
    fs.rmSync(filePath, { force: true })
  }
}

export function readDraftStoreSync(dataDir: string): DraftStore {
  const filePath = draftFilePath(dataDir)

  if (!fs.existsSync(filePath)) return { version: 1, projects: {} }
  const raw = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(filePath, "utf8"))())

  if (!raw?.trim()) return { version: 1, projects: {} }
  const decoded = decodeDraftFile(raw)

  if (Option.isNone(decoded)) return { version: 1, projects: {} }

  return {
    version: 1,
    projects: Object.fromEntries(
      Object.entries(decoded.value.projects).map(([dir, project]) => {
        const leaderModel = project.leaderModel ?? project.coordinatorModel

        return [
          dir,
          {
            ...(leaderModel ? { leaderModel } : {}),
            workers: project.workers.map((worker) => ({
              ...worker,
              ...(worker.target ? { target: { ...worker.target } } : {}),
            })),
          },
        ]
      }),
    ),
  }
}

export function writeDraftStoreSync(dataDir: string, store: DraftStore): void {
  atomicWriteJson(draftFilePath(dataDir), store)
}

export function getDraftProject(store: DraftStore, directory: string): DraftProject {
  const dir = normalizeDirectory(directory)
  const existing = dir ? store.projects[dir] : undefined

  if (!existing) return { workers: [] }

  return {
    ...(existing.leaderModel ? { leaderModel: existing.leaderModel } : {}),
    workers: existing.workers.map((worker) => ({
      ...worker,
      ...(worker.target ? { target: { ...worker.target } } : {}),
    })),
  }
}

export function toSnapshot(swarm: StoredSwarm): Swarm.Snapshot {
  const members: Swarm.Member[] = swarm.members.map((member) => ({
    name: member.name,
    role: member.role,
    sessionID: member.sessionID,
    ...(member.model ? { model: member.model } : {}),
    ...(member.brief ? { brief: member.brief } : {}),
    workspace: member.workspace,
    ...(member.worktree ? { worktree: { ...member.worktree, files: [...member.worktree.files] } } : {}),
    ...(member.target ? { target: { ...member.target } } : {}),
    status: member.status,
    tools: member.tools.map((item) => ({ ...item })),
    ...(member.lastError ? { lastError: member.lastError } : {}),
    createdAt: member.createdAt,
    updatedAt: member.updatedAt,
  }))

  const activeCount = members.filter((member) => member.status === "working").length

  return {
    swarmID: swarm.swarmID,
    directory: swarm.directory,
    ...(swarm.title ? { title: swarm.title } : {}),
    gitAvailable: swarm.gitAvailable,
    members,
    messages: swarm.messages.map((msg) => ({ ...msg, mentions: [...msg.mentions] })),
    tasks: swarm.tasks.map((task) => ({
      ...task,
      ...(task.dependsOn ? { dependsOn: [...task.dependsOn] } : {}),
    })),
    activeCount,
  }
}

export function draftToSnapshot(input: {
  readonly directory: string
  readonly gitAvailable: boolean
  readonly draft: DraftProject
}): Swarm.Snapshot {
  const now = Date.now()
  const members: Swarm.Member[] = [
    {
      name: Swarm.LEADER_NAME,
      role: "leader",
      sessionID: "",
      ...(input.draft.leaderModel ? { model: input.draft.leaderModel } : {}),
      workspace: "inherit",
      status: "idle",
      tools: [],
      createdAt: now,
      updatedAt: now,
    },
    ...input.draft.workers.map(
      (worker): Swarm.Member => ({
        name: worker.name,
        role: "worker",
        sessionID: "",
        ...(worker.model ? { model: worker.model } : {}),
        ...(worker.brief ? { brief: worker.brief } : {}),
        workspace: worker.workspace,
        ...(worker.target ? { target: { ...worker.target } } : {}),
        status: "idle",
        tools: [],
        createdAt: worker.createdAt,
        updatedAt: worker.createdAt,
      }),
    ),
  ]

  return {
    swarmID: "",
    directory: normalizeDirectory(input.directory),
    gitAvailable: input.gitAvailable,
    members,
    messages: [],
    tasks: [],
    activeCount: 0,
  }
}

export function createMessageID(): string {
  return `swm_${Date.now().toString(36)}_${crypto.randomUUID().slice(0, 8)}`
}

export function createTaskID(): string {
  return `tsk_${crypto.randomUUID().slice(0, 8)}`
}

export function appendBoardMessage(
  swarm: StoredSwarm,
  input: {
    readonly id?: string
    readonly from: string
    readonly text: string
    readonly kind?: Swarm.MessageKind
    readonly explicitMentions?: readonly string[]
  },
): Swarm.BoardMessage {
  const liveNames = swarm.members.filter((item) => item.status !== "killed").map((item) => item.name)
  const mentions =
    input.explicitMentions !== undefined
      ? [...new Set(input.explicitMentions.map((item) => item.toLowerCase()))]
      : Swarm.extractMentions(input.text, liveNames)

  const message: Swarm.BoardMessage = {
    id: input.id ?? createMessageID(),
    swarmID: swarm.swarmID,
    from: input.from,
    mentions,
    text: input.text.trim(),
    kind: input.kind ?? "chat",
    createdAt: Date.now(),
  }

  swarm.messages.push(message)

  if (swarm.messages.length > MAX_BOARD_MESSAGES) {
    const excess = swarm.messages.length - MAX_BOARD_MESSAGES
    swarm.messages.splice(0, excess)

    for (const member of swarm.members) {
      member.lastSeenMessageIndex = Math.max(0, member.lastSeenMessageIndex - excess)
    }
  }

  swarm.updatedAt = message.createdAt

  return message
}

/**
 * Resolves which active members should be woken by a board post.
 * - Explicit `@all` wakes all non-killed members except the sender.
 * - Explicit `@name` wakes matching non-killed members except the sender.
 * - User messages with no `@mention` default to waking `leader`.
 * - Agent messages with no `@mention` do NOT wake anyone (prevents chatter loops).
 */
export function resolveWakeRecipients(swarm: StoredSwarm, message: Swarm.BoardMessage): StoredMember[] {
  if (message.kind === "system") return []

  const sender = message.from.toLowerCase()
  const active = swarm.members.filter((item) => item.status !== "killed")

  if (message.mentions.includes("all")) {
    return active.filter((item) => item.name.toLowerCase() !== sender)
  }

  if (message.mentions.length > 0) {
    const wanted = new Set(message.mentions.map((item) => item.toLowerCase()))

    return active.filter((item) => wanted.has(item.name.toLowerCase()) && item.name.toLowerCase() !== sender)
  }

  if (sender === "user") {
    const leader = active.find((item) => item.name === Swarm.LEADER_NAME)

    return leader ? [leader] : []
  }

  return []
}

export function upsertToolActivity(
  member: StoredMember,
  activity: {
    readonly id: string
    readonly name: string
    readonly status: Swarm.ToolStatus
    readonly summary?: string
  },
): void {
  const now = Date.now()
  const index = member.tools.findIndex((item) => item.id === activity.id)
  const entry: Swarm.ToolActivity = {
    id: activity.id,
    name: activity.name,
    status: activity.status,
    ...(activity.summary ? { summary: activity.summary } : {}),
    updatedAt: now,
  }

  if (index >= 0) {
    member.tools[index] = {
      ...member.tools[index],
      ...entry,
      ...(entry.summary ?? member.tools[index]?.summary ? { summary: entry.summary ?? member.tools[index]?.summary } : {}),
    }
  }

  if (index < 0) {
    member.tools.push(entry)

    if (member.tools.length > MAX_TOOL_HISTORY) {
      member.tools.splice(0, member.tools.length - MAX_TOOL_HISTORY)
    }
  }

  member.updatedAt = now
}

function summarizeExecuteCode(code: string): string | undefined {
  const calls: string[] = []
  const seen = new Set<string>()
  const pattern = /tools\.([a-zA-Z0-9_]+(?:\.[a-zA-Z0-9_]+)?)\s*\(([^)]{0,160})/g

  for (const match of code.matchAll(pattern)) {
    const fnName = match[1]

    if (!fnName) continue
    const argsSnippet = match[2] ?? ""
    const actionMatch = /action\s*:\s*["'`]([a-zA-Z0-9_-]+)["'`]/.exec(argsSnippet)
    const label = actionMatch?.[1] ? `${fnName}(${actionMatch[1]})` : fnName

    if (seen.has(label)) continue
    seen.add(label)
    calls.push(label)

    if (calls.length >= 3) break
  }

  if (calls.length > 0) return calls.join(", ")

  const firstLine = code
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.length > 0 && !line.startsWith("//"))

  return firstLine
}

export function summarizeToolInput(toolName: string, input: unknown): string | undefined {
  if (typeof input !== "object" || input === null || Array.isArray(input)) return undefined
  const record = input as Record<string, unknown>

  const pick = (...keys: readonly string[]) => {
    for (const key of keys) {
      const value = record[key]

      if (typeof value === "string" && value.trim()) return value.trim()
    }

    return undefined
  }

  const raw =
    toolName === "execute"
      ? typeof record.code === "string"
        ? summarizeExecuteCode(record.code)
        : undefined
      : toolName === "shell"
        ? pick("command", "cmd", "description")
        : pick("file_path", "filePath", "path", "pattern", "query", "url", "name", "action", "title", "text")

  if (!raw) return undefined
  const singleLine = raw.replace(/\s+/g, " ").trim()

  return singleLine.length > 96 ? `${singleLine.slice(0, 93)}...` : singleLine
}

export function peekUnreadBoardDelta(
  swarm: StoredSwarm,
  member: StoredMember,
): { readonly delta: string; readonly nextIndex: number } {
  const start = Math.max(0, Math.min(member.lastSeenMessageIndex, swarm.messages.length))
  const unread = swarm.messages.slice(start)
  const nextIndex = swarm.messages.length

  if (unread.length === 0) return { delta: "", nextIndex }

  const lines = unread.map((msg) => {
    const tag = msg.kind === "brief" ? " [brief]" : msg.kind === "system" ? " [system]" : ""

    return `[${msg.from}${tag}]: ${msg.text}`
  })

  return {
    delta: ["<swarm_board_updates>", ...lines, "</swarm_board_updates>"].join("\n"),
    nextIndex,
  }
}

export function formatUnreadBoardDelta(swarm: StoredSwarm, member: StoredMember): string {
  const { delta, nextIndex } = peekUnreadBoardDelta(swarm, member)
  member.lastSeenMessageIndex = nextIndex

  return delta
}

export function buildLeaderSystemPrompt(
  swarm: StoredSwarm,
  remotes: readonly { readonly key: string; readonly name: string }[] = [],
): string {
  const liveWorkers = swarm.members.filter((item) => item.role === "worker" && item.status !== "killed")
  const rosterLines =
    liveWorkers.length > 0
      ? liveWorkers.map((worker) => {
          const state = worker.sessionID ? worker.status : "preset (ready — mention or assign to wake)"
          const locationLabel = worker.target
            ? `remote SSH: ${worker.target.serverName ?? worker.target.serverKey}${worker.target.directory ? ` (${worker.target.directory})` : ""}`
            : `workspace: ${worker.workspace === "worktree" ? "worktree" : "shared"}`

          return `- @${worker.name} [${state}, ${locationLabel}${worker.model ? `, model: ${worker.model}` : ""}]${worker.brief ? `: ${worker.brief}` : ""}`
        })
      : ["- (none yet — call swarm_manage with action='add' to spawn specialized workers)"]

  const remoteLines =
    remotes.length > 0
      ? [
          "",
          "Connected remote SSH devices (you can spawn a worker onto any remote device via `swarm_manage(action='add', name=..., server='<name or key>', targetDirectory='<remote path>', brief=...)`; leave `model` omitted unless you know a model available on that remote server):",
          ...remotes.map((remote) => `- ${remote.name} (key: ${remote.key})`),
        ]
      : []

  const taskLines =
    swarm.tasks.length > 0
      ? swarm.tasks.map((task) => `- [${task.status}] (${task.id}) ${task.title}${task.owner ? ` @${task.owner}` : ""}`)
      : ["- (no shared tasks yet)"]

  return [
    "<pigu_swarm_role>",
    "You are `leader` in a Pigu Team collaborative group chat with the user and parallel specialist workers.",
    "Available Team tools:",
    "- `swarm_manage`: spawn workers (`action: 'add'`, with `name`, `brief`, optional `model`, `workspace: 'worktree' | 'inherit'`, or optional remote SSH `server` + `targetDirectory`), check `status` (also lists connected SSH servers), switch a waiting worker's `model`, `merge` a local worker's isolated git worktree into the main workspace, `kill` a finished worker, or set team `title`.",
    "- `swarm_post`: post a message to the shared group chat. Explicitly include `@<name>` to wake or steer a specific worker, or `@all` to broadcast.",
    "- `swarm_task`: manage the shared task board (`create`, `claim`, `update`, `complete`, `list`).",
    "",
    "Working rules:",
    "- For multi-part tasks, split work cleanly into parallel workers with distinct file ownership.",
    `- ${swarm.gitAvailable ? "This project is a Git repo: prefer `workspace: 'worktree'` for local workers that edit code concurrently so they never collide; use `workspace: 'inherit'` for read-only reviewers/researchers." : "This folder is not a Git repository with commits: use `workspace: 'inherit'` and assign non-overlapping files."}`,
    "- Remote SSH workers run on their remote host directly (not in local Git worktrees), do not have `swarm_task` or `swarm_manage` tools, and have their final replies bridged automatically back into this group chat (supporting `@leader` and `@<teammate>` mentions). Update shared tasks for remote workers yourself (or ask a local teammate to do so).",
    "- Workers stay persistent: once a worker finishes a turn it enters `waiting` (preserving context & cache) and wakes when `@mentioned`. Never poll or sleep in a loop; after delegating via `swarm_manage(action='add')` or `swarm_post`, give a brief status update and end your turn so workers can run and report back.",
    "- Keep group chat messages crisp and free of filler. Only `@mention` workers when you need them to act.",
    "- When local workers finish in isolated worktrees, merge them via `swarm_manage(action='merge', name=...)` (or inform the user to review/merge in the Team panel) and present the final synthesis.",
    "",
    "Current workers:",
    ...rosterLines,
    ...remoteLines,
    "",
    "Shared tasks:",
    ...taskLines,
    "</pigu_swarm_role>",
  ].join("\n")
}

export function buildRemoteWorkerPrompt(input: {
  readonly swarm: StoredSwarm
  readonly member: StoredMember
  readonly serverName: string
  readonly remoteDirectory?: string
  readonly delta: string
  readonly isFirstTurn: boolean
}): string {
  if (!input.isFirstTurn) return input.delta

  const peers = input.swarm.members
    .filter((item) => item.status !== "killed" && item.name !== input.member.name)
    .map((item) => `@${item.name} (${item.role})`)

  const roleBlock = [
    "<pigu_team_remote_role>",
    `You are worker \`${input.member.name}\` in a cross-device Pigu Team collaborative group chat.`,
    `You are running on remote SSH host \`${input.serverName}\`${input.remoteDirectory ? ` in directory \`${input.remoteDirectory}\`` : ""}.`,
    input.member.brief ? `Your assignment: ${input.member.brief}` : "Assist with tasks assigned to you on the Team board.",
    peers.length > 0 ? `Teammates on the board: ${peers.join(", ")}` : "Teammates on the board: @leader",
    "",
    "Cross-device collaboration rules:",
    "- Use your remote workspace tools (shell, read, edit, write, search, etc.) directly on this remote machine to complete your task.",
    "- Do NOT call local Team/Swarm tools (`swarm_post`, `swarm_task`, `swarm_manage`) — your final response text is bridged automatically into the shared Team group chat.",
    "- Explicitly include `@leader` (or a teammate such as `@backend` / `@frontend`) in your final response whenever you want to notify or hand off to them.",
    "- Keep your final response concise, factual, and free of empty filler. Never include `@mentions` in pure politeness replies.",
    "</pigu_team_remote_role>",
  ].join("\n")

  return `${roleBlock}\n\n${input.delta}`
}

export function buildWorkerSystemPrompt(swarm: StoredSwarm, member: StoredMember): string {
  const peers = swarm.members
    .filter((item) => item.status !== "killed" && item.name !== member.name)
    .map((item) => `@${item.name} (${item.role}, ${item.status})`)

  const workspaceNote = member.worktree?.directory
    ? `You are working inside an ISOLATED Git worktree at: ${member.worktree.directory} (branch: ${member.worktree.branch ?? "team"}). Edit files freely here; @leader or the user will merge your changes into the main workspace.`
    : `You are working in the shared project directory: ${swarm.directory}. Stick strictly to your assigned files to avoid conflicts with teammates.`

  return [
    "<pigu_swarm_role>",
    `You are worker \`${member.name}\` in a Pigu Team collaborative group chat.`,
    member.brief ? `Your assignment: ${member.brief}` : "Assist with tasks assigned to you on the shared board.",
    workspaceNote,
    peers.length > 0 ? `Teammates on the board: ${peers.join(", ")}` : "Teammates on the board: @leader",
    "",
    "Available Team tools:",
    "- `swarm_post`: post to the shared group chat. Explicitly `@mention` `@leader` or a peer (e.g. `@frontend`) when you need them to act or review.",
    "- `swarm_task`: list, claim, update, or complete shared tasks.",
    "- `swarm_manage`: check `status` (or add a helper if explicitly needed).",
    "",
    "Collaboration discipline:",
    "- Do the actual implementation/verification work using your workspace tools first.",
    "- When your task is complete or blocked, report concisely using `swarm_post` (or your final response) and explicitly mention `@leader` (or the peer waiting on you).",
    "- NEVER send empty politeness replies like 'thanks' or 'got it' with `@mentions` — that wastes wakeups. Once you report completion, simply end your turn to enter `waiting`.",
    "</pigu_swarm_role>",
  ].join("\n")
}
