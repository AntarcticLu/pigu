import { createMemo, For, Show } from "solid-js"
import type { Workspace, WorkspaceProps } from "@opencode/plugin/gui"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { useLanguage } from "@/runtime/i18n/language"
import { usePluginAttachment } from "@/runtime/plugin/host-apis"
import { Contribution } from "@/runtime/plugin/render"
import {
  resolveWorkspaceItem,
  resolveWorkspaceText,
  resolveWorkspaceTitle,
  workspaceRouteId,
} from "@/runtime/plugin/workspace-host"
import { useLayout } from "@/shell/state/layout"

/**
 * Flat top-left primary navigation rows rendered directly beneath the compact top chrome bar:
 * "对话 / Chats" first, followed by any plugin-registered `Workspace` entries when present.
 */
export function SidebarAppSwitcher(props?: { onSelect?: () => void }) {
  const language = useLanguage()
  const layout = useLayout()
  const attachment = usePluginAttachment()

  const workspaces = () => attachment.workspace.items()
  const activeRoute = () => layout.route()

  const activeWorkspaceId = () => {
    const route = activeRoute()

    return route.type === "workspace" ? route.workspaceId : undefined
  }

  const onChat = () => activeRoute().type !== "workspace" && activeRoute().type !== "settings"

  return (
    <>
      <button
        type="button"
        data-titlebar-tab-action
        data-action="app-switcher-chat"
        data-state={onChat() ? "pressed" : undefined}
        aria-pressed={onChat()}
        class="group flex h-8 w-full shrink-0 items-center gap-2.5 rounded-[8px] px-2.5 text-[13px] font-medium leading-4 text-v2-text-text-faint hover:text-v2-text-text-base data-[state=pressed]:text-v2-text-text-base"
        onClick={() => {
          attachment.workspace.openChat()
          props?.onSelect?.()
        }}
      >
        <Icon name="speech-bubble" class="shrink-0" />
        <span class="min-w-0 truncate">{language.tr("对话", "Chats")}</span>
      </button>
      <For each={workspaces()}>
        {(entry) => {
          const routeId = () => workspaceRouteId(entry.plugin, entry.value.id)
          const active = () => activeWorkspaceId() === routeId()
          const title = () =>
            resolveWorkspaceTitle(entry.value.title, attachment.workspace.title(entry.plugin, entry.value.id))
          const description = () => resolveWorkspaceText(entry.value.description)
          const liveBadge = () => attachment.workspace.badge(entry.plugin) ?? entry.value.badge
          const numericBadge = () => {
            const val = liveBadge()

            return typeof val === "number" && val > 0 ? val : undefined
          }

          return (
            <Tooltip value={description() ?? title()} placement="right">
              <button
                type="button"
                data-titlebar-tab-action
                data-action={`app-switcher-workspace-${routeId()}`}
                data-state={active() ? "pressed" : undefined}
                aria-pressed={active()}
                class="group flex h-8 w-full shrink-0 items-center gap-2.5 rounded-[8px] px-2.5 text-[13px] font-medium leading-4 text-v2-text-text-faint hover:text-v2-text-text-base data-[state=pressed]:text-v2-text-text-base"
                onClick={() => {
                  attachment.workspace.open(routeId())
                  props?.onSelect?.()
                }}
              >
                <Icon name={entry.value.icon ?? "workspace"} class="shrink-0" />
                <span class="min-w-0 flex-1 truncate text-left">{title()}</span>
                <Show when={liveBadge() !== undefined}>
                  {(() => {
                    const num = numericBadge()
                    if (num !== undefined) {
                      return (
                        <span class="shrink-0 rounded-full bg-red-500 px-1.5 py-0.5 text-[10px] font-semibold leading-none text-white tabular-nums">
                          {num > 99 ? "99+" : String(num)}
                        </span>
                      )
                    }
                    const text = String(liveBadge() ?? "")
                    if (text.includes("\n")) {
                      const [top, bottom] = text.split("\n", 2)
                      return (
                        <span class="flex shrink-0 flex-col items-end justify-center font-mono text-[9.5px] font-medium leading-[10.5px] text-v2-text-text-muted tabular-nums">
                          <span>{top}</span>
                          <span>{bottom}</span>
                        </span>
                      )
                    }
                    return (
                      <span class="shrink-0 rounded-full bg-v2-background-bg-layer-02 px-1.5 py-0.5 text-[10px] leading-none text-v2-text-text-muted">
                        {text}
                      </span>
                    )
                  })()}
                </Show>
              </button>
            </Tooltip>
          )
        }}
      </For>
    </>
  )
}

/**
 * Returns the active Workspace plugin's custom left-sidebar directory view when routed to `/workspace/:id/*`
 * and the plugin supplies `renderSidebar`; otherwise returns undefined so the default Chats/Projects list renders.
 */
export function useActiveWorkspaceSidebar() {
  const layout = useLayout()
  const attachment = usePluginAttachment()

  return createMemo(() => {
    const route = layout.route()

    if (route.type !== "workspace") return undefined
    const match = resolveWorkspaceItem(attachment.workspace.items(), route.workspaceId)

    if (!match?.item.value.renderSidebar) return undefined

    return {
      plugin: match.item.plugin,
      routeId: match.routeId,
      title: resolveWorkspaceTitle(
        match.item.value.title,
        attachment.workspace.title(match.item.plugin, match.item.value.id),
      ),
      renderSidebar: match.item.value.renderSidebar,
      subpath: route.subpath,
    }
  })
}

export function WorkspaceSidebarView(props: {
  plugin: string
  routeId: string
  subpath: string
  renderSidebar: NonNullable<Workspace["renderSidebar"]>
  onNavigate?: () => void
}) {
  const attachment = usePluginAttachment()

  const workspaceProps: WorkspaceProps = {
    get subpath() {
      return props.subpath
    },
    get actor() {
      return attachment.actor.current()
    },
    get context() {
      return attachment.workspace.context()
    },
    navigate(nextSubpath: string) {
      attachment.workspace.open(props.routeId, nextSubpath)
      props.onNavigate?.()
    },
  }

  return (
    <div data-slot="workspace-sidebar-view" class="flex min-h-0 flex-1 flex-col overflow-y-auto">
      <Contribution plugin={props.plugin}>{() => props.renderSidebar(workspaceProps)}</Contribution>
    </div>
  )
}
