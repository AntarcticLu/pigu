import { Option, Schema } from "effect"
import { createSignal } from "solid-js"
import type {
  ActiveWorkspace,
  CurrentActor,
  Workspace,
  WorkspaceContextItem,
  WorkspaceSendOptions,
} from "@opencode/plugin/gui"
import type { Item } from "./host"

export type PublishedWorkspaceContext = {
  readonly plugin: string
  readonly item: WorkspaceContextItem
}

export const DEFAULT_LOCAL_ACTOR: CurrentActor = {
  id: "local",
  displayName: "Local User",
  providerId: "local",
  providerName: "Local Space",
  workspaceId: "local",
  workspaceName: "Local Space (Offline)",
  roles: ["owner"],
  authenticated: false,
  mode: "local",
}

/**
 * Computes the route segment for a registered `Workspace` contribution.
 * `"main"`, `"default"`, or the plugin's own id map cleanly to `/workspace/<plugin>`;
 * secondary workspaces under the same plugin map to `/workspace/<plugin>:<id>`.
 */
export function workspaceRouteId(plugin: string, id: string): string {
  const clean = id.trim()

  if (!clean || clean === plugin || clean === "main" || clean === "default") return plugin

  return `${plugin}:${clean}`
}

/** Builds the internal router URL for a workspace id and optional subpath. */
export function workspaceUrl(id: string, subpath?: string): string {
  const encodedId = encodeURIComponent(id)
  const clean = (subpath ?? "")
    .split("/")
    .map((part) => part.trim())
    .filter(Boolean)
    .map(encodeURIComponent)
    .join("/")

  return clean ? `/workspace/${encodedId}/${clean}` : `/workspace/${encodedId}`
}

/** Parses `pigu://workspace/<id>/<subpath>` deep links used in chat messages and inline cards. */
export function parseWorkspaceDeepLink(href: string): { readonly id: string; readonly subpath: string } | undefined {
  const prefix = "pigu://workspace/"

  if (!href.startsWith(prefix)) return undefined

  const rest = href.slice(prefix.length)
  const parts = rest.split("/").filter(Boolean)

  if (parts.length === 0) return undefined

  return {
    id: decodeURIComponent(parts[0]),
    subpath: parts.slice(1).map(decodeURIComponent).join("/"),
  }
}

/** Finds a registered `Workspace` item matching a route id or plugin id. */
export function resolveWorkspaceItem(
  items: readonly Item<Workspace>[],
  targetId: string,
): { readonly routeId: string; readonly item: Item<Workspace> } | undefined {
  const exact = items.find((entry) => workspaceRouteId(entry.plugin, entry.value.id) === targetId)

  if (exact) return { routeId: workspaceRouteId(exact.plugin, exact.value.id), item: exact }

  const byPlugin = items.find((entry) => entry.plugin === targetId)

  if (byPlugin) return { routeId: workspaceRouteId(byPlugin.plugin, byPlugin.value.id), item: byPlugin }

  return undefined
}

/** Formats attached Workspace context chips into a clean structured block for AI prompts. */
export function formatWorkspacePromptContext(items: readonly WorkspaceContextItem[]): string {
  if (items.length === 0) return ""

  const lines = items.map((item) => {
    const header = [item.kind ? `[${item.kind}]` : undefined, item.label, item.detail ? `(${item.detail})` : undefined]
      .filter(Boolean)
      .join(" ")
    const location = item.workspaceId
      ? `workspace=${item.workspaceId}${item.subpath ? `/${item.subpath}` : ""}`
      : undefined
    const body = item.promptContext.trim()

    return [location ? `- ${header} · ${location}` : `- ${header}`, body ? `  ${body}` : undefined]
      .filter(Boolean)
      .join("\n")
  })

  return `<workspace_context>\n${lines.join("\n")}\n</workspace_context>`
}

export type WorkspaceSendHandler = (prompt: string, options?: WorkspaceSendOptions) => Promise<void>

export type WorkspaceBadgeValue = number | string

/** Resolves a static or reactive workspace label, preferring any runtime `setTitle` override. */
export function resolveWorkspaceTitle(title: Workspace["title"], override?: string): string {
  if (override !== undefined) return override

  return typeof title === "function" ? title() : title
}

/** Resolves an optional static or reactive text field on a workspace contribution. */
export function resolveWorkspaceText(value: string | (() => string) | undefined): string | undefined {
  return typeof value === "function" ? value() : value
}

