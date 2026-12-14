export * as SubagentConfigPlugin from "./subagent-config.js"

import fs from "node:fs"
import path from "node:path"
import { define } from "@opencode/plugin/effect/plugin"
import type { RpcRegistration } from "@opencode/plugin/effect/rpc"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import { Subagent } from "@opencode/schema/subagent"
import { Global } from "@opencode/util/global"
import { DateTime, Effect, Option, Schema, Stream } from "effect"
import { Agent } from "../agent.js"
import { Job } from "../job.js"
import { Location } from "../location.js"
import { Permission } from "../permission.js"
import { Session } from "../session.js"
import { SessionSchema } from "../session/schema.js"
import { SubagentRemote } from "./subagent-remote.js"

const STORE_FILENAME = "pigu-subagent-models.json"
const BUILTIN_ORDER = new Map<string, number>([
  ["explore", 0],
  ["general", 1],
])

const StoreSchema = Schema.Struct({
  version: Schema.Number,
  global: Schema.Record(Schema.String, Schema.String),
  projects: Schema.Record(Schema.String, Schema.Record(Schema.String, Schema.String)),
  projectEnabledBuiltins: Schema.optionalKey(Schema.Record(Schema.String, Schema.Array(Schema.String))),
  projectDisabledCustom: Schema.optionalKey(Schema.Record(Schema.String, Schema.Array(Schema.String))),
  projectTargets: Schema.optionalKey(Schema.Record(Schema.String, Schema.Record(Schema.String, Subagent.Target))),
})

const decodeStoreFile = Schema.decodeUnknownOption(Schema.fromJsonString(StoreSchema))

export type SubagentModelStore = {
  readonly version: number
  readonly global: Record<string, string>
  readonly projects: Record<string, Record<string, string>>
  readonly projectEnabledBuiltins: Record<string, string[]>
  readonly projectDisabledCustom: Record<string, string[]>
  readonly projectTargets: Record<string, Record<string, Subagent.Target>>
}

type CatalogEntry = {
  readonly id: string
  readonly name: string
  readonly description: string
  readonly builtin: boolean
  readonly readOnly: boolean
  readonly system: string | undefined
  readonly steps: number | undefined
  readonly permissions: Permission.Rule[]
  readonly configuredModel: string | undefined
}

function emptyStore(): SubagentModelStore {
  return {
    version: 1,
    global: {},
    projects: {},
    projectEnabledBuiltins: {},
    projectDisabledCustom: {},
    projectTargets: {},
  }
}

export function isBuiltinSubagent(agentID: string): boolean {
  return BUILTIN_ORDER.has(agentID)
}

export function normalizeProjectDirectory(directory: string | undefined): string {
  if (!directory) return ""
  const trimmed = directory.trim()

  if (!trimmed) return ""
  const stripped = trimmed.replace(/[\\/]+$/, "")

  return stripped || trimmed
}

export function parseModelRefString(raw: string | undefined): Model.Ref | undefined {
  const trimmed = raw?.trim() ?? ""

  if (!trimmed) return undefined
  const slash = trimmed.indexOf("/")

  if (slash <= 0 || slash >= trimmed.length - 1) return undefined
  const providerID = trimmed.slice(0, slash).trim()
  const rest = trimmed.slice(slash + 1).trim()

  if (!providerID || !rest) return undefined
  const hash = rest.indexOf("#")
  const modelID = (hash > 0 ? rest.slice(0, hash) : rest).trim()
  const variant = hash > 0 ? rest.slice(hash + 1).trim() : ""

  if (!modelID) return undefined

  return Model.Ref.make({
    providerID: Provider.ID.make(providerID),
    id: Model.ID.make(modelID),
    ...(variant ? { variant: Model.VariantID.make(variant) } : {}),
  })
}

export function formatModelRef(model: Model.Ref | undefined): string | undefined {
  if (!model) return undefined

  return `${model.providerID}/${model.id}${model.variant ? `#${model.variant}` : ""}`
}

