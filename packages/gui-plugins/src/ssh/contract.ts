import { Schema } from "effect"
import { Ipc, Registry } from "@opencode/plugin/gui"

export const SshConfig = Schema.Struct({ id: Schema.String, target: Schema.String, name: Schema.String })

export type SshConfig = typeof SshConfig.Type

export const SshHttp = Schema.Struct({ url: Schema.String, password: Schema.String })

export type SshHttp = typeof SshHttp.Type

export const SshStage = Schema.Literals([
  "disconnected",
  "connecting",
  "ready",
  "authentication",
  "incompatible",
  "failed",
])

export const SshPrompt = Schema.Struct({
  id: Schema.String,
  text: Schema.String,
  confirm: Schema.Boolean,
})

export type SshPrompt = typeof SshPrompt.Type

export const SshError = Schema.Literals([
  "connection",
  "input",
  "platform",
  "version",
  "install",
  "service",
  "host-key",
  "ssh-missing",
  "unpublished",
])

export type SshError = typeof SshError.Type

export const SshItem = Schema.Struct({
  config: SshConfig,
  saved: Schema.Boolean,
  destination: Schema.optional(Schema.String),
  stage: SshStage,
  /** Set only while `stage` is `ready`. */
  http: Schema.optional(SshHttp),
  prompt: Schema.optional(SshPrompt),
  authenticatingElsewhere: Schema.optional(Schema.Boolean),
  /** A `failed` server that main reconnects by itself; without it, the server waits for the user. */
  retrying: Schema.optional(Schema.Boolean),
  detail: Schema.String,
  error: Schema.optional(SshError),
})

export type SshItem = typeof SshItem.Type

/** `revision` grows with every push, so a caller can wait for the state that follows its request. */
export const SshState = Schema.Struct({ servers: Schema.Array(SshItem), revision: Schema.Number })

export type SshState = typeof SshState.Type

export const SshStart = Schema.Struct({
  id: Schema.String,
  target: Schema.String,
  name: Schema.String,
  replace: Schema.optional(Schema.Boolean),
  background: Schema.optional(Schema.Boolean),
})

export type SshStart = typeof SshStart.Type

const Id = Schema.Struct({ id: Schema.String })

export const SshUpdateInfo = Schema.Struct({
  status: Schema.Literals(["available", "up-to-date", "offline"]),
  currentVersion: Schema.optional(Schema.String),
  latestVersion: Schema.optional(Schema.String),
})

export type SshUpdateInfo = typeof SshUpdateInfo.Type

/** SSH connections, owned by the main process. Prompts reach only the window that started the attempt. */
export const Ssh = Ipc.define({
  id: "ssh",
  state: SshState,
  methods: {
    /** Resolves with the state revision that includes the admitted attempt. */
    start: { input: SshStart, output: Schema.Number },
    resolve: { input: Id, output: Schema.NullOr(SshHttp) },
    respond: { input: Schema.Struct({ id: Schema.String, prompt: Schema.String, value: Schema.String }) },
    cancel: { input: Id },
    forget: { input: Id },
    checkUpdate: {
      input: Schema.Struct({ id: Schema.String, currentVersion: Schema.optional(Schema.String) }),
      output: SshUpdateInfo,
    },
    setTargetVersion: {
      input: Schema.Struct({ id: Schema.String, version: Schema.NullOr(Schema.String) }),
    },
  },
})

export interface SshLiveConnection {
  readonly id: string
  readonly name: string
  readonly target: string
  readonly host: string
  readonly sshBinary: string
  readonly sshArgs: readonly string[]
  readonly controlPath?: string
  readonly askpassEnv?: Readonly<Record<string, string | undefined>>
}

export interface SshRuntimeService {
  resolveConnection(id: string): SshLiveConnection | undefined
  listSaved(): readonly SshConfig[]
}

/** Main-process registry exposing active SSH connections (ControlPath + askpass env) for sibling desktop plugins. */
export const SshRuntime = Registry.define<SshRuntimeService>("ssh.runtime")
