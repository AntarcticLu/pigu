import { createEffect, createMemo, Match, onCleanup, Show, Switch, untrack } from "solid-js"
import { createStore, unwrap } from "solid-js/store"
import { Portal } from "solid-js/web"
import { useLocation, useNavigate } from "@solidjs/router"
import { useDialog } from "@opencode/ui/context/dialog"
import { IconButton } from "@opencode/ui/icon-button"
import { Icon } from "@opencode/ui/icon"
import { Keybind } from "@opencode/ui/keybind"
import { Tooltip } from "@opencode/ui/tooltip"

import { useLayout } from "@/shell/state/layout"
import { usePlatform } from "@/runtime/platform/platform"
import { useCommand } from "@/shell/commands/command"
import { useLanguage } from "@/runtime/i18n/language"
import { useSettings } from "@/settings/model"
import { WindowsAppMenu } from "./windows-menu"
import { applyPath, backPath, forwardPath, type HistoryLocation } from "./history"
import { TitlebarTabStrip } from "@/shell/titlebar/tab-strip"
import { macVerticalTrafficLights, SidebarToggle } from "@/shell/sidebar-toggle"
import { SidebarInbox } from "@/shell/titlebar/inbox"
import { SidebarOrganized } from "@/shell/titlebar/sidebar-organized"
import { makeEventListener } from "@solid-primitives/event-listener"
import { createMediaQuery } from "@solid-primitives/media"
import { readSessionTabsRemovedDetail, SESSION_TABS_REMOVED_EVENT } from "@/shell/titlebar/session-events"
import { useGlobal } from "@/runtime/server/runtime"
import { ServerConnection } from "@/runtime/server/registry"
import { tabKey, useTabs } from "@/shell/tabs/tabs"
import type { ComposerState } from "@/composer/persistence"
import "./titlebar.css"
import { MobileDrawer, MobileDrawerContent, MobileDrawerLabel, MobileDrawerTrigger } from "@/shell/mobile-drawer"
import { mobileHeaderPickerSlot, setMobileHeaderActionsSlot } from "@/shell/mobile-header-slot"
import { displayName } from "@opencode/ui/project-avatar"
import { sessionTabTitle } from "./tab-title"
import { SessionTabAvatarView } from "@/shell/layout/session-tab-avatar"
import { useSessionTabAvatarState } from "@/shell/layout/project-avatar-state"
import { ActivityRing } from "@opencode/ui/activity-ring"
import { RecentlyClosedTabsMenu } from "./recently-closed-tabs-menu"
import { useSettingsDialog } from "@/settings/command"
import { TitlebarItems, useTitlebarItems } from "@/runtime/plugin/titlebar-items"
import { createRouteTabSync } from "./route-sync"
import { SidebarAppSwitcher, useActiveWorkspaceSidebar, WorkspaceSidebarView } from "./app-switcher"

export const newTabCommand = { id: "tab.new", keybind: "mod+t,mod+n" }

/** Search projects: a draft searches in place; everywhere else it opens a new draft with the project picker open. */
export const projectSearchCommand = { id: "project.select", keybind: "mod+shift+o" }

export const goBackCommand = { id: "common.goBack", keybind: "mod+[" }

export const goForwardCommand = { id: "common.goForward", keybind: "mod+]" }

const titlebarHeight = 36

const macCompactTitlebarHeight = 44 // 8px top inset + 36px content row -> 26pt center Y matching traffic lights.

const windowsTitlebarHeight = 44 // Includes the content inset; matches the native Windows overlay.

const minTitlebarZoom = 0.25

const windowsControlsBaseWidth = 138 // 3 native Windows caption buttons at 46px each.

const macTrafficLightsBaseWidth = 74

const macTrafficLightsTopClearance = 28

// iOS blurs page content just below the status bar in Home Screen web apps, so with a top safe area the phone
// titlebar row stays 16px clear of it, as ChatGPT's phone header does. Without one, 8px matches the content gap below.
const mobileTopClearance = "max(8px, min(16px, env(safe-area-inset-top, 0px) * 1000))"