export function readSubagentModelStoreSync(configDir: string): SubagentModelStore {
  const filePath = path.join(configDir, STORE_FILENAME)

  if (!fs.existsSync(filePath)) return emptyStore()
  const raw = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(filePath, "utf8"))())

  if (!raw?.trim()) return emptyStore()
  const decoded = decodeStoreFile(raw)

  if (Option.isNone(decoded)) return emptyStore()

  return {
    version: 1,
    global: { ...decoded.value.global },
    projects: Object.fromEntries(
      Object.entries(decoded.value.projects).map(([dir, entries]) => [dir, { ...entries }]),
    ),
    projectEnabledBuiltins: Object.fromEntries(
      Object.entries(decoded.value.projectEnabledBuiltins ?? {}).map(([dir, items]) => [dir, [...items]]),
    ),
    projectDisabledCustom: Object.fromEntries(
      Object.entries(decoded.value.projectDisabledCustom ?? {}).map(([dir, items]) => [dir, [...items]]),
    ),
    projectTargets: Object.fromEntries(
      Object.entries(decoded.value.projectTargets ?? {}).map(([dir, entries]) => [
        dir,
        Object.fromEntries(Object.entries(entries).map(([agentID, target]) => [agentID, { ...target }])),
      ]),
    ),
  }
}

export function writeSubagentModelStoreSync(configDir: string, store: SubagentModelStore) {
  const filePath = path.join(configDir, STORE_FILENAME)
  fs.mkdirSync(configDir, { recursive: true })
  const tmpPath = `${filePath}.${process.pid}.${Date.now()}.tmp`
  fs.writeFileSync(tmpPath, `${JSON.stringify(store, null, 2)}\n`, "utf8")
  fs.renameSync(tmpPath, filePath)
}

export function updateSubagentModelStore(
  store: SubagentModelStore,
  input: Subagent.SetModelInput,
): SubagentModelStore {
  const agentID = input.agentID.trim()

  if (!agentID) return store
  const model = input.model.trim()

  if (input.scope === "global") {
    const nextGlobal = { ...store.global }

    if (model) nextGlobal[agentID] = model

    if (!model) delete nextGlobal[agentID]

    return {
      ...store,
      global: nextGlobal,
    }
  }

  const dir = normalizeProjectDirectory(input.directory)

  if (!dir) return store
  const nextProjects = { ...store.projects }
  const currentProject = { ...(nextProjects[dir] ?? {}) }

  if (model) currentProject[agentID] = model

  if (!model) delete currentProject[agentID]

  if (Object.keys(currentProject).length > 0) nextProjects[dir] = currentProject

  if (Object.keys(currentProject).length === 0) delete nextProjects[dir]

  return {
    ...store,
    projects: nextProjects,
  }
}

export function isSubagentEnabledForProject(
  store: SubagentModelStore,
  directory: string | undefined,
  agentID: string,
): boolean {
  const dir = normalizeProjectDirectory(directory)

  if (isBuiltinSubagent(agentID)) {
    return !!dir && (store.projectEnabledBuiltins[dir]?.includes(agentID) ?? false)
  }

  if (!dir) return true

  return !(store.projectDisabledCustom[dir]?.includes(agentID) ?? false)
}

export function updateSubagentEnabledStore(
  store: SubagentModelStore,
  input: Subagent.SetEnabledInput,
): SubagentModelStore {
  const agentID = input.agentID.trim()
  const dir = normalizeProjectDirectory(input.directory)

  if (!agentID || !dir) return store

  if (isBuiltinSubagent(agentID)) {
    const nextBuiltins = { ...store.projectEnabledBuiltins }
    const current = new Set(nextBuiltins[dir] ?? [])

    if (input.enabled) current.add(agentID)

    if (!input.enabled) current.delete(agentID)

    if (current.size > 0) nextBuiltins[dir] = [...current]

    if (current.size === 0) delete nextBuiltins[dir]

    return {
      ...store,
      projectEnabledBuiltins: nextBuiltins,
    }
  }

  const nextDisabled = { ...store.projectDisabledCustom }
  const current = new Set(nextDisabled[dir] ?? [])

  if (input.enabled) current.delete(agentID)

  if (!input.enabled) current.add(agentID)

  if (current.size > 0) nextDisabled[dir] = [...current]

  if (current.size === 0) delete nextDisabled[dir]

  return {
    ...store,
    projectDisabledCustom: nextDisabled,
  }
}

