export * as Subagent from "./subagent.js"

import { Option, Schema } from "effect"
import { Permission } from "./permission.js"
import { Rpc } from "./rpc.js"
import { optional } from "./schema.js"
import type { SessionMetadata } from "./session-metadata.js"

export const COLLABORATION_MODE_METADATA_KEY = "piguCollaborationMode"

export const CollaborationMode = Schema.Literals(["single", "subagent", "swarm"])
export type CollaborationMode = typeof CollaborationMode.Type

export const Scope = Schema.Literals(["global", "project"])
export type Scope = typeof Scope.Type

export const RunStatus = Schema.Literals(["running", "completed", "error", "idle"])
export type RunStatus = typeof RunStatus.Type

export interface Target extends Schema.Schema.Type<typeof Target> {}
export const Target = Schema.Struct({
  serverKey: Schema.String,
  serverName: optional(Schema.String),
  directory: optional(Schema.String),
}).annotate({ identifier: "Subagent.Target" })

export interface Role extends Schema.Schema.Type<typeof Role> {}
export const Role = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  description: Schema.String,
  builtin: Schema.Boolean,
  enabled: Schema.Boolean,
  readOnly: Schema.Boolean,
  system: optional(Schema.String),
  steps: optional(Schema.Number),
  permissions: Schema.Array(Permission.Rule),
  globalModel: optional(Schema.String),
  projectModel: optional(Schema.String),
  effectiveModel: optional(Schema.String),
  configuredModel: optional(Schema.String),
  target: optional(Target),
}).annotate({ identifier: "Subagent.Role" })

export interface Run extends Schema.Schema.Type<typeof Run> {}
export const Run = Schema.Struct({
  sessionID: Schema.String,
  parentSessionID: Schema.String,
  title: Schema.String,
  agent: Schema.String,
  model: optional(Schema.String),
  serverKey: optional(Schema.String),
  serverName: optional(Schema.String),
  directory: optional(Schema.String),
  status: RunStatus,
  createdAt: Schema.Number,
  updatedAt: Schema.Number,
}).annotate({ identifier: "Subagent.Run" })

export interface Snapshot extends Schema.Schema.Type<typeof Snapshot> {}
export const Snapshot = Schema.Struct({
  directory: Schema.String,
  roles: Schema.Array(Role),
  runs: Schema.Array(Run),
}).annotate({ identifier: "Subagent.Snapshot" })

export interface SetModelInput extends Schema.Schema.Type<typeof SetModelInput> {}
export const SetModelInput = Schema.Struct({
  scope: Scope,
  directory: optional(Schema.String),
  agentID: Schema.String,
  model: Schema.String,
}).annotate({ identifier: "Subagent.SetModelInput" })

export interface SetEnabledInput extends Schema.Schema.Type<typeof SetEnabledInput> {}
export const SetEnabledInput = Schema.Struct({
  directory: optional(Schema.String),
  agentID: Schema.String,
  enabled: Schema.Boolean,
}).annotate({ identifier: "Subagent.SetEnabledInput" })

export interface SetTargetInput extends Schema.Schema.Type<typeof SetTargetInput> {}
export const SetTargetInput = Schema.Struct({
  directory: optional(Schema.String),
  agentID: Schema.String,
  serverKey: optional(Schema.String),
  serverName: optional(Schema.String),
  targetDirectory: optional(Schema.String),
}).annotate({ identifier: "Subagent.SetTargetInput" })

export interface ChangedEvent extends Schema.Schema.Type<typeof ChangedEvent> {}
export const ChangedEvent = Schema.Struct({
  directory: Schema.String,
  snapshot: Snapshot,
}).annotate({ identifier: "Subagent.ChangedEvent" })

const decodeCollaborationMetadata = Schema.decodeUnknownOption(
  Schema.Struct({
    [COLLABORATION_MODE_METADATA_KEY]: CollaborationMode,
  }),
)

export function isCollaborationMode(value: string | undefined): value is CollaborationMode {
  return value === "single" || value === "subagent" || value === "swarm"
}

export function readCollaborationMode(metadata: SessionMetadata | undefined): CollaborationMode | undefined {
  if (!metadata) return undefined
  const decoded = decodeCollaborationMetadata(metadata)

  return Option.isSome(decoded) ? decoded.value[COLLABORATION_MODE_METADATA_KEY] : undefined
}

export const Definition = Rpc.define({
  id: "opencode.subagent",
  methods: {
    snapshot: {
      input: Schema.toStandardSchemaV1(
        Schema.Struct({
          directory: optional(Schema.String),
          sessionID: optional(Schema.String),
        }),
      ),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    setModel: {
      input: Schema.toStandardSchemaV1(SetModelInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    setEnabled: {
      input: Schema.toStandardSchemaV1(SetEnabledInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
    setTarget: {
      input: Schema.toStandardSchemaV1(SetTargetInput),
      output: Schema.toStandardSchemaV1(Snapshot),
    },
  },
  events: {
    changed: {
      schema: Schema.toStandardSchemaV1(ChangedEvent),
    },
  },
})