export function Titlebar(props: { verticalTabs?: { mount?: HTMLElement } }) {
  const platform = usePlatform()
  const command = useCommand()
  const language = useLanguage()
  const settings = useSettings()

  const openSettings = useSettingsDialog()
  const dialog = useDialog()
  const navigate = useNavigate()
  const location = useLocation()
  const mobile = createMediaQuery("(max-width: 767px)")
  const desktopCompact = createMemo(() => platform.platform === "desktop" && mobile())
  const bottom = createMemo(() => mobile() && settings.general.mobileTitlebarPosition() === "bottom")
  const mobileTop = createMemo(() => platform.platform === "web" && mobile() && !bottom())

  const mac = createMemo(() => platform.platform === "desktop" && platform.os === "macos")
  const windows = createMemo(() => platform.platform === "desktop" && platform.os === "windows")
  const linux = createMemo(() => platform.platform === "desktop" && platform.os === "linux")
  const macTrafficLights = createMemo(() => mac() && !platform.windowFullscreen?.())
  const macVerticalTabs = createMemo(() => mac() && !!props.verticalTabs)
  const zoom = () => platform.webviewZoom?.() ?? 1
  const titlebarZoom = () => (windows() ? Math.max(zoom(), minTitlebarZoom) : zoom())

  const minHeight = () => {
    if (mac()) return `${(!bottom() ? macCompactTitlebarHeight : titlebarHeight) / zoom()}px`

    if (windows()) return `env(titlebar-area-height, ${windowsTitlebarHeight / Math.min(titlebarZoom(), 1)}px)`

    return undefined
  }

  const windowsControlsWidth = () => `${windowsControlsBaseWidth / Math.max(titlebarZoom(), 1)}px`

  let titlebarRow!: HTMLDivElement

  // Native buttons stay 14pt tall while the renderer scales. The tabs center in the row's padded content box.
  createEffect(() => {
    if (!mac()) return

    const scale = zoom()

    if (macVerticalTabs()) {
      void platform.setTrafficLightsPosition?.(macVerticalTrafficLights(scale))

      return
    }

    // The native buttons stay at the window's top edge when a narrow window moves the titlebar row to the bottom.
    if (bottom()) {
      void platform.setTrafficLightsPosition?.({ x: 14, y: 14 })

      return
    }

    const frame = requestAnimationFrame(() => {
      const bounds = titlebarRow.getBoundingClientRect()

      const style = getComputedStyle(titlebarRow)

      void platform.setTrafficLightsPosition?.({
        x: 14,
        y:
          (bounds.top + (bounds.height + parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)) / 2) * scale -
          7,
      })
    })

    onCleanup(() => cancelAnimationFrame(frame))
  })

  const [history, setHistory] = createStore<{
    stack: HistoryLocation[]
    index: number
    action: "back" | "forward" | undefined
  }>({
    stack: [],
    index: 0,
    action: undefined,
  })

  const path = () => `${location.pathname}${location.search}${location.hash}`

  createEffect(() => {
    const current = { url: path(), state: location.state }

    untrack(() => {
      const next = applyPath(history, current)

      if (next === history) return
      setHistory(next)
    })
  })

  const titlebarItems = useTitlebarItems()
  const hideVerticalTitlebar = createMemo(() => !!props.verticalTabs && !windows())

  const back = () => {
    const next = backPath(history)

    if (!next) return
    setHistory(next.state)
    navigate(next.to.url, { state: unwrap(next.to.state) })
  }

  const forward = () => {
    const next = forwardPath(history)

    if (!next) return
    setHistory(next.state)
    navigate(next.to.url, { state: unwrap(next.to.state) })
  }

  command.register(() => [
    {
      ...goBackCommand,
      title: language.t("common.goBack"),
      category: language.t("command.category.view"),
      onSelect: back,
    },
    {
      ...goForwardCommand,
      title: language.t("common.goForward"),
      category: language.t("command.category.view"),
      onSelect: forward,
    },
  ])

  return (
    <header
      data-slot="titlebar-v2"
      hidden={hideVerticalTitlebar()}
      classList={{
        "shrink-0 relative flex flex-row bg-v2-background-bg-deep overflow-visible": true,
        "h-11": mac() && !bottom(),
        "h-9": !mac() || bottom(),
        "order-last": bottom(),
      }}
      style={{
        height:
          platform.platform === "web"
            ? bottom()
              ? "calc(28px + max(8px, var(--shell-safe-area-bottom, var(--safe-area-inset-bottom, env(safe-area-inset-bottom, 0px)))))"
              : mobileTop()
                ? `calc(28px + ${mobileTopClearance} + env(safe-area-inset-top, 0px))`
                : "calc(28px + max(8px, env(safe-area-inset-top, 0px)))"
            : undefined,
        "padding-top": bottom()
          ? "0px"
          : mobileTop()
            ? `calc(${mobileTopClearance} + env(safe-area-inset-top, 0px))`
            : "env(safe-area-inset-top, 0px)",
        // A docked composer touch bar below takes over the safe area.
        "padding-bottom": bottom()
          ? "var(--shell-safe-area-bottom, var(--safe-area-inset-bottom, env(safe-area-inset-bottom, 0px)))"
          : "0px",
        "min-height": minHeight(),
        // Keep native macOS traffic lights clear even when the desktop window is narrow.
        "padding-left": macTrafficLights() ? `${macTrafficLightsBaseWidth / zoom()}px` : 0,
        width: windows() ? `env(titlebar-area-width, calc(100vw - ${windowsControlsWidth()}))` : undefined,
        "max-width": windows() ? `env(titlebar-area-width, calc(100vw - ${windowsControlsWidth()}))` : undefined,
        // Native Windows caption controls remain on the physical right in both writing directions.
        "margin-right": windows() ? "auto" : undefined,
      }}
      data-tauri-drag-region
    >
      <Switch>
        <Match when>
          {(_) => {
            const layout = useLayout()
            const global = useGlobal()

            const tabs = useTabs()
            const tabsStore = tabs.store

            createEffect(() => {
              if (
                settings.appearance.tabLayout() === "vertical" &&
                settings.general.sidebarOrganize() === "projects" &&
                !mobile()
              )
                return

              if (tabs.preview()) tabs.keepPreview()
            })
            const tabsStoreActions = tabs

            const routeSync = createRouteTabSync()
            const preparing = routeSync.preparing
            const session = routeSync.session
            const currentTab = routeSync.currentTab
            const activeWorkspaceSidebar = useActiveWorkspaceSidebar()

            makeEventListener(window, SESSION_TABS_REMOVED_EVENT, (event) => {
              const detail = readSessionTabsRemovedDetail(event)

              if (!detail) return
              tabsStoreActions.removeSessions(detail)
            })

            /** Opens a new session draft for the current context. Returns false when there is nothing to open it in. */
            const openNewTab = () => {
              const route = layout.route()

              switch (route.type) {
                case "session": {
                  const pending = tabs.pendingSession(route.server, route.sessionId)

                  if (pending) {
                    const model = tabs.stateValue<ComposerState>(pending.draft, "prompt")?.model.current()
                    void tabs.newDraft({ server: route.server, directory: pending.draft.directory }, "", model)

                    return true
                  }

                  const activeSession = session()

                  if (!activeSession) return false

                  const sessionTab = {
                    type: "session" as const,
                    server: route.server,
                    sessionId: activeSession.id,
                  }

                  const model = tabs.stateValue<ComposerState>(sessionTab, "prompt")?.model.current()
                  void tabs.newDraft(
                    { server: sessionTab.server, directory: activeSession.location.directory },
                    "",
                    model,
                  )

                  return true
                }

                case "draft": {
                  const activeTab = currentTab()

                  if (activeTab?.type !== "draft") return false

                  const model = tabs.stateValue<ComposerState>(activeTab, "prompt")?.model.current()
                  void tabs.newDraft({ server: activeTab.server, directory: activeTab.directory }, "", model)

                  return true
                }

                case "settings":
                case "connect":
                case "components":
                case "workspace":
                case "home": {
                  const selection = layout.home.selection()

                  const conn =
                    global.servers.list().find((item) => ServerConnection.key(item) === selection.server) ??
                    global.servers.list()[0]

                  const projects = conn ? global.serverCtx(ServerConnection.key(conn))?.projects : undefined

                  const project =
                    projects?.list().find((item) => item.worktree === selection.directory) ??
                    projects?.last() ??
                    projects?.list()[0]

                  if (conn && project) {
                    void tabs.newDraft({ server: ServerConnection.key(conn), directory: project.worktree }, "")

                    return true
                  }

                  return false
                }
              }
            }

            const returnFromSettings = () => {
              const next = backPath(history)

              if (next && next.to.url !== "/") {
                setHistory(next.state)
                navigate(next.to.url, { state: unwrap(next.to.state) })

                return
              }

              const target = currentTab() ?? tabsStore.at(-1)

              if (target) {
                tabs.select(target)

                return
              }

              openNewTab()
            }

            const toggleHome = () => {
              if (layout.route().type === "settings") {
                returnFromSettings()

                return
              }

              openSettings()
            }

            const verticalTabStrip = (highlightActive?: () => boolean, onNavigate?: () => void) => (
              <TitlebarTabStrip
                orientation="vertical"
                highlightActive={highlightActive?.()}
                tabs={tabsStore}
                currentTab={currentTab()}
                onNavigate={(tab, el) => {
                  onNavigate?.()
                  tabs.select(tab)
                  el?.scrollIntoView({ behavior: "instant", block: "nearest" })
                }}
                onClose={(tab) => {
                  const index = tabsStore.findIndex((item) => tabKey(item) === tabKey(tab))

                  if (index !== -1) tabsStoreActions.closeTab(index)
                }}
                onCloseTabs={(items, keep) => tabsStoreActions.closeTabs(items.map(tabKey), keep)}
                onReorder={(keys) => tabsStoreActions.reorder(keys)}
              />
            )

            const homeButton = (compact = false) => (
              <Tooltip
                placement="bottom"
                value={
                  <>
                    {language.t("sidebar.settings")}
                    <Keybind keys={command.keybindParts("settings.open")} variant="neutral" />
                  </>
                }
                class={compact ? "shrink-0 [app-region:no-drag]" : "shrink-0"}
              >
                <IconButton
                  type="button"
                  data-action={compact ? "vertical-tabs-home" : undefined}
                  variant="ghost-muted"
                  size="large"
                  class={compact ? "shrink-0" : "!w-9 shrink-0"}
                  icon={<Icon name="settings-gear" />}
                  state={layout.route().type === "settings" ? "pressed" : undefined}
                  onClick={toggleHome}
                  aria-label={language.t("sidebar.settings")}
                  aria-pressed={layout.route().type === "settings"}
                />
              </Tooltip>
            )

            const searchButton = (compact = false) => (
              <Tooltip
                placement="bottom"
                value={
                  <>
                    {language.t("command.session.search")}
                    <Keybind keys={command.keybindParts("sessions.search")} variant="neutral" />
                  </>
                }
                class={compact ? "shrink-0 [app-region:no-drag]" : "shrink-0"}
              >
                <IconButton
                  type="button"
                  data-action={compact ? "vertical-tabs-search" : undefined}
                  variant="ghost-muted"
                  size="large"
                  class={compact ? "shrink-0" : "!w-9 shrink-0"}
                  icon={<Icon name="magnifying-glass" />}
                  onClick={() => command.trigger("sessions.search")}
                  aria-label={language.t("command.session.search")}
                />
              </Tooltip>
            )

            command.register("titlebar-home", () => [
              {
                id: "home.toggle",
                title: language.t("home.title"),
                category: language.t("command.category.view"),
                keybind: windows() ? "alt+home" : "mod+b",
                hidden: true,
                onSelect: () => {
                  if (layout.route().type !== "home") layout.home.searchFocus.request()
                  toggleHome()
                },
              },
              {
                id: "sessions.search",
                title: language.t("command.session.search"),
                category: language.t("command.category.session"),
                keybind: "mod+shift+f",
                onSelect: async () => {
                  const { DialogSessionSearch } = await import("@/shell/commands/session-search")
                  void dialog.show(() => <DialogSessionSearch />)
                },
              },
            ])

            command.register("tabs", () => {
              const current = currentTab()

              return [
                {
                  ...newTabCommand,
                  category: "tab",
                  title: language.t("command.session.new"),
                  hidden: true,
                  onSelect: openNewTab,
                },
                current && {
                  id: "tab.close",
                  category: "tab",
                  title: language.t("command.tab.close"),
                  keybind: "mod+w",
                  hidden: true,
                  onSelect: () => {
                    if (current === tabs.preview()) {
                      tabs.closePreview()

                      return
                    }

                    tabsStoreActions.closeTab(tabsStore.findIndex((tab) => current === tab))
                  },
                },
                {
                  id: "tab.reopenClosed",
                  category: language.t("command.category.file"),
                  title: language.t("command.tab.reopenClosed"),
                  keybind: "mod+shift+t",
                  onSelect: () => tabsStoreActions.reopenClosedTab(),
                },
              ].filter((v) => v !== undefined)
            })

            // A draft registers this command under the same key and shadows it while mounted, searching projects in place.
            // Sharing the key, not checking the route, keeps exactly one owner while the router commits a transition.
            command.register(projectSearchCommand.id, () => [
              {
                ...projectSearchCommand,
                title: language.t("session.new.project.search"),
                category: language.t("command.category.project"),
                onSelect: () => {
                  layout.draft.projectSearch.request()

                  if (!openNewTab()) layout.draft.projectSearch.take()
                },
              },
            ])

            const [mobileTabs, setMobileTabs] = createStore({ open: false, settings: false })

            // The current tab's project avatar stays put; while it works, its activity ring shows beside the tab count.
            const currentStatus = useSessionTabAvatarState(
              () => currentTab()?.server,
              () => session()?.id ?? "",
              () => true,
            )

            const currentDirectory = createMemo(() => {
              const tab = currentTab()

              if (!tab) return

              if (tab.type === "draft") return tab.directory

              return session()?.location.directory
            })

            const currentProject = createMemo(() => {
              const tab = currentTab()

              if (!tab) return
              const ctx = global.serverCtx(tab.server)
              const value = session()

              if (value) return ctx?.projects.forSession(value)
              const dir = currentDirectory()

              if (!dir) return

              return ctx?.projects.list().find((item) => item.worktree === dir)
            })

            const currentProjectLabel = createMemo(() => {
              if (activeWorkspaceSidebar()) return
              const project = currentProject()

              if (project) return displayName(project)
              const dir = currentDirectory()

              if (dir) return displayName({ worktree: dir })
            })

            const mobilePickerPortaled = createMemo(() => (mobile() ? mobileHeaderPickerSlot() : undefined))

            const currentTitle = () => {
              const workspace = activeWorkspaceSidebar()

              if (workspace) return workspace.title
              const tab = currentTab()

              if (!tab) return language.t("home.title")

              if (tab.type === "draft") return language.t("session.tab.session")
              const value = session()

              return sessionTabTitle(
                value ? value.title : tabs.info[tabKey(tab)]?.title,
                language.t("session.tab.session"),
              )
            }

            createEffect(() => {
              path()
              mobile()
              setMobileTabs("open", false)
            })

            const mobileTabsTrigger = (inSessionBar: boolean) => (
              <MobileDrawerTrigger
                data-slot="mobile-tabs-trigger"
                class="flex h-7 min-w-0 items-center gap-1.5 rounded-[6px] px-2 text-[13px] leading-4 text-v2-text-text-base hover:bg-v2-background-bg-layer-02 focus-visible:outline-none [app-region:no-drag]"
                classList={{
                  "max-w-full shrink": inSessionBar,
                  "flex-1": !inSessionBar && !desktopCompact(),
                  "max-w-[calc(100%-88px)] shrink": !inSessionBar && desktopCompact(),
                }}
                aria-label={language.t("titlebar.tabs")}
              >
                <Show when={currentTab()} fallback={<Icon name="grid-plus" class="shrink-0" />}>
                  {(tab) => (
                    <span
                      data-slot="project-avatar-slot"
                      class="flex size-4 shrink-0 items-center justify-center"
                    >
                      <Show
                        when={currentDirectory()}
                        fallback={
                          tab().type === "draft" ? (
                            <Icon name="edit" />
                          ) : (
                            <span
                              class="block size-4 rounded-[3px] border border-v2-border-border-muted"
                              aria-hidden="true"
                            />
                          )
                        }
                      >
                        {(directory) => (
                          <SessionTabAvatarView
                            project={currentProject()}
                            directory={directory()}
                            unread={currentStatus.unread() && !currentStatus.loading()}
                          />
                        )}
                      </Show>
                    </span>
                  )}
                </Show>
                <Show when={currentProjectLabel()}>
                  {(projectName) => (
                    <>
                      <span
                        data-slot="mobile-tab-project"
                        dir="auto"
                        class="max-w-[40%] shrink-0 truncate text-v2-text-text-muted"
                      >
                        {projectName()}
                      </span>
                      <span aria-hidden="true" class="shrink-0 text-v2-text-text-faint">
                        /
                      </span>
                    </>
                  )}
                </Show>
                <span
                  data-slot="mobile-tab-title"
                  dir="auto"
                  class="min-w-0 truncate text-start"
                  classList={{ "flex-1": !inSessionBar && !desktopCompact() }}
                >
                  {currentTitle()}
                </span>
                <Show when={preparing() || currentStatus.loading()}>
                  <ActivityRing />
                </Show>
                <Icon name="chevron-down" size="small" class="shrink-0 text-v2-icon-icon-muted" />
              </MobileDrawerTrigger>
            )

            return (
              <div
                ref={titlebarRow}
                class="h-full flex-1 overflow-hidden flex flex-row items-center gap-1.5 px-2 md:pe-3"
                classList={{
                  "pt-[max(0px,calc(8px-env(safe-area-inset-top,0px)))]": !bottom() && !windows() && !mobileTop(),
                  "pb-[max(0px,calc(8px-var(--shell-safe-area-bottom,var(--safe-area-inset-bottom,env(safe-area-inset-bottom,0px)))))]":
                    bottom(),
                  "pl-2.5": macTrafficLights(),
                  // The menu glyph sits 2px further into its slot than the sidebar icons sit into their rows.
                  "ps-[calc(var(--sidebar-inset-start)-2px)]": windows() && !!props.verticalTabs,
                  "ps-3.5": windows() && !props.verticalTabs,
                }}
              >
                <Show when={windows() || linux()}>
                  <WindowsAppMenu command={command} platform={platform} />
                </Show>
                <Show when={windows() && props.verticalTabs}>
                  <SidebarToggle />
                  <div class="flex shrink-0 items-center gap-0.5">
                    {searchButton(true)}
                    {homeButton(true)}
                  </div>
                </Show>
                <Show when={(!mobile() && !props.verticalTabs) || (mobile() && !desktopCompact() && !!mobilePickerPortaled())}>
                  <div class="flex shrink-0 items-center gap-0.5">
                    {homeButton()}
                    {searchButton()}
                  </div>
                </Show>

                <Show
                  when={!mobile()}
                  fallback={
                    <MobileDrawer
                      open={mobileTabs.open}
                      onOpenChange={(open) => setMobileTabs("open", open)}
                      onContentPresentChange={(present) => {
                        if (present || !mobileTabs.settings) return
                        setMobileTabs("settings", false)
                        openSettings()
                      }}
                    >
                      <Show when={!desktopCompact() && mobilePickerPortaled()} keyed fallback={mobileTabsTrigger(false)}>
                        {(slot) => <Portal mount={slot}>{mobileTabsTrigger(true)}</Portal>}
                      </Show>
                      <MobileDrawerContent>
                        <MobileDrawerLabel class="sr-only">{language.t("titlebar.tabs")}</MobileDrawerLabel>
                        <div
                          data-slot="mobile-tabs-drawer"
                          data-organized={settings.general.sidebarOrganize() === "projects" ? "" : undefined}
                          data-corvu-no-drag
                        >
                          <Show when={desktopCompact()}>
                            <div
                              class="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-v2-border-border-muted pe-3 pt-2"
                              classList={{ "ps-[84px]": macTrafficLights(), "ps-3": !macTrafficLights() }}
                              data-tauri-drag-region
                            >
                              <div class="min-w-0 flex-1 self-stretch" data-tauri-drag-region />
                              <button
                                type="button"
                                data-action="mobile-tabs-close"
                                class="flex h-7 shrink-0 items-center gap-1 rounded-[6px] px-2 text-[12px] font-medium text-v2-text-text-muted hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base focus-visible:outline-none [app-region:no-drag]"
                                onClick={() => setMobileTabs("open", false)}
                              >
                                <Icon name="arrow-left" size="small" />
                                <span>{language.tr("返回", "Back")}</span>
                              </button>
                            </div>
                          </Show>
                          <div
                            class="flex min-h-0 flex-1 flex-col gap-2"
                            classList={{ "px-3 pb-3": desktopCompact() }}
                          >
                            <div class="flex shrink-0 flex-col gap-1 border-b border-v2-border-border-muted pb-2">
                              <SidebarAppSwitcher onSelect={() => setMobileTabs("open", false)} />
                              <div class="flex items-center gap-1 pt-1">
                                <button
                                  type="button"
                                  data-action="mobile-tabs-new-session"
                                  class="flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-[6px] px-2 text-[13px] leading-4 text-v2-text-text-base hover:bg-v2-background-bg-layer-02 focus-visible:outline-none focus-visible:bg-v2-background-bg-layer-02"
                                  onClick={() => {
                                    openNewTab()
                                    setMobileTabs("open", false)
                                  }}
                                >
                                  <Icon name="plus" size="small" />
                                  <span class="truncate">{language.t("command.session.new")}</span>
                                </button>
                                <button
                                  type="button"
                                  data-action="mobile-tabs-search"
                                  class="flex h-7 shrink-0 items-center gap-1.5 rounded-[6px] px-2 text-[13px] leading-4 text-v2-text-text-faint hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base focus-visible:outline-none focus-visible:bg-v2-background-bg-layer-02"
                                  onClick={() => {
                                    setMobileTabs("open", false)
                                    command.trigger("sessions.search")
                                  }}
                                >
                                  <Icon name="magnifying-glass" size="small" />
                                  <span class="truncate">{language.tr("搜索", "Search")}</span>
                                </button>
                              </div>
                            </div>
                            <div data-slot="mobile-tabs-drawer-list">
                              <Show
                                when={activeWorkspaceSidebar()}
                                keyed
                                fallback={
                                  <Show
                                    when={settings.general.sidebarOrganize() === "projects"}
                                    fallback={
                                      <TitlebarTabStrip
                                        orientation="vertical"
                                        tabs={tabsStore}
                                        currentTab={currentTab()}
                                        onNavigate={(tab) => {
                                          tabs.select(tab)
                                          setMobileTabs("open", false)
                                        }}
                                        onClose={(tab) => {
                                          const index = tabsStore.findIndex((item) => tabKey(item) === tabKey(tab))

                                          if (index !== -1) tabsStoreActions.closeTab(index)
                                        }}
                                        onCloseTabs={(items, keep) => tabsStoreActions.closeTabs(items.map(tabKey), keep)}
                                        onReorder={(keys) => tabsStoreActions.reorder(keys)}
                                      />
                                    }
                                  >
                                    <SidebarOrganized
                                      currentTab={currentTab()}
                                      onSelectSession={() => setMobileTabs("open", false)}
                                    >
                                      {(highlightActive) =>
                                        verticalTabStrip(highlightActive, () => setMobileTabs("open", false))
                                      }
                                    </SidebarOrganized>
                                  </Show>
                                }
                              >
                                {(sidebar) => (
                                  <WorkspaceSidebarView
                                    plugin={sidebar.plugin}
                                    routeId={sidebar.routeId}
                                    subpath={sidebar.subpath}
                                    renderSidebar={sidebar.renderSidebar}
                                    onNavigate={() => setMobileTabs("open", false)}
                                  />
                                )}
                              </Show>
                            </div>
                            <Show when={!desktopCompact()}>
                              <div class="flex shrink-0 flex-col gap-1 border-t border-v2-border-border-muted pt-2">
                                <div class="flex items-center gap-1">
                                  <button
                                    type="button"
                                    data-action="mobile-tabs-settings"
                                    class="flex h-7 min-w-0 flex-1 items-center gap-2 rounded-[6px] px-2 text-[13px] leading-4 text-v2-text-text-faint hover:bg-v2-background-bg-layer-02 focus-visible:outline-none focus-visible:bg-v2-background-bg-layer-02"
                                    onClick={() => setMobileTabs({ open: false, settings: true })}
                                  >
                                    <Icon name="settings-gear" size="small" />
                                    {language.t("sidebar.settings")}
                                  </button>
                                </div>
                              </div>
                            </Show>
                          </div>
                        </div>
                      </MobileDrawerContent>
                    </MobileDrawer>
                  }
                >
                  <Show
                    when={props.verticalTabs}
                    fallback={
                      <>
                        <TitlebarTabStrip
                          tabs={tabsStore}
                          currentTab={currentTab()}
                          onNavigate={(tab, el) => {
                            tabs.select(tab)
                            el?.scrollIntoView({ behavior: "instant" })
                          }}
                          onClose={(tab) => {
                            const index = tabsStore.findIndex((item) => tabKey(item) === tabKey(tab))

                            if (index !== -1) tabsStoreActions.closeTab(index)
                          }}
                          onCloseTabs={(items, keep) => tabsStoreActions.closeTabs(items.map(tabKey), keep)}
                          onReorder={(keys) => tabsStoreActions.reorder(keys)}
                        />
                        <RecentlyClosedTabsMenu
                          onNewTab={openNewTab}
                          tooltip={
                            <>
                              {language.t("command.session.new")}
                              <Keybind keys={command.keybindParts("tab.new")} variant="neutral" />
                            </>
                          }
                        />
                      </>
                    }
                  >
                    {(vertical) => (
                      <Show when={vertical().mount} keyed>
                        {(mount) => (
                          <Portal
                            mount={mount}
                            ref={(element) => (element.className = "flex size-full min-h-0 flex-col")}
                          >
                            <Show when={!windows()}>
                              {/* Compact 36px top chrome row sharing the exact 26pt vertical centerline with
                                  macOS traffic lights; search, settings, and sidebar collapse icons sit
                                  together on the right (`SidebarToggle` remains `:last-child` for peek CSS). */}
                              <div
                                data-slot="sidebar-header"
                                class="mb-1 flex h-9 w-full shrink-0 items-center gap-0.5"
                                style={{
                                  "min-height": macVerticalTabs()
                                    ? `${macTrafficLightsTopClearance / zoom()}px`
                                    : undefined,
                                }}
                                data-tauri-drag-region
                              >
                                <Show when={macTrafficLights()}>
                                  {/* Reserve exact clearance for native macOS traffic lights. */}
                                  <div
                                    class="shrink-0"
                                    style={{
                                      width: `calc(${macVerticalTrafficLights(zoom()).width / zoom()}px - var(--sidebar-inset-start))`,
                                    }}
                                    aria-hidden="true"
                                  />
                                </Show>
                                <div class="flex-1 self-stretch" data-tauri-drag-region />
                                {searchButton(true)}
                                {homeButton(true)}
                                <SidebarToggle handoff="out" />
                              </div>
                            </Show>
                            <div class="flex w-full shrink-0 flex-col gap-1 border-b border-v2-border-border-muted/50 pb-2.5 mb-2.5">
                              <SidebarAppSwitcher />
                            </div>
                            <div class="flex min-h-0 flex-1 flex-col gap-1">
                              <Show
                                when={activeWorkspaceSidebar()}
                                keyed
                                fallback={
                                  <Show
                                    when={settings.appearance.tabLayout() === "inbox"}
                                    fallback={
                                      <Show
                                        when={settings.general.sidebarOrganize() === "projects"}
                                        fallback={verticalTabStrip()}
                                      >
                                        <SidebarOrganized currentTab={currentTab()}>{verticalTabStrip}</SidebarOrganized>
                                      </Show>
                                    }
                                  >
                                    <SidebarInbox />
                                  </Show>
                                }
                              >
                                {(sidebar) => (
                                  <WorkspaceSidebarView
                                    plugin={sidebar.plugin}
                                    routeId={sidebar.routeId}
                                    subpath={sidebar.subpath}
                                    renderSidebar={sidebar.renderSidebar}
                                  />
                                )}
                              </Show>
                            </div>
                            <Show when={titlebarItems.ids().length > 0}>
                              <div data-slot="vertical-tabs-footer" class="mt-2 flex w-full shrink-0 flex-col">
                                <TitlebarItems items={titlebarItems} vertical />
                              </div>
                            </Show>
                          </Portal>
                        )}
                      </Show>
                    )}
                  </Show>
                </Show>
                <Show when={!mobile() || desktopCompact() || !!mobilePickerPortaled()}>
                  <div data-slot="titlebar-drag-spacer" class="min-w-3 flex-1 self-stretch" />
                </Show>
                <Show when={desktopCompact()}>
                  <div class="flex shrink-0 items-center gap-0.5 [app-region:no-drag]">
                    {homeButton()}
                    <div
                      ref={(el) => {
                        setMobileHeaderActionsSlot(el)
                        onCleanup(() => setMobileHeaderActionsSlot((current) => (current === el ? undefined : current)))
                      }}
                      data-slot="titlebar-mobile-actions"
                      class="flex shrink-0 items-center gap-0.5"
                    />
                  </div>
                </Show>
                <Show when={!props.verticalTabs}>
                  <div class="relative z-20 flex shrink-0 items-center justify-end gap-0 overflow-visible">
                    <TitlebarItems items={titlebarItems} />
                  </div>
                </Show>
              </div>
            )
          }}
        </Match>
      </Switch>
    </header>
  )
}