export function resolveEffectiveSubagentModel(
  store: SubagentModelStore,
  directory: string | undefined,
  agentID: string,
): string | undefined {
  const dir = normalizeProjectDirectory(directory)

  return dir ? store.projects[dir]?.[agentID] || undefined : undefined
}

export function resolveEffectiveSubagentTarget(
  store: SubagentModelStore,
  directory: string | undefined,
  agentID: string,
): Subagent.Target | undefined {
  const dir = normalizeProjectDirectory(directory)
  const target = dir ? store.projectTargets[dir]?.[agentID] : undefined

  return target?.serverKey ? target : undefined
}

export function updateSubagentTargetStore(
  store: SubagentModelStore,
  input: Subagent.SetTargetInput,
): SubagentModelStore {
  const agentID = input.agentID.trim()
  const dir = normalizeProjectDirectory(input.directory)

  if (!agentID || !dir) return store
  const nextTargets = { ...store.projectTargets }
  const currentProjectTargets = { ...(nextTargets[dir] ?? {}) }
  const previousServerKey = currentProjectTargets[agentID]?.serverKey ?? ""
  const nextServerKey = input.serverKey?.trim() ?? ""
  const nextServerName = input.serverName?.trim() ?? ""
  const nextTargetDir = input.targetDirectory?.trim() ?? ""

  if (!nextServerKey) {
    delete currentProjectTargets[agentID]
  }

  if (nextServerKey) {
    currentProjectTargets[agentID] = {
      serverKey: nextServerKey,
      ...(nextServerName ? { serverName: nextServerName } : {}),
      ...(nextTargetDir ? { directory: nextTargetDir } : {}),
    }
  }

  if (Object.keys(currentProjectTargets).length > 0) nextTargets[dir] = currentProjectTargets

  if (Object.keys(currentProjectTargets).length === 0) delete nextTargets[dir]

  // Switching execution host invalidates the previously selected model because each host has its own model/CLI catalog.
  if (previousServerKey === nextServerKey) {
    return {
      ...store,
      projectTargets: nextTargets,
    }
  }

  const nextProjects = { ...store.projects }
  const currentProjectModels = { ...(nextProjects[dir] ?? {}) }
  delete currentProjectModels[agentID]

  if (Object.keys(currentProjectModels).length > 0) nextProjects[dir] = currentProjectModels

  if (Object.keys(currentProjectModels).length === 0) delete nextProjects[dir]

  return {
    ...store,
    projects: nextProjects,
    projectTargets: nextTargets,
  }
}

export function isReadOnlySubagentPermissions(permissions: Permission.Ruleset): boolean {
  const edit = Permission.evaluate("edit", "*", permissions).effect
  const write = Permission.evaluate("write", "*", permissions).effect

  return edit === "deny" && write === "deny"
}

function mapJobStatus(status: Job.Status | undefined): Subagent.RunStatus {
  if (status === "running") return "running"

  if (status === "completed") return "completed"

  if (status === "error" || status === "cancelled") return "error"

  return "idle"
}

