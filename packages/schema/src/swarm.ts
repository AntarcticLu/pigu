export * as Swarm from "./swarm.js"

import { Schema } from "effect"
import { Rpc } from "./rpc.js"
import { optional } from "./schema.js"

export const SWARM_ROOT_SESSION_METADATA_KEY = "piguSwarmRootSessionID"
export const SWARM_MEMBER_METADATA_KEY = "piguSwarmMember"
export const SWARM_ROLE_METADATA_KEY = "piguSwarmRole"
export const SWARM_BOARD_MSG_METADATA_KEY = "piguSwarmBoardMessageID"

export const LEADER_NAME = "leader"

export const MemberRole = Schema.Literals(["leader", "worker"])
export type MemberRole = typeof MemberRole.Type

export const MemberStatus = Schema.Literals(["working", "waiting", "idle", "error", "killed"])
export type MemberStatus = typeof MemberStatus.Type

export const WorkspaceMode = Schema.Literals(["inherit", "worktree"])
export type WorkspaceMode = typeof WorkspaceMode.Type

export const TaskStatus = Schema.Literals(["pending", "in_progress", "completed", "blocked"])
export type TaskStatus = typeof TaskStatus.Type

export const ToolStatus = Schema.Literals(["running", "completed", "error"])
export type ToolStatus = typeof ToolStatus.Type

export const MessageKind = Schema.Literals(["chat", "brief", "system"])
export type MessageKind = typeof MessageKind.Type

export interface ToolActivity extends Schema.Schema.Type<typeof ToolActivity> {}
export const ToolActivity = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  status: ToolStatus,
  summary: optional(Schema.String),
  updatedAt: Schema.Number,
}).annotate({ identifier: "Swarm.ToolActivity" })

export interface WorktreeStats extends Schema.Schema.Type<typeof WorktreeStats> {}
export const WorktreeStats = Schema.Struct({
  directory: Schema.String,
  branch: optional(Schema.String),
  changedFiles: Schema.Number,
  files: Schema.Array(Schema.String),
  merged: optional(Schema.Boolean),
}).annotate({ identifier: "Swarm.WorktreeStats" })

export interface Target extends Schema.Schema.Type<typeof Target> {}
export const Target = Schema.Struct({
  serverKey: Schema.String,
  serverName: optional(Schema.String),
  directory: optional(Schema.String),
}).annotate({ identifier: "Swarm.Target" })

export interface Member extends Schema.Schema.Type<typeof Member> {}
export const Member = Schema.Struct({
  name: Schema.String,
  role: MemberRole,
  sessionID: Schema.String,
  model: optional(Schema.String),
  brief: optional(Schema.String),
  workspace: WorkspaceMode,
  worktree: optional(WorktreeStats),
  target: optional(Target),
  status: MemberStatus,
  tools: Schema.Array(ToolActivity),
  lastError: optional(Schema.String),
  createdAt: Schema.Number,
  updatedAt: Schema.Number,
}).annotate({ identifier: "Swarm.Member" })

export interface BoardMessage extends Schema.Schema.Type<typeof BoardMessage> {}
export const BoardMessage = Schema.Struct({
  id: Schema.String,
  swarmID: Schema.String,
  from: Schema.String,
  mentions: Schema.Array(Schema.String),
  text: Schema.String,
  kind: MessageKind,
  createdAt: Schema.Number,
}).annotate({ identifier: "Swarm.BoardMessage" })

export interface TaskItem extends Schema.Schema.Type<typeof TaskItem> {}
export const TaskItem = Schema.Struct({
  id: Schema.String,
  title: Schema.String,
  description: optional(Schema.String),
  status: TaskStatus,
  owner: optional(Schema.String),
  dependsOn: optional(Schema.Array(Schema.String)),
  updatedAt: Schema.Number,
}).annotate({ identifier: "Swarm.TaskItem" })

export interface Snapshot extends Schema.Schema.Type<typeof Snapshot> {}
export const Snapshot = Schema.Struct({
  swarmID: Schema.String,
  directory: Schema.String,
  title: optional(Schema.String),
  gitAvailable: Schema.Boolean,
  members: Schema.Array(Member),
  messages: Schema.Array(BoardMessage),
  tasks: Schema.Array(TaskItem),
  activeCount: Schema.Number,
}).annotate({ identifier: "Swarm.Snapshot" })

export interface SnapshotInput extends Schema.Schema.Type<typeof SnapshotInput> {}
export const SnapshotInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: optional(Schema.String),
}).annotate({ identifier: "Swarm.SnapshotInput" })

export interface PostInput extends Schema.Schema.Type<typeof PostInput> {}
export const PostInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: Schema.String,
  from: optional(Schema.String),
  text: Schema.String,
}).annotate({ identifier: "Swarm.PostInput" })

export interface AddMemberInput extends Schema.Schema.Type<typeof AddMemberInput> {}
export const AddMemberInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: optional(Schema.String),
  name: Schema.String,
  brief: optional(Schema.String),
  model: optional(Schema.String),
  workspace: optional(WorkspaceMode),
  serverKey: optional(Schema.String),
  serverName: optional(Schema.String),
  targetDirectory: optional(Schema.String),
}).annotate({ identifier: "Swarm.AddMemberInput" })

