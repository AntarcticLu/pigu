export * as SwarmTools from "./swarm.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import type { SessionMetadata } from "@opencode/schema/session-metadata"
import { Subagent } from "@opencode/schema/subagent"
import { Swarm } from "@opencode/schema/swarm"
import { Global } from "@opencode/util/global"
import { Effect, Option, Schema } from "effect"
import type { PluginInternal } from "../../plugin/internal.js"
import { SwarmPlugin } from "../../plugin/swarm.js"
import { RemoteServer } from "../../remote-server.js"
import { Session } from "../../session.js"
import { SessionSchema } from "../../session/schema.js"

export const NAMESPACE = "swarm"

const ManageInput = Schema.Struct({
  action: Schema.Literals(["status", "add", "model", "kill", "merge", "title"]).annotate({
    description: "Swarm management action to run.",
  }),
  name: Schema.optionalKey(Schema.String).annotate({
    description:
      "Worker roster name (lowercase a-z, 0-9, '-', '_', up to 24 chars; not leader/all/user). Required for add, model, kill, merge.",
  }),
  brief: Schema.optionalKey(Schema.String).annotate({
    description:
      "Clear assignment for a newly added worker (what it owns and what done looks like). Posted on the shared group chat.",
  }),
  model: Schema.optionalKey(Schema.String).annotate({
    description:
      'Optional model ref "providerID/modelID" or "providerID/modelID#variant". Omit to inherit leader model.',
  }),
  workspace: Schema.optionalKey(Swarm.WorkspaceMode).annotate({
    description:
      'Workspace mode for a local worker: "worktree" gives an isolated Git worktree so parallel code edits never collide; "inherit" shares the main directory (best for read-only reviewers or non-Git folders). Ignored when `server` is set.',
  }),
  server: Schema.optionalKey(Schema.String).annotate({
    description:
      "Optional connected remote SSH server name or key (from status/system prompt) to run this worker cross-device on that SSH host instead of locally.",
  }),
  targetDirectory: Schema.optionalKey(Schema.String).annotate({
    description:
      'Optional working directory on the remote SSH server (e.g. "/tmp/project" or "~/app"). Only used when `server` is set.',
  }),
  title: Schema.optionalKey(Schema.String).annotate({
    description: "Short display title for the Swarm (for action='title').",
  }),
})

const ManageOutput = Schema.Unknown

const PostInput = Schema.Struct({
  text: Schema.String.annotate({
    description:
      "Message to post on the shared Team group chat. Include explicit @<name> (e.g. @leader, @frontend) to wake or steer a teammate, or @all to broadcast.",
  }),
})

const PostOutput = Schema.Struct({
  ok: Schema.Boolean,
  deliveredTo: Schema.Array(Schema.String),
})

const TaskInput = Schema.Struct({
  action: Schema.Literals(["list", "create", "claim", "update", "complete"]).annotate({
    description: "Shared task board action.",
  }),
  id: Schema.optionalKey(Schema.String).annotate({
    description: "Task ID (required for claim, update, complete).",
  }),
  title: Schema.optionalKey(Schema.String).annotate({
    description: "Short task title (required for create).",
  }),
  description: Schema.optionalKey(Schema.String).annotate({
    description: "Optional task details or acceptance criteria.",
  }),
  owner: Schema.optionalKey(Schema.String).annotate({
    description: "Optional member name owning this task.",
  }),
  status: Schema.optionalKey(Swarm.TaskStatus).annotate({
    description: "Task status for create/update.",
  }),
  dependsOn: Schema.optionalKey(Schema.Array(Schema.String)).annotate({
    description: "Optional prerequisite task IDs.",
  }),
})

const TaskOutput = Schema.Struct({
  ok: Schema.Boolean,
  tasks: Schema.Array(Swarm.TaskItem),
})

export function isSwarmSessionMetadata(metadata: SessionMetadata | undefined): boolean {
  if (!metadata) return false

  if (metadata.piguRemoteTeamWorker === true) return false

  if (Subagent.readCollaborationMode(metadata) === "swarm") return true

  return typeof metadata[Swarm.SWARM_ROOT_SESSION_METADATA_KEY] === "string"
}

