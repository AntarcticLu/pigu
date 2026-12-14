export * as VsCodePlugin from "./vscode.js"

import { SystemPart, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { optional } from "@opencode/schema/schema"
import { Swarm } from "@opencode/schema/swarm"
import { Effect, Option, Schema } from "effect"
import { FileAccess } from "../file-access.js"
import { Permission } from "../permission.js"
import { SessionSchema } from "../session/schema.js"
import { ShellParse } from "../shell/parse.js"
import { ShellSelect } from "../shell/select.js"
import type { PluginInternal } from "./internal.js"
import { VsCodeBridgeClient } from "./vscode-bridge-client.js"

export const NAMESPACE = "vscode"

const OpenFileInput = Schema.Struct({
  path: Schema.String.annotate({
    description: "Workspace-relative or absolute path of the file to open in VS Code (supports code, text, markdown, and .ipynb notebooks).",
  }),
  line: optional(Schema.Int.check(Schema.isGreaterThan(0))).annotate({
    description: "Optional 1-based start line number to jump to and highlight.",
  }),
  endLine: optional(Schema.Int.check(Schema.isGreaterThan(0))).annotate({
    description: "Optional 1-based end line number to highlight.",
  }),
  reveal: optional(Schema.Boolean).annotate({
    description: "When true, also highlight the file inside VS Code's Explorer directory tree.",
  }),
})

const OpenDiffInput = Schema.Struct({
  path: Schema.String.annotate({
    description: "Target file path to diff. Without comparePath, opens its Git working-tree diff in VS Code.",
  }),
  comparePath: optional(Schema.String).annotate({
    description: "Optional second file path to compare side-by-side against `path`.",
  }),
  title: optional(Schema.String).annotate({
    description: "Optional title shown on the VS Code diff tab.",
  }),
})

const SetSidebarInput = Schema.Struct({
  visible: Schema.Boolean.annotate({
    description: "True to expand VS Code's right-side Explorer file tree; false to collapse it.",
  }),
  revealPath: optional(Schema.String).annotate({
    description: "Optional file path to highlight in the Explorer directory tree after expanding.",
  }),
})

const SetTerminalInput = Schema.Struct({
  visible: Schema.Boolean.annotate({
    description: "True to show VS Code's bottom integrated terminal panel; false to hide it.",
  }),
})

const RunInTerminalInput = Schema.Struct({
  command: Schema.String.annotate({
    description:
      "Shell command to execute visibly inside VS Code's bottom integrated terminal (ideal for dev servers, watchers, or interactive scripts the user wants to watch). For short commands where you need stdout/exit code, prefer the shell tool instead.",
  }),
  name: optional(Schema.String).annotate({
    description: "Optional VS Code terminal name to reuse or create (defaults to active terminal or 'Pigu').",
  }),
  cwd: optional(Schema.String).annotate({
    description: "Optional working directory for a newly created terminal (defaults to workspace root).",
  }),
  show: optional(Schema.Boolean).annotate({
    description: "Whether to reveal the bottom terminal panel (defaults to true).",
  }),
})

const GetStateInput = Schema.Struct({})

const GenericOutput = Schema.Unknown

function stripVsCodeTools(tools: SessionHooks["context"]["tools"]) {
  for (const key of Object.keys(tools)) {
    if (key === NAMESPACE || key.startsWith(`${NAMESPACE}_`)) {
      delete tools[key]
    }
  }
}

function containsUnsafeTerminalControlChars(command: string): boolean {
  for (let i = 0; i < command.length; i += 1) {
    const code = command.charCodeAt(i)

    if ((code < 0x20 && code !== 0x09 && code !== 0x0a && code !== 0x0d) || code === 0x7f) {
      return true
    }
  }

  return false
}

function isDelegatedChildSession(session: {
  readonly parentID?: string
  readonly metadata?: Readonly<Record<string, unknown>>
}): boolean {
  if (session.parentID !== undefined) return true

  if (session.metadata?.piguRemoteSubagent === true) return true

  if (session.metadata?.piguRemoteTeamWorker === true) return true

  return session.metadata?.[Swarm.SWARM_ROLE_METADATA_KEY] === "worker"
}

export const Plugin = {
  id: "opencode.vscode",
  effect: Effect.fn("VsCodePlugin.Plugin")(function* (ctx: Context) {
    const access = yield* FileAccess.Service
    const permission = yield* Permission.Service
    const shellSelect = yield* ShellSelect.Service

    const assertTopLevelVsCodeAllowed = Effect.fn("VsCodePlugin.assertTopLevelVsCodeAllowed")(function* (
      sessionID: string,
    ) {
      if (!VsCodeBridgeClient.readBridgeConfig()) {
        return yield* new ToolFailure({ message: "Pigu Desktop VS Code bridge is not available in this environment." })
      }

      const session = yield* ctx.session.get({ sessionID: SessionSchema.ID.make(sessionID) }).pipe(Effect.option)

      if (Option.isSome(session) && isDelegatedChildSession(session.value)) {
        return yield* new ToolFailure({
          message: "VS Code UI tools are only available in top-level sessions, not in delegated SubAgent or Team Worker sessions.",
        })
      }
    })

    const runRpc = Effect.fn("VsCodePlugin.runRpc")(function* (
      command: VsCodeBridgeClient.RpcCommand,
      options?: { readonly autoOpen?: boolean; readonly timeoutMs?: number },
    ) {
      const response = yield* Effect.promise(() =>
        VsCodeBridgeClient.callVsCodeRpc(ctx.location.directory, command, options),
      )

      if (!response.ok) {
        return yield* new ToolFailure({ message: response.error })
      }

      return response.result
    })

    // Layer 1: Inject live VS Code IDE context (active file, selection, open tabs, LSP diagnostics, terminals)
    // only on top-level user-facing sessions when VS Code is actively connected for this workspace.
    // Strip vscode.* tools in headless environments and in delegated SubAgent / Team Worker child sessions so
    // background workers never fight over the user's editor or fail on isolated worktree directories.
    const contextHook = (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        if (!VsCodeBridgeClient.readBridgeConfig()) {
          stripVsCodeTools(event.tools)

          return
        }

        const session = yield* ctx.session.get({ sessionID: event.sessionID }).pipe(Effect.option)

        if (Option.isSome(session) && isDelegatedChildSession(session.value)) {
          stripVsCodeTools(event.tools)

          return
        }

        const state = yield* Effect.promise(() => VsCodeBridgeClient.fetchVsCodeState(ctx.location.directory))

        if (!state?.active || !state.state) return

        event.system.push(SystemPart.make(VsCodeBridgeClient.formatVsCodeContext(state.state, ctx.location.directory)))
      }).pipe(Effect.catch(() => Effect.void))

    yield* ctx.session.hook("context", contextHook)
    yield* ctx.session.hook("compaction", contextHook)
    yield* ctx.session.hook("generate", contextHook)

    // Layer 2: Assistive UI control tools over Pigu's embedded VS Code editor, Explorer sidebar, and terminal.
    yield* ctx.tool
      .transform((editor) => {
        editor.namespace({
          name: NAMESPACE,
          description:
            "Assistive UI controls for Pigu Desktop's embedded VS Code window, focused on showing code to the user. Never use vscode.* for routine file reading, editing, searching, or background commands — always use read/edit/write/shell directly. Only call vscode.* when the user wants to view, navigate, diff, or watch a command visibly inside VS Code.",
        })

        editor.add({
          name: "open_file",
          description:
            "Open a file or Jupyter notebook in Pigu's embedded VS Code editor (automatically opening the VS Code tab if needed), optionally jumping to a line range or revealing it in the Explorer sidebar.",
          input: OpenFileInput,
          output: GenericOutput,
          options: { namespace: NAMESPACE, codemode: false },
          execute: (input, toolCtx) =>
            Effect.gen(function* () {
              yield* assertTopLevelVsCodeAllowed(toolCtx.sessionID)
              const target = yield* access
                .authorizeRead(input.path, toolCtx)
                .pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))

              const cmd: Extract<VsCodeBridgeClient.RpcCommand, { type: "openFile" }> = {
                type: "openFile",
                path: target.absolute,
              }

              const openPayload = {
                ...cmd,
                ...(input.line !== undefined ? { line: input.line } : undefined),
                ...(input.endLine !== undefined ? { endLine: input.endLine } : undefined),
                ...(input.reveal !== undefined ? { reveal: input.reveal } : undefined),
              }

              const result = yield* runRpc(openPayload, { autoOpen: true })

              return {
                output: result,
                content: `Opened ${target.resource} in VS Code${input.line ? ` at line ${input.line}` : ""}.`,
              }
            }),
        })

        editor.add({
          name: "open_diff",
          description:
            "Open a side-by-side Diff view in VS Code (shows the file's Git diff when comparePath is omitted, or compares comparePath against path).",
          input: OpenDiffInput,
          output: GenericOutput,
          options: { namespace: NAMESPACE, codemode: false },
          execute: (input, toolCtx) =>
            Effect.gen(function* () {
              yield* assertTopLevelVsCodeAllowed(toolCtx.sessionID)
              const target = yield* access
                .authorizeRead(input.path, toolCtx)
                .pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))
              const compare = input.comparePath
                ? yield* access
                    .authorizeRead(input.comparePath, toolCtx)
                    .pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))
                : undefined

              const cmd: Extract<VsCodeBridgeClient.RpcCommand, { type: "openDiff" }> = {
                type: "openDiff",
                path: target.absolute,
                ...(compare ? { comparePath: compare.absolute } : {}),
                ...(input.title !== undefined ? { title: input.title } : {}),
              }

              const result = yield* runRpc(cmd, { autoOpen: true })

              return {
                output: result,
                content: compare
                  ? `Opened diff between ${compare.resource} and ${target.resource} in VS Code.`
                  : `Opened Git diff for ${target.resource} in VS Code.`,
              }
            }),
        })

        editor.add({
          name: "set_sidebar",
          description:
            "Expand or collapse VS Code's right-side Explorer file directory sidebar, optionally revealing and highlighting a specific workspace file.",
          input: SetSidebarInput,
          output: GenericOutput,
          options: { namespace: NAMESPACE, codemode: false },
          execute: (input, toolCtx) =>
            Effect.gen(function* () {
              yield* assertTopLevelVsCodeAllowed(toolCtx.sessionID)
              const reveal = input.revealPath
                ? yield* access
                    .resolve({ path: input.revealPath, kind: "file" })
                    .pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))
                : undefined

              if (reveal) {
                yield* access
                  .authorizeExternal([reveal], toolCtx)
                  .pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))
              }

              const cmd: Extract<VsCodeBridgeClient.RpcCommand, { type: "setSidebar" }> = {
                type: "setSidebar",
                visible: input.visible,
                ...(reveal ? { revealPath: reveal.absolute } : {}),
              }

              const result = yield* runRpc(cmd, { autoOpen: true })

              return {
                output: result,
                content: input.visible
                  ? reveal
                    ? `Expanded VS Code Explorer sidebar and revealed ${reveal.resource}.`
                    : "Expanded VS Code Explorer sidebar."
                  : "Collapsed VS Code Explorer sidebar.",
              }
            }),
        })

        editor.add({
          name: "set_terminal",
          description: "Show or hide VS Code's bottom integrated terminal panel.",
          input: SetTerminalInput,
          output: GenericOutput,
          options: { namespace: NAMESPACE, codemode: false },
          execute: (input, toolCtx) =>
            Effect.gen(function* () {
              yield* assertTopLevelVsCodeAllowed(toolCtx.sessionID)
              const result = yield* runRpc({ type: "setTerminal", visible: input.visible }, { autoOpen: true })

              return {
                output: result,
                content: input.visible ? "Opened VS Code integrated terminal." : "Closed VS Code integrated terminal panel.",
              }
            }),
        })

        editor.add({
          name: "run_in_terminal",
          description:
            "Run a shell command visibly inside VS Code's bottom integrated terminal (ideal for dev servers, watchers, or interactive scripts the user wants to watch). Requires shell permission approval.",
          input: RunInTerminalInput,
          output: GenericOutput,
          options: { namespace: NAMESPACE, codemode: false },
          execute: (input, toolCtx) =>
            Effect.gen(function* () {
              yield* assertTopLevelVsCodeAllowed(toolCtx.sessionID)
              const trimmed = input.command.trim()

              if (!trimmed) {
                return yield* new ToolFailure({ message: "Command cannot be empty." })
              }

              if (containsUnsafeTerminalControlChars(trimmed)) {
                return yield* new ToolFailure({
                  message: "Command contains disallowed terminal control characters.",
                })
              }

              const target = yield* access
                .resolve({ path: input.cwd ?? ctx.location.directory, kind: "directory" })
                .pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))

              const shellPath = yield* shellSelect.resolve({ priority: "compat" })
              const parsed = yield* ShellParse.scan(trimmed, shellPath, target.absolute).pipe(
                Effect.mapError((error) => new ToolFailure({ message: error.message })),
              )
              const directories = yield* Effect.forEach(parsed.directories, (directory) =>
                access.resolve({
                  path: FileAccess.resolvePath(target.absolute, directory),
                  kind: "directory",
                }),
              ).pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))

              yield* access
                .authorizeExternal([target, ...directories], toolCtx)
                .pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))

              const resources = parsed.commands.length > 0 ? parsed.commands.map((c) => c.resource) : [trimmed]
              const save = parsed.commands.length > 0 ? parsed.commands.map((c) => c.save) : [trimmed]

              yield* permission
                .assert({
                  action: "shell",
                  resources,
                  save,
                  ...Permission.invocation(toolCtx),
                })
                .pipe(Effect.mapError((error) => new ToolFailure({ message: error.message })))

              const cmd: Extract<VsCodeBridgeClient.RpcCommand, { type: "runInTerminal" }> = {
                type: "runInTerminal",
                command: trimmed,
                cwd: target.absolute,
                ...(input.name !== undefined ? { name: input.name } : {}),
                ...(input.show !== undefined ? { show: input.show } : {}),
              }

              const result = yield* runRpc(cmd, { autoOpen: true })

              return {
                output: result,
                content: `Sent command to VS Code integrated terminal: \`${trimmed}\``,
              }
            }),
        })

        editor.add({
          name: "get_state",
          description:
            "Read live state from Pigu's embedded VS Code editor: active file, cursor line/column, selected code, open tabs, workspace LSP diagnostics (errors & warnings), and open terminals.",
          input: GetStateInput,
          output: GenericOutput,
          options: { namespace: NAMESPACE, codemode: false },
          execute: (_input, toolCtx) =>
            Effect.gen(function* () {
              yield* assertTopLevelVsCodeAllowed(toolCtx.sessionID)
              const rpcRes = yield* Effect.promise(() =>
                VsCodeBridgeClient.callVsCodeRpc(ctx.location.directory, { type: "getState" }, { autoOpen: false, timeoutMs: 4_000 }),
              )

              if (rpcRes.ok) {
                return {
                  output: { active: true, connected: true, state: rpcRes.result },
                  content: JSON.stringify(rpcRes.result, null, 2),
                }
              }

              const cached = yield* Effect.promise(() => VsCodeBridgeClient.fetchVsCodeState(ctx.location.directory))

              if (cached?.active && cached.state) {
                return {
                  output: cached,
                  content: JSON.stringify(cached.state, null, 2),
                }
              }

              return {
                output: { active: false, connected: false, state: null },
                content: "VS Code is not currently open for this workspace.",
              }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
} satisfies PluginInternal.InternalPlugin