export interface RemoveMemberInput extends Schema.Schema.Type<typeof RemoveMemberInput> {}
export const RemoveMemberInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: optional(Schema.String),
  name: Schema.String,
}).annotate({ identifier: "Swarm.RemoveMemberInput" })

export interface SetMemberModelInput extends Schema.Schema.Type<typeof SetMemberModelInput> {}
export const SetMemberModelInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: optional(Schema.String),
  name: Schema.String,
  model: Schema.String,
}).annotate({ identifier: "Swarm.SetMemberModelInput" })

export interface SetMemberWorkspaceInput extends Schema.Schema.Type<typeof SetMemberWorkspaceInput> {}
export const SetMemberWorkspaceInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: optional(Schema.String),
  name: Schema.String,
  workspace: WorkspaceMode,
}).annotate({ identifier: "Swarm.SetMemberWorkspaceInput" })

export interface SetMemberTargetInput extends Schema.Schema.Type<typeof SetMemberTargetInput> {}
export const SetMemberTargetInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: optional(Schema.String),
  name: Schema.String,
  serverKey: optional(Schema.String),
  serverName: optional(Schema.String),
  targetDirectory: optional(Schema.String),
}).annotate({ identifier: "Swarm.SetMemberTargetInput" })

export interface StopAllInput extends Schema.Schema.Type<typeof StopAllInput> {}
export const StopAllInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: Schema.String,
}).annotate({ identifier: "Swarm.StopAllInput" })

export interface WorktreeActionInput extends Schema.Schema.Type<typeof WorktreeActionInput> {}
export const WorktreeActionInput = Schema.Struct({
  directory: optional(Schema.String),
  sessionID: Schema.String,
  name: Schema.String,
}).annotate({ identifier: "Swarm.WorktreeActionInput" })

export interface MergeWorktreeResult extends Schema.Schema.Type<typeof MergeWorktreeResult> {}
export const MergeWorktreeResult = Schema.Struct({
  ok: Schema.Boolean,
  message: Schema.String,
  snapshot: Snapshot,
}).annotate({ identifier: "Swarm.MergeWorktreeResult" })

export interface WorktreeDiffResult extends Schema.Schema.Type<typeof WorktreeDiffResult> {}
export const WorktreeDiffResult = Schema.Struct({
  diff: Schema.String,
  files: Schema.Array(Schema.String),
}).annotate({ identifier: "Swarm.WorktreeDiffResult" })

export interface ChangedEvent extends Schema.Schema.Type<typeof ChangedEvent> {}
export const ChangedEvent = Schema.Struct({
  directory: Schema.String,
  swarmID: Schema.String,
  snapshot: Snapshot,
}).annotate({ identifier: "Swarm.ChangedEvent" })

const WORKER_NAME_REGEX = /^[a-z0-9][a-z0-9_-]{0,23}$/
const RESERVED_NAMES = new Set(["all", LEADER_NAME, "coordinator", "user", "system"])

export function normalizeWorkerName(raw: string): string {
  return raw.trim().toLowerCase()
}

export function isValidWorkerName(raw: string): boolean {
  const name = normalizeWorkerName(raw)

  if (!WORKER_NAME_REGEX.test(name)) return false

  if (RESERVED_NAMES.has(name)) return false

  if (name.startsWith(`${LEADER_NAME}-`) || name.startsWith("coordinator-")) return false

  return true
}

/**
 * Extracts explicit @mentions matching known team members, leader, or @all.
 * Ignores email addresses and scoped package names such as `@opencode/ui`.
 */
export function extractMentions(text: string, knownMembers: readonly string[]): string[] {
  const allowed = new Set<string>(["all", LEADER_NAME, ...knownMembers.map((item) => item.toLowerCase())])
  const found: string[] = []
  const seen = new Set<string>()
  const pattern = /(?:^|[^\w/@.])@([a-z0-9][a-z0-9_-]{0,23})(?![\w/.:-])/gi

  for (const match of text.matchAll(pattern)) {
    const token = match[1]?.toLowerCase()

    if (!token || !allowed.has(token) || seen.has(token)) continue
    seen.add(token)
    found.push(token)
  }

  return found
}

export const Definition = Rpc.define({
  id: "opencode.swarm",
  methods: {
    snapshot: {
      input: Schema.toStandardSchemaV1(SnapshotInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    post: {
      input: Schema.toStandardSchemaV1(PostInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    addMember: {
      input: Schema.toStandardSchemaV1(AddMemberInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    removeMember: {
      input: Schema.toStandardSchemaV1(RemoveMemberInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    setMemberModel: {
      input: Schema.toStandardSchemaV1(SetMemberModelInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    setMemberWorkspace: {
      input: Schema.toStandardSchemaV1(SetMemberWorkspaceInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    setMemberTarget: {
      input: Schema.toStandardSchemaV1(SetMemberTargetInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    stopAll: {
      input: Schema.toStandardSchemaV1(StopAllInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    mergeWorktree: {
      input: Schema.toStandardSchemaV1(WorktreeActionInput),
      output: Schema.toStandardSchemaV1(MergeWorktreeResult),
    },
    worktreeDiff: {
      input: Schema.toStandardSchemaV1(WorktreeActionInput),
      output: Schema.toStandardSchemaV1(WorktreeDiffResult),
    },
  },
  events: {
    changed: {
      schema: Schema.toStandardSchemaV1(ChangedEvent),
    },
  },
})