export const Plugin: PluginInternal.InternalPlugin = {
  id: "opencode.tool.swarm",
  effect: Effect.fn("SwarmTools.Plugin")(function* (ctx: Context) {
    const global = yield* Global.Service
    const sessions = yield* Session.Service
    const dataDir = global.data

    const requireSwarmContext = Effect.fn("SwarmTools.requireSwarmContext")(function* (sessionID: string) {
      const resolved = yield* SwarmPlugin.resolveSwarmForSession({
        dataDir,
        sessions,
        sessionID,
      })

      if (!resolved) {
        return yield* new ToolFailure({
          message: "This session is not part of an active Swarm. Swarm tools are only available in Swarm mode.",
        })
      }

      return resolved
    })

    yield* ctx.tool.transform((editor) => {
      editor.add({
        name: "manage",
        description:
          "Manage the active Pigu Swarm team: check status, spawn persistent parallel workers (optionally in isolated Git worktrees), switch a worker's model, merge a worker's worktree back into the main workspace, kill a finished worker, or set the Swarm title.",
        input: ManageInput,
        output: ManageOutput,
        options: { namespace: NAMESPACE, codemode: false },
        execute: Effect.fn("SwarmTools.manage")(function* (input, context) {
          const { swarm, member } = yield* requireSwarmContext(context.sessionID)

          if (input.action === "status") {
            const snap = yield* SwarmPlugin.getSnapshot({
              dataDir,
              sessions,
              directory: swarm.directory,
              sessionID: swarm.swarmID,
            })

            const roster = snap.members.map((item) => ({
              name: item.name,
              role: item.role,
              status: item.status,
              model: item.model,
              workspace: item.workspace,
              ...(item.target ? { target: item.target } : {}),
              ...(item.lastError ? { lastError: item.lastError } : {}),
              changedFiles: item.worktree?.changedFiles ?? 0,
              merged: item.worktree?.merged ?? false,
            }))
            const remotes = RemoteServer.list().map((item) => ({ key: item.key, name: item.name }))

            return {
              output: {
                swarmID: snap.swarmID,
                title: snap.title,
                gitAvailable: snap.gitAvailable,
                members: roster,
                remotes,
                tasks: snap.tasks,
              },
              content: JSON.stringify({ title: snap.title, members: roster, remotes, tasks: snap.tasks }, null, 2),
            }
          }

          if (input.action === "title") {
            if (!input.title?.trim()) {
              return yield* new ToolFailure({ message: "title is required when action='title'." })
            }

            yield* SwarmPlugin.setTitle({
              dataDir,
              sessions,
              swarmID: swarm.swarmID,
              title: input.title,
            }).pipe(Effect.mapError((error) => new ToolFailure({ message: String(error) })))

            return {
              output: { ok: true, title: input.title.trim() },
              content: `Swarm title set to "${input.title.trim()}".`,
            }
          }

          if (input.action === "add") {
            if (!input.name?.trim()) {
              return yield* new ToolFailure({ message: "name is required when action='add'." })
            }

            const snap = yield* SwarmPlugin.addWorker({
              dataDir,
              sessions,
              directory: swarm.directory,
              sessionID: swarm.swarmID,
              callerName: member.name,
              name: input.name,
              brief: input.brief,
              model: input.model,
              workspace: input.workspace,
              serverKey: input.server,
              targetDirectory: input.targetDirectory,
            }).pipe(
              Effect.mapError(
                (error) => new ToolFailure({ message: error instanceof Error ? error.message : String(error) }),
              ),
            )

            const added = snap.members.find((item) => item.name === Swarm.normalizeWorkerName(input.name!))
            const locationNote = added?.target
              ? `remote SSH ${added.target.serverName ?? added.target.serverKey}${added.target.directory ? ` at ${added.target.directory}` : ""}`
              : `workspace: ${added?.workspace ?? "inherit"}${added?.worktree?.directory ? ` at ${added.worktree.directory}` : ""}`

            return {
              output: {
                ok: true,
                worker: added?.name ?? input.name,
                workspace: added?.workspace ?? "inherit",
                worktreeDirectory: added?.worktree?.directory,
                target: added?.target,
                status: added?.status ?? "waiting",
              },
              content: `Added worker @${added?.name ?? input.name} (${locationNote}, status: ${added?.status ?? "waiting"}). Do not poll; it will post back when done.`,
            }
          }

          if (input.action === "model") {
            if (!input.name?.trim() || !input.model?.trim()) {
              return yield* new ToolFailure({ message: "name and model are required when action='model'." })
            }

            yield* SwarmPlugin.setMemberModel({
              dataDir,
              sessions,
              directory: swarm.directory,
              sessionID: swarm.swarmID,
              name: input.name,
              model: input.model,
            }).pipe(
              Effect.mapError(
                (error) => new ToolFailure({ message: error instanceof Error ? error.message : String(error) }),
              ),
            )

            return {
              output: { ok: true, name: input.name, model: input.model },
              content: `Switched @${Swarm.normalizeWorkerName(input.name)} to model ${input.model}.`,
            }
          }

          if (input.action === "merge") {
            if (member.role !== "leader") {
              return yield* new ToolFailure({ message: "Only leader can merge a worker worktree." })
            }

            if (!input.name?.trim()) {
              return yield* new ToolFailure({ message: "name is required when action='merge'." })
            }

            const merged = yield* SwarmPlugin.mergeWorktree({
              dataDir,
              sessions,
              sessionID: swarm.swarmID,
              name: input.name,
            }).pipe(
              Effect.mapError(
                (error) => new ToolFailure({ message: error instanceof Error ? error.message : String(error) }),
              ),
            )

            if (!merged.ok) {
              return yield* new ToolFailure({ message: merged.message })
            }

            return {
              output: { ok: true, message: merged.message },
              content: merged.message,
            }
          }

          if (member.role !== "leader") {
            return yield* new ToolFailure({ message: "Only leader can kill workers." })
          }

          if (!input.name?.trim()) {
            return yield* new ToolFailure({ message: "name is required when action='kill'." })
          }

          yield* SwarmPlugin.removeWorker({
            dataDir,
            sessions,
            directory: swarm.directory,
            sessionID: swarm.swarmID,
            name: input.name,
          }).pipe(
            Effect.mapError(
              (error) => new ToolFailure({ message: error instanceof Error ? error.message : String(error) }),
            ),
          )

          return {
            output: { ok: true, killed: Swarm.normalizeWorkerName(input.name) },
            content: `Worker @${Swarm.normalizeWorkerName(input.name)} has been terminated and cleaned up.`,
          }
        }),
      })

      editor.add({
        name: "post",
        description:
          "Post a public message to the Team group chat. Mention teammates explicitly with @<name> (e.g. @leader, @frontend) or @all to wake or steer them. Do not send pure politeness replies with @mentions.",
        input: PostInput,
        output: PostOutput,
        options: { namespace: NAMESPACE, codemode: false },
        execute: Effect.fn("SwarmTools.post")(function* (input, context) {
          const { swarm, member } = yield* requireSwarmContext(context.sessionID)
          const res = yield* SwarmPlugin.postAndWake({
            dataDir,
            sessions,
            swarmID: swarm.swarmID,
            from: member.name,
            text: input.text,
            kind: "chat",
            skipWakeForSessionID: context.sessionID,
          }).pipe(
            Effect.mapError(
              (error) => new ToolFailure({ message: error instanceof Error ? error.message : String(error) }),
            ),
          )

          return {
            output: { ok: true, deliveredTo: res.deliveredTo },
            content:
              res.deliveredTo.length > 0
                ? `Posted to Swarm group chat and notified: ${res.deliveredTo.map((item) => `@${item}`).join(", ")}.`
                : "Posted to Swarm group chat.",
          }
        }),
      })

      editor.add({
        name: "task",
        description:
          "Manage the Swarm shared task board: list, create, claim, update, or complete tasks so teammates stay aligned without stepping on each other.",
        input: TaskInput,
        output: TaskOutput,
        options: { namespace: NAMESPACE, codemode: false },
        execute: Effect.fn("SwarmTools.task")(function* (input, context) {
          const { swarm, member } = yield* requireSwarmContext(context.sessionID)
          const res = yield* SwarmPlugin.manageTask({
            dataDir,
            sessions,
            swarmID: swarm.swarmID,
            callerName: member.name,
            action: input.action,
            id: input.id,
            title: input.title,
            description: input.description,
            owner: input.owner,
            status: input.status,
            dependsOn: input.dependsOn,
          }).pipe(
            Effect.mapError(
              (error) => new ToolFailure({ message: error instanceof Error ? error.message : String(error) }),
            ),
          )

          return {
            output: { ok: true, tasks: res.tasks },
            content: JSON.stringify(res.tasks, null, 2),
          }
        }),
      })
    })

    const filterTools = (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        const session = yield* sessions.get(SessionSchema.ID.make(event.sessionID)).pipe(Effect.option)
        const enabled = Option.isSome(session) && isSwarmSessionMetadata(session.value.metadata)

        if (enabled) return
        delete event.tools["swarm_manage"]
        delete event.tools["swarm_post"]
        delete event.tools["swarm_task"]
      })

    yield* ctx.session.hook("context", filterTools)
    yield* ctx.session.hook("compaction", filterTools)
    yield* ctx.session.hook("generate", filterTools)
  }),
}