export const Plugin = define({
  id: "pigu.subagent.config",
  effect: Effect.fn("SubagentConfigPlugin.Plugin")(function* (ctx) {
    const global = yield* Global.Service
    const location = yield* Location.Service
    const agents = yield* Agent.Service
    const sessions = yield* Session.Service
    const jobs = yield* Job.Service

    const catalogByAgent = new Map<string, CatalogEntry>()

    yield* ctx.agent.transform((editor) => {
      catalogByAgent.clear()
      const store = readSubagentModelStoreSync(global.config)

      for (const agent of [...editor.list()]) {
        if (agent.mode === "primary" || agent.hidden) continue

        catalogByAgent.set(agent.id, {
          id: agent.id,
          name: agent.name,
          description: agent.description ?? "",
          builtin: isBuiltinSubagent(agent.id),
          readOnly: isReadOnlySubagentPermissions(agent.permissions),
          system: agent.system,
          steps: agent.steps,
          permissions: agent.permissions.map((rule) => ({
            action: rule.action,
            resource: rule.resource,
            effect: rule.effect,
          })),
          configuredModel: formatModelRef(agent.model),
        })

        if (!isSubagentEnabledForProject(store, location.directory, agent.id)) {
          editor.remove(agent.id)
          continue
        }

        const override = resolveEffectiveSubagentModel(store, location.directory, agent.id)
        const parsed = parseModelRefString(override)

        if (!parsed) continue
        editor.update(agent.id, (item) => {
          item.model = parsed
        })
      }
    })

    const buildSnapshot = Effect.fn("SubagentConfigPlugin.buildSnapshot")(function* (input: {
      readonly directory?: string
      readonly sessionID?: string
    }) {
      const targetDir = normalizeProjectDirectory(input.directory ?? location.directory)
      const store = readSubagentModelStoreSync(global.config)
      const activeList = yield* agents.list()
      const activeByID = new Map(activeList.map((item) => [item.id, item]))

      const roles: Subagent.Role[] = [...catalogByAgent.values()]
        .toSorted((a, b) => {
          const aRank = BUILTIN_ORDER.get(a.id)
          const bRank = BUILTIN_ORDER.get(b.id)

          if (aRank !== undefined && bRank !== undefined) return aRank - bRank

          if (aRank !== undefined) return -1

          if (bRank !== undefined) return 1

          return a.id.localeCompare(b.id)
        })
        .map((entry) => {
          const enabled = isSubagentEnabledForProject(store, targetDir, entry.id)
          const projectModel = targetDir ? store.projects[targetDir]?.[entry.id] || undefined : undefined
          const target = resolveEffectiveSubagentTarget(store, targetDir, entry.id)
          const activeAgent = activeByID.get(Agent.ID.make(entry.id))
          const effectiveModel = target
            ? projectModel
            : (projectModel ?? formatModelRef(activeAgent?.model) ?? entry.configuredModel)

          return {
            id: entry.id,
            name: entry.name,
            description: entry.description,
            builtin: entry.builtin,
            enabled,
            readOnly: entry.readOnly,
            ...(entry.system ? { system: entry.system } : {}),
            ...(entry.steps !== undefined ? { steps: entry.steps } : {}),
            permissions: entry.permissions,
            ...(projectModel ? { projectModel } : {}),
            ...(entry.configuredModel ? { configuredModel: entry.configuredModel } : {}),
            ...(effectiveModel ? { effectiveModel } : {}),
            ...(target ? { target } : {}),
          }
        })

      const runs: Subagent.Run[] = []

      if (input.sessionID) {
        const parentID = SessionSchema.ID.make(input.sessionID)
        const children = yield* sessions
          .list({ parentID, limit: 50 })
          .pipe(Effect.map((result) => result.data), Effect.orElseSucceed(() => [] as SessionSchema.Info[]))

        for (const child of children) {
          const job = yield* jobs.get(child.id)
          const model = formatModelRef(child.model)

          runs.push({
            sessionID: child.id,
            parentSessionID: child.parentID ?? parentID,
            title: child.title ?? child.id,
            agent: child.agent ?? "general",
            ...(model ? { model } : {}),
            status: mapJobStatus(job?.status),
            createdAt: DateTime.toEpochMillis(child.time.created),
            updatedAt: DateTime.toEpochMillis(child.time.updated),
          })
        }

        for (const remoteRun of SubagentRemote.listRunsForParent(parentID)) {
          runs.push({
            sessionID: remoteRun.sessionID,
            parentSessionID: remoteRun.parentSessionID,
            title: remoteRun.title,
            agent: remoteRun.agent,
            ...(remoteRun.model ? { model: remoteRun.model } : {}),
            serverKey: remoteRun.serverKey,
            serverName: remoteRun.serverName,
            ...(remoteRun.directory ? { directory: remoteRun.directory } : {}),
            status: remoteRun.status,
            createdAt: remoteRun.createdAt,
            updatedAt: remoteRun.updatedAt,
          })
        }

        runs.sort((a, b) => b.updatedAt - a.updatedAt)
      }

      return {
        directory: targetDir,
        roles,
        runs,
      } satisfies Subagent.Snapshot
    })

    let emitChanged: (event: Subagent.ChangedEvent) => Effect.Effect<void> = () => Effect.void
    let lastRolesDigest = ""

    const publishSnapshot = (snapshot: Subagent.Snapshot) => {
      lastRolesDigest = JSON.stringify(snapshot.roles)

      return emitChanged({ directory: snapshot.directory, snapshot })
    }

    const rpc: RpcRegistration<typeof Subagent.Definition> = yield* ctx.rpc
      .register(Subagent.Definition, {
        snapshot: (input) =>
          buildSnapshot(input).pipe(
            Effect.tap((snapshot) =>
              Effect.sync(() => {
                if (normalizeProjectDirectory(snapshot.directory) === normalizeProjectDirectory(location.directory)) {
                  lastRolesDigest = JSON.stringify(snapshot.roles)
                }
              }),
            ),
          ),
        setModel: (input) =>
          Effect.gen(function* () {
            const targetDir = input.scope === "project" ? (input.directory ?? location.directory) : undefined
            const current = readSubagentModelStoreSync(global.config)
            const next = updateSubagentModelStore(current, {
              ...input,
              ...(targetDir ? { directory: targetDir } : {}),
            })
            writeSubagentModelStoreSync(global.config, next)
            yield* ctx.agent.reload()
            const snapshot = yield* buildSnapshot({ directory: input.directory ?? location.directory })
            yield* publishSnapshot(snapshot)

            return snapshot
          }),
        setEnabled: (input) =>
          Effect.gen(function* () {
            const targetDir = input.directory ?? location.directory
            const current = readSubagentModelStoreSync(global.config)
            let removedProjectFile = false

            // When removing a project-local custom subagent (.opencode/agents/<id>.md), delete its file cleanly
            // instead of permanently blacklisting its ID in projectDisabledCustom so recreating it later works.
            if (!input.enabled && !isBuiltinSubagent(input.agentID) && targetDir) {
              const agentsDir = path.resolve(targetDir, ".opencode", "agents")
              const candidate = path.resolve(agentsDir, `${input.agentID.trim()}.md`)
              const rel = path.relative(agentsDir, candidate)

              if (rel && !rel.startsWith("..") && !path.isAbsolute(rel) && fs.existsSync(candidate)) {
                const deleted = Option.liftThrowable(() => {
                  fs.unlinkSync(candidate)

                  return true
                })()

                if (Option.isSome(deleted)) {
                  removedProjectFile = true
                }
              }
            }

            const next = removedProjectFile
              ? updateSubagentEnabledStore(current, {
                  ...input,
                  enabled: true,
                  directory: targetDir,
                })
              : updateSubagentEnabledStore(current, {
                  ...input,
                  directory: targetDir,
                })

            writeSubagentModelStoreSync(global.config, next)
            yield* ctx.agent.reload()
            const snapshot = yield* buildSnapshot({ directory: targetDir })
            yield* publishSnapshot(snapshot)

            return snapshot
          }),
        setTarget: (input) =>
          Effect.gen(function* () {
            const targetDir = input.directory ?? location.directory
            const current = readSubagentModelStoreSync(global.config)
            const next = updateSubagentTargetStore(current, {
              ...input,
              directory: targetDir,
            })
            writeSubagentModelStoreSync(global.config, next)
            yield* ctx.agent.reload()
            const snapshot = yield* buildSnapshot({ directory: targetDir })
            yield* publishSnapshot(snapshot)

            return snapshot
          }),
      })
      .pipe(Effect.orDie)

    emitChanged = (event) =>
      rpc.events
        .emit("changed", event)
        .pipe(Effect.catchCause((cause) => Effect.logWarning("failed to publish subagent change", { cause })))

    const runtimeContext = yield* Effect.context<never>()
    const unsubscribeRemoteRuns = SubagentRemote.subscribe((record) => {
      if (normalizeProjectDirectory(record.parentDirectory) !== normalizeProjectDirectory(location.directory)) return
      void Effect.runPromiseWith(runtimeContext)(
        buildSnapshot({ directory: location.directory, sessionID: record.parentSessionID }).pipe(
          Effect.flatMap((snapshot) => publishSnapshot(snapshot)),
        ),
      ).catch(() => undefined)
    })
    yield* Effect.addFinalizer(() => Effect.sync(() => unsubscribeRemoteRuns()))

    yield* ctx.event
      .subscribe({ types: ["agent.updated"] })
      .pipe(
        Stream.runForEach(() =>
          Effect.gen(function* () {
            const snapshot = yield* buildSnapshot({ directory: location.directory })
            const digest = JSON.stringify(snapshot.roles)

            if (digest === lastRolesDigest) return
            yield* publishSnapshot(snapshot)
          }),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
  }),
})