/** Shared reactive bridge connecting plugin `ctx.workspace` / `ctx.actor` APIs with shell UI. */
export function createWorkspaceHostState() {
  const [entries, setEntries] = createSignal<readonly PublishedWorkspaceContext[]>([])
  const [badges, setBadges] = createSignal<Readonly<Record<string, WorkspaceBadgeValue>>>({})
  const [titles, setTitles] = createSignal<Readonly<Record<string, string>>>({})
  const [companionOpen, setCompanionOpen] = createSignal(false)
  const [activeSessionId, setActiveSessionId] = createSignal<string | undefined>(undefined)
  const [localActor, setLocalActor] = createSignal<CurrentActor>(DEFAULT_LOCAL_ACTOR)
  const [selectedProviderId, setSelectedProviderId] = createSignal<string>("local")
  const [sendHandler, setSendHandler] = createSignal<WorkspaceSendHandler | undefined>(undefined)

  const setPluginContext = (
    plugin: string,
    input: WorkspaceContextItem | readonly WorkspaceContextItem[] | null,
  ) => {
    const list = input === null ? [] : Array.isArray(input) ? input : [input]
    const normalized = list.map((item) => ({
      plugin,
      item: {
        ...item,
        workspaceId: item.workspaceId ?? plugin,
      },
    }))

    setEntries((previous) => [...previous.filter((entry) => entry.plugin !== plugin), ...normalized])
  }

  const removeContext = (id: string, plugin?: string) => {
    setEntries((previous) =>
      previous.filter((entry) => !(entry.item.id === id && (plugin === undefined || entry.plugin === plugin))),
    )
  }

  const clearPluginContext = (plugin: string) => {
    setEntries((previous) => previous.filter((entry) => entry.plugin !== plugin))
  }

  const setPluginBadge = (plugin: string, badge: number | string | null) => {
    const clear =
      badge === null ||
      (typeof badge === "number" && (!Number.isFinite(badge) || Math.trunc(badge) <= 0)) ||
      (typeof badge === "string" && badge.trim().length === 0)

    setBadges((previous) => {
      if (clear) {
        if (!(plugin in previous)) return previous
        const next = { ...previous }
        delete next[plugin]

        return next
      }

      const normalized: WorkspaceBadgeValue = typeof badge === "number" ? Math.trunc(badge) : badge.trim()

      return { ...previous, [plugin]: normalized }
    })
  }

  const clearPluginBadge = (plugin: string) => setPluginBadge(plugin, null)

  const badgeFor = (plugin: string) => badges()[plugin]

  const setPluginTitle = (plugin: string, title: string | null, workspaceId?: string) => {
    const key = workspaceId ? workspaceRouteId(plugin, workspaceId) : plugin
    const cleaned = title === null ? "" : title.trim()

    setTitles((previous) => {
      if (!cleaned) {
        if (!(key in previous)) return previous
        const next = { ...previous }
        delete next[key]

        return next
      }

      if (previous[key] === cleaned) return previous

      return { ...previous, [key]: cleaned }
    })
  }

  const clearPluginTitles = (plugin: string) => {
    const prefix = `${plugin}:`
    setTitles((previous) => {
      const next: Record<string, string> = {}
      let changed = false

      for (const [key, value] of Object.entries(previous)) {
        if (key === plugin || key.startsWith(prefix)) {
          changed = true
          continue
        }
        next[key] = value
      }

      return changed ? next : previous
    })
  }

  const titleFor = (plugin: string, workspaceId?: string) =>
    titles()[workspaceId ? workspaceRouteId(plugin, workspaceId) : plugin]

  const contextItems = () => entries().map((entry) => entry.item)

  const toggleCompanion = (open?: boolean) => {
    setCompanionOpen((current) => (open === undefined ? !current : open))
  }

  const registerSendHandler = (handler: WorkspaceSendHandler) => {
    setSendHandler(() => handler)

    return () => {
      setSendHandler((current) => (current === handler ? undefined : current))
    }
  }

  return {
    entries,
    badges,
    badgeFor,
    setPluginBadge,
    clearPluginBadge,
    titles,
    titleFor,
    setPluginTitle,
    clearPluginTitles,
    contextItems,
    setPluginContext,
    removeContext,
    clearPluginContext,
    companionOpen,
    toggleCompanion,
    activeSessionId,
    setActiveSessionId,
    localActor,
    setLocalActor,
    selectedProviderId,
    setSelectedProviderId,
    sendHandler,
    registerSendHandler,
  }
}

export type WorkspaceHostState = ReturnType<typeof createWorkspaceHostState>

const ActorResponseSchema = Schema.Struct({
  id: Schema.String,
  displayName: Schema.String,
  email: Schema.optional(Schema.String),
  avatarUrl: Schema.optional(Schema.String),
  providerId: Schema.optional(Schema.String),
  providerName: Schema.optional(Schema.String),
  workspaceId: Schema.optional(Schema.String),
  workspaceName: Schema.optional(Schema.String),
  roles: Schema.optional(Schema.Array(Schema.String)),
  authenticated: Schema.optional(Schema.Boolean),
  mode: Schema.optional(Schema.String),
})

const decodeActorResponse = Schema.decodeUnknownOption(ActorResponseSchema)

/** Reads a sanitized `CurrentActor` from a JSON response object. */
export function parseActorResponse(raw: unknown): CurrentActor | undefined {
  const decoded = Option.getOrUndefined(decodeActorResponse(raw))

  if (!decoded) return undefined

  return {
    id: decoded.id,
    displayName: decoded.displayName,
    email: decoded.email || undefined,
    avatarUrl: decoded.avatarUrl || undefined,
    providerId: decoded.providerId || "local",
    providerName: decoded.providerName || "Local Space",
    workspaceId: decoded.workspaceId || "local",
    workspaceName: decoded.workspaceName || "Local Space (Offline)",
    roles: decoded.roles && decoded.roles.length > 0 ? decoded.roles : ["owner"],
    authenticated: decoded.authenticated === true,
    mode: decoded.mode === "cloud" ? "cloud" : "local",
  }
}

/** Builds an `ActiveWorkspace` value from route parameters and registered items. */
export function activeWorkspaceInfo(
  items: readonly Item<Workspace>[],
  workspaceId: string,
  subpath: string,
): ActiveWorkspace | undefined {
  const matched = resolveWorkspaceItem(items, workspaceId)

  if (!matched) return undefined

  return {
    id: matched.routeId,
    plugin: matched.item.plugin,
    subpath,
  }
}
