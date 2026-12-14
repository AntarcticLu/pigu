import { batch, createMemo, createSignal, lazy, onCleanup, Show, Suspense } from "solid-js"
import { AppIcon } from "@opencode/ui/app-icon"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { artifactKind } from "@opencode/util/artifact"
import {
  Command,
  createKeyed,
  MenuItem,
  type MountedSession,
  type Plugin,
  type ServerRef,
  type SessionRef,
  type SessionScreen,
} from "@opencode/plugin/gui"
import { BuiltinPanel, onIdle, type BuiltinPanelTab } from "@opencode/plugin/gui/builtin"
import { findLatestCompletedFileEdit } from "./auto-follow"
import { VsCode, type VsCodeFileTarget, type VsCodeWorkspaceTarget } from "./contract"
import type VsCodeDefinition from "./index"
import { VsCodePane } from "./ipc"
import {
  compactDirectoryTail,
  encodeDeviceTabId,
  isSupportedVsCodeServer,
  MAIN_TAB_ID,
  parseDeviceTabId,
  sameWorkspaceTarget,
  serverKeyOf,
} from "./tabs"

const DRAG_OUT_THRESHOLD_PX = 56

type OpenFileRequest = {
  binding: string
  directory: string
  serverID?: string
  path: string
  line?: number
  endLine?: number
  preserveFocus?: boolean
  reveal?: boolean
}

type PopoutRequest = {
  binding: string
  x?: number
  y?: number
}

const setup: Plugin.Setup<typeof VsCodeDefinition> = (ctx) => {
  if (ctx.app.platform !== "desktop") return

  const VsCodePanelView = lazy(() => import("./panel"))
  onCleanup(onIdle(() => void VsCodePanelView.preload()))

  const pane = ctx.use(VsCodePane)
  const prefs = ctx.stores.prefs
  const mac = /(Mac|iPhone|iPad)/.test(navigator.platform)
  const pendingFiles = new Map<string, VsCodeFileTarget>()
  const tabLabels = new Map<string, string>()
  const seenEdits = new Map<string, string | undefined>()
  const openBindingsByTab = new Map<string, Set<string>>()
  const screenTabs = new WeakMap<SessionScreen, Map<string, BuiltinPanelTab>>()
  const [poppedOutByBinding, setPoppedOutByBinding] = createSignal<Readonly<Record<string, boolean>>>({})

  const tabKeyOf = (tabId: string) => `${ctx.id}:${tabId}`

  // Key bindings by stable shell tab ID so Draft -> real session promotion reuses the same WebContentsView.
  const bindingOf = (session: SessionRef, tabId = MAIN_TAB_ID) =>
    tabId === MAIN_TAB_ID ? `vscode:${session.tab}` : `vscode:${session.tab}:${tabId}`

  const trackBinding = (sessionTab: string, binding: string) => {
    const set = openBindingsByTab.get(sessionTab) ?? new Set<string>()
    set.add(binding)
    openBindingsByTab.set(sessionTab, set)
  }

  const isBindingPoppedOut = (binding: string) => Boolean(poppedOutByBinding()[binding])

  const setBindingPoppedOut = (binding: string, value: boolean) => {
    setPoppedOutByBinding((prev) => {
      if (Boolean(prev[binding]) === value) return prev

      if (!value) {
        const next = { ...prev }
        delete next[binding]

        return next
      }

      return { ...prev, [binding]: true }
    })
  }

  const activeClient = () => {
    const current = pane()

    return current.status === "active" ? current.value : undefined
  }

  const openTab = (session: MountedSession, tabId = MAIN_TAB_ID) => {
    batch(() => {
      ctx.layout.open(tabKeyOf(tabId), session, { tab: "select" })

      if (!ctx.layout.side.opened(session)) {
        ctx.layout.side.toggle(session)
      }
    })
  }

  const primaryDirectoryOf = (session: MountedSession, screen?: SessionScreen) =>
    screen?.file.root || ctx.screen.current()?.file.root || session.directory

  const defaultDirectoryForServer = (srv: ServerRef): string | undefined => {
    const projectDirs = srv.data.project
      .list()
      .map((item) => item.canonical?.trim())
      .filter((dir): dir is string => Boolean(dir))

    const preferredProject = projectDirs.find((dir) => !dir.startsWith("/tmp") && !dir.startsWith("/private/tmp"))

    if (preferredProject) return preferredProject

    if (projectDirs[0]) return projectDirs[0]

    const fallback = srv.data.location.default()?.directory?.trim()

    if (fallback) return fallback

    return srv.local ? undefined : "~"
  }

  const isTabOpenInSession = (session: SessionRef, tabId = MAIN_TAB_ID) => {
    const popped = isBindingPoppedOut(bindingOf(session, tabId))

    if (popped) return true

    // Narrow viewports do not render a desktop side panel; avoid intercepting file clicks unless popped out.
    if (ctx.layout.narrow()) return false

    return ctx.layout.stored(session).includes(tabId)
  }

  const isPrimaryOpenInSession = (session: SessionRef) =>
    isSupportedVsCodeServer(session.server) && isTabOpenInSession(session, MAIN_TAB_ID)

  const canOpen = (session: SessionRef, filePath: string): boolean => {
    if (!isSupportedVsCodeServer(session.server) || !filePath) return false

    if (filePath.startsWith("skill://") || filePath.startsWith("/builtin/")) return false

    const kind = artifactKind(filePath)

    return kind === "text" || kind === "markdown"
  }

  const openFile = (session: MountedSession, target: VsCodeFileTarget) => {
    if (!canOpen(session, target.path)) return

    const directory = primaryDirectoryOf(session)
    const binding = bindingOf(session, MAIN_TAB_ID)
    const client = activeClient()

    if (isPrimaryOpenInSession(session) && client) {
      const payload: OpenFileRequest = {
        binding,
        directory,
        path: target.path,
      }

      if (!session.server.local) payload.serverID = session.server.id

      if (target.line !== undefined) payload.line = target.line

      if (target.endLine !== undefined) payload.endLine = target.endLine

      void client.openFile(payload).catch(() => undefined)

      if (!isBindingPoppedOut(binding)) {
        openTab(session, MAIN_TAB_ID)
      }

      return
    }

    pendingFiles.set(binding, target)
    openTab(session, MAIN_TAB_ID)
  }

  const openWorkspace = (session: MountedSession, target: VsCodeWorkspaceTarget) => {
    const normalizedServerKey = target.serverKey === "local" || !target.serverKey ? "local" : target.serverKey
    const supported = normalizedServerKey === "local" || normalizedServerKey.startsWith("ssh:")

    if (!supported || !target.directory.trim()) return

    const sessionServerKey = serverKeyOf(session.server)
    const sessionDirectory = primaryDirectoryOf(session)

    const isPrimary =
      isSupportedVsCodeServer(session.server) &&
      sameWorkspaceTarget(
        { serverKey: sessionServerKey, directory: sessionDirectory },
        { serverKey: normalizedServerKey, directory: target.directory },
      )

    const tabId = isPrimary
      ? MAIN_TAB_ID
      : encodeDeviceTabId({ serverKey: normalizedServerKey, directory: target.directory })

    const binding = bindingOf(session, tabId)

    if (!isPrimary) {
      const displayLabel = target.label?.trim() || target.serverName?.trim()

      if (displayLabel) {
        tabLabels.set(binding, displayLabel)
      }
    }

    const client = activeClient()

    if (target.file && isTabOpenInSession(session, tabId) && client) {
      const payload: OpenFileRequest = {
        binding,
        directory: target.directory,
        path: target.file.path,
      }

      if (normalizedServerKey !== "local") payload.serverID = normalizedServerKey

      if (target.file.line !== undefined) payload.line = target.file.line

      if (target.file.endLine !== undefined) payload.endLine = target.file.endLine

      void client.openFile(payload).catch(() => undefined)

      if (!isBindingPoppedOut(binding)) {
        openTab(session, tabId)
      }

      return
    }

    if (target.file) {
      pendingFiles.set(binding, target.file)
    }

    openTab(session, tabId)
  }

  // Keep per-binding popout state synced and honor AI-requested auto-open activations from main process.
  createKeyed(pane, (client) => {
    const off = client.on("event", (payload) => {
      if (payload.event.type === "popout" && payload.binding.startsWith("vscode:")) {
        setBindingPoppedOut(payload.binding, payload.event.poppedOut)

        return
      }

      if (payload.event.type === "activate") {
        const session = ctx.sessions.current()

        if (!session) return

        const eventServerKey = payload.event.serverID ?? "local"
        const sessionServerKey = serverKeyOf(session.server)
        const dir = primaryDirectoryOf(session)

        if (
          isSupportedVsCodeServer(session.server) &&
          sameWorkspaceTarget(
            { serverKey: sessionServerKey, directory: dir },
            { serverKey: eventServerKey, directory: payload.event.directory },
          )
        ) {
          openTab(session, MAIN_TAB_ID)

          return
        }

        if (eventServerKey === "local" || eventServerKey.startsWith("ssh:")) {
          const srv = eventServerKey === "local" ? undefined : ctx.servers.get(eventServerKey)

          openWorkspace(session, {
            serverKey: eventServerKey,
            serverName: eventServerKey === "local" ? ctx.t("tab.local") : srv?.name,
            directory: payload.event.directory,
          })
        }
      }
    })

    onCleanup(off)
  })

  // Push live theme changes (light <-> dark) to open local/remote VS Code views and popout windows.
  createKeyed(
    () => {
      const client = activeClient()

      return client ? ctx.appearance.mode() : undefined
    },
    (theme) => {
      const client = activeClient()

      if (client) {
        void client.setTheme({ theme }).catch(() => undefined)
      }
    },
  )

  // Close orphaned WebContentsViews and prune state whenever a top-level session tab is closed.
  createKeyed(
    () =>
      ctx.tabs
        .list()
        .map((tab) => tab.key)
        .toSorted()
        .join("|"),
    () => {
      const aliveTabs = new Set(ctx.tabs.list().map((tab) => tab.key))
      const aliveSessions = new Set(ctx.sessions.list().map((session) => session.key))
      const client = activeClient()

      for (const [sessionTab, tracked] of Array.from(openBindingsByTab.entries())) {
        if (aliveTabs.has(sessionTab)) continue
        openBindingsByTab.delete(sessionTab)

        for (const binding of tracked) {
          pendingFiles.delete(binding)
          tabLabels.delete(binding)
          setBindingPoppedOut(binding, false)

          if (client) {
            void client.close({ binding }).catch(() => undefined)
          }
        }
      }

      for (const sessionKey of Array.from(seenEdits.keys())) {
        if (!aliveSessions.has(sessionKey)) seenEdits.delete(sessionKey)
      }
    },
  )

  // Layer 1 Auto-Follow: when the session's primary VS Code tab is already open, silently follow newly completed
  // top-level AI file-edit tool calls across all providers without stealing focus.
  const latestEdit = createMemo(() => {
    const session = ctx.sessions.current()

    if (!session || !isSupportedVsCodeServer(session.server) || !session.id) return undefined

    const messages = session.server.data.session.message.list(session.id)

    return {
      session,
      hasMessages: messages.length > 0,
      edit: findLatestCompletedFileEdit(messages),
    }
  })

  createKeyed(
    () => {
      const current = latestEdit()

      if (!current) return undefined

      return `${current.session.key}\u0000${current.hasMessages ? "1" : "0"}\u0000${current.edit?.id ?? ""}`
    },
    () => {
      const current = latestEdit()

      if (!current) return

      const session = current.session
      const edit = current.edit

      // Wait until message history has loaded before seeding baseline so historical edits never hijack the editor.
      if (!current.hasMessages) return

      if (!seenEdits.has(session.key)) {
        seenEdits.set(session.key, edit?.id)

        return
      }

      const previous = seenEdits.get(session.key)

      if (!edit || edit.id === previous) return

      seenEdits.set(session.key, edit.id)

      if (!prefs.value.autoFollow || !isPrimaryOpenInSession(session) || !canOpen(session, edit.path)) return

      const client = activeClient()

      if (!client) return

      const directory = primaryDirectoryOf(session)

      const payload: OpenFileRequest = {
        binding: bindingOf(session, MAIN_TAB_ID),
        directory,
        path: edit.path,
        preserveFocus: true,
      }

      if (!session.server.local) payload.serverID = session.server.id

      if (edit.line !== undefined) payload.line = edit.line

      void client.openFile(payload).catch(() => undefined)
    },
  )

  const popoutBinding = (binding: string, coords?: { readonly x?: number; readonly y?: number }) => {
    const client = activeClient()

    if (!client) return

    if (isBindingPoppedOut(binding)) {
      void client.focusPopout({ binding }).catch(() => undefined)

      return
    }

    const payload: PopoutRequest = { binding }

    if (coords?.x !== undefined) payload.x = coords.x

    if (coords?.y !== undefined) payload.y = coords.y

    void client
      .popout(payload)
      .then((res) => {
        setBindingPoppedOut(binding, res.poppedOut)
      })
      .catch(() => undefined)
  }

  const dockBinding = (binding: string) => {
    const client = activeClient()

    if (!client) return

    void client
      .dock({ binding })
      .then((res) => {
        setBindingPoppedOut(binding, res.poppedOut)
      })
      .catch(() => undefined)
  }

  const focusPopoutBinding = (binding: string) => {
    const client = activeClient()

    if (!client) return

    void client.focusPopout({ binding }).catch(() => undefined)
  }

  ctx.provide(VsCode, {
    active: isPrimaryOpenInSession,
    canOpen,
    openFile,
    openWorkspace,
  })

  ctx.add(
    Command,
    (): Command | undefined => {
      const session = ctx.sessions.current()

      if (!session) return undefined

      return {
        id: "open",
        title: ctx.t("command.open"),
        group: ctx.t("command.category.view"),
        bind: mac ? "ctrl+meta+e" : "ctrl+alt+e",
        editable: true,
        enabled: isSupportedVsCodeServer(session.server),
        run: () => openTab(session, MAIN_TAB_ID),
      }
    },
  )

  ctx.add(
    Command,
    (): Command | undefined => {
      const session = ctx.sessions.current()

      if (!session) return undefined

      return {
        id: "toggleAutoFollow",
        title: ctx.t("command.toggleAutoFollow"),
        group: ctx.t("command.category.view"),
        editable: true,
        enabled: isSupportedVsCodeServer(session.server),
        run: () => {
          prefs.update((draft) => {
            draft.autoFollow = !draft.autoFollow
          })
        },
      }
    },
  )

  ctx.add(
    MenuItem,
    (): MenuItem | undefined => {
      const session = ctx.sessions.current()

      if (!session || !isSupportedVsCodeServer(session.server)) return undefined

      return {
        menu: "session.panel",
        id: "open",
        title: ctx.t("tab.title"),
        icon: "code-slash",
        keybind: "vscode.open",
        order: 16,
        run: () => openTab(session, MAIN_TAB_ID),
      }
    },
  )

  // Allow opening another connected device (SSH server or Local) in a separate VS Code tab directly from the + menu
  // so users can inspect two devices simultaneously without overwriting the current session's VS Code tab.
  const otherConnectedDevices = createMemo((): readonly ServerRef[] => {
    const session = ctx.sessions.current()

    if (!session) return []

    const currentKey = serverKeyOf(session.server)

    return ctx.servers
      .list()
      .map((id) => ctx.servers.get(id))
      .filter(
        (srv): srv is ServerRef =>
          srv !== undefined &&
          srv.connected &&
          isSupportedVsCodeServer(srv) &&
          serverKeyOf(srv) !== currentKey,
      )
  })

  createKeyed(
    () =>
      otherConnectedDevices()
        .map((srv) => `${srv.id}\u0000${srv.name}`)
        .join("|") || undefined,
    () => {
      const devices = otherConnectedDevices()

      devices.forEach((srv, idx) => {
        const key = serverKeyOf(srv)
        const hostLabel = srv.local ? ctx.t("tab.local") : srv.name || srv.id

        ctx.add(MenuItem, (): MenuItem | undefined => {
          const session = ctx.sessions.current()

          if (!session) return undefined

          const dir = defaultDirectoryForServer(srv)

          if (!dir) return undefined

          return {
            menu: "session.panel",
            id: `open-device-${srv.id}`,
            title: `${ctx.t("tab.title")} · ${hostLabel}`,
            icon: "code-slash",
            order: 17 + idx,
            run: () =>
              openWorkspace(session, {
                serverKey: key,
                serverName: hostLabel,
                directory: dir,
              }),
          }
        })
      })
    },
  )

  let activeDragCleanup: (() => void) | undefined

  onCleanup(() => {
    activeDragCleanup?.()
    activeDragCleanup = undefined
  })

  const startTabDragOut = (event: PointerEvent, tabId: string) => {
    if (event.button !== 0) return

    const session = ctx.sessions.current()

    if (!session) return

    const binding = bindingOf(session, tabId)

    if (isBindingPoppedOut(binding)) return

    activeDragCleanup?.()

    const startY = event.clientY
    const pointerId = event.pointerId
    let popped = false

    const stop = () => {
      window.removeEventListener("pointermove", onMove)
      window.removeEventListener("pointerup", stop)
      window.removeEventListener("pointercancel", stop)
      window.removeEventListener("blur", stop)
      activeDragCleanup = undefined
    }

    const onMove = (moveEvent: PointerEvent) => {
      if (popped || moveEvent.pointerId !== pointerId) return

      if ((moveEvent.buttons & 1) === 0) {
        stop()

        return
      }

      const outsideWindow =
        moveEvent.clientX < 0 ||
        moveEvent.clientX > window.innerWidth ||
        moveEvent.clientY < 0 ||
        moveEvent.clientY > window.innerHeight

      const draggedOut = Math.abs(moveEvent.clientY - startY) > DRAG_OUT_THRESHOLD_PX || outsideWindow

      if (!draggedOut) return

      popped = true
      stop()
      popoutBinding(binding, { x: moveEvent.screenX, y: moveEvent.screenY })
    }

    window.addEventListener("pointermove", onMove)
    window.addEventListener("pointerup", stop)
    window.addEventListener("pointercancel", stop)
    window.addEventListener("blur", stop)
    activeDragCleanup = stop
  }

  const labelForDeviceTab = (tabId: string): string => {
    const session = ctx.sessions.current()
    const custom = session ? tabLabels.get(bindingOf(session, tabId)) : undefined
    const spec = parseDeviceTabId(tabId)

    if (!spec) return ctx.t("tab.title")

    const sameServer = session && serverKeyOf(session.server) === spec.serverKey

    if (sameServer) {
      const suffix = custom || compactDirectoryTail(spec.directory) || spec.directory

      return `${ctx.t("tab.title")} · ${suffix}`
    }

    const host =
      spec.serverKey === "local"
        ? ctx.t("tab.local")
        : ctx.servers.get(spec.serverKey)?.name || custom || spec.serverKey.replace(/^ssh:/, "")

    return `${ctx.t("tab.title")} · ${host}`
  }

  const buildTab = (tabId: string): BuiltinPanelTab => {
    const isMain = tabId === MAIN_TAB_ID

    const base: BuiltinPanelTab = {
      id: tabId,
      get title() {
        return isMain ? ctx.t("tab.title") : labelForDeviceTab(tabId)
      },
      label: (state) => {
        const currentPopped = () => {
          const session = ctx.sessions.current()

          return session ? isBindingPoppedOut(bindingOf(session, tabId)) : false
        }

        const displayTitle = () => (isMain ? ctx.t("tab.title") : labelForDeviceTab(tabId))

        return (
          <div
            class="flex min-w-0 items-center gap-1.5"
            title={displayTitle()}
            onPointerDown={(event) => startTabDragOut(event, tabId)}
          >
            <AppIcon id="vscode" class="size-3.5 shrink-0" />
            <span class="max-w-[160px] truncate">{displayTitle()}</span>
            <Show when={state.active}>
              <Tooltip value={currentPopped() ? ctx.t("popout.focus") : ctx.t("popout.trigger")}>
                <button
                  type="button"
                  data-action="vscode-popout"
                  aria-label={currentPopped() ? ctx.t("popout.focus") : ctx.t("popout.trigger")}
                  class="ml-0.5 inline-flex size-4 shrink-0 items-center justify-center rounded text-v2-text-text-muted opacity-70 transition-opacity hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base hover:opacity-100"
                  onPointerDown={(event) => event.stopPropagation()}
                  onClick={(event) => {
                    event.preventDefault()
                    event.stopPropagation()
                    const session = ctx.sessions.current()

                    if (session) popoutBinding(bindingOf(session, tabId))
                  }}
                >
                  <Icon name="square-arrow-top-right" class="size-3" />
                </button>
              </Tooltip>
            </Show>
          </div>
        )
      },
      group: "vscode",
    }

    if (!isMain) return base

    return {
      ...base,
      dom: {
        tab: "session-side-panel-vscode-tab",
        panel: "session-side-panel-vscode-tabpanel",
      },
    }
  }

  const tabsOf = (screen: SessionScreen) => {
    const existing = screenTabs.get(screen)

    if (existing) return existing
    const created = new Map<string, BuiltinPanelTab>()
    screenTabs.set(screen, created)

    return created
  }

  ctx.add(BuiltinPanel, {
    id: MAIN_TAB_ID,
    region: "side",
    closed: () => false as const,
    list: (input) => {
      const cache = tabsOf(input.screen)

      return input.open.flatMap((id) => {
        if (id === MAIN_TAB_ID) {
          if (!isSupportedVsCodeServer(input.session.server)) return []
        }

        if (id !== MAIN_TAB_ID && !parseDeviceTabId(id)) return []

        const existing = cache.get(id)

        if (existing) return [existing]

        const created = buildTab(id)
        cache.set(id, created)

        return [created]
      })
    },
    close: (input) => {
      const tabId = input.tab.id
      const binding = bindingOf(input.session, tabId)
      pendingFiles.delete(binding)
      tabLabels.delete(binding)
      openBindingsByTab.get(input.session.tab)?.delete(binding)
      setBindingPoppedOut(binding, false)
      const client = activeClient()

      if (client) {
        void client.close({ binding }).catch(() => undefined)
      }
    },
    render: (props) => {
      const tabId = () => props.tab.id
      const deviceSpec = createMemo(() => parseDeviceTabId(tabId()))

      const serverKey = () => {
        const spec = deviceSpec()

        if (spec) return spec.serverKey

        return serverKeyOf(props.session.server)
      }

      const serverName = () => {
        const key = serverKey()

        if (key === "local") return undefined

        if (!deviceSpec()) return props.session.server.name

        return ctx.servers.get(key)?.name || tabLabels.get(binding()) || key.replace(/^ssh:/, "")
      }

      const directory = () => {
        const spec = deviceSpec()

        if (spec) return spec.directory

        return props.screen.file.root || props.session.directory
      }

      const supported = () => {
        const key = serverKey()

        return key === "local" || key.startsWith("ssh:")
      }

      const binding = () => {
        const value = bindingOf(props.session, tabId())
        trackBinding(props.session.tab, value)

        return value
      }

      return (
        <Suspense>
          <VsCodePanelView
            binding={binding()}
            serverKey={serverKey()}
            serverName={serverName()}
            directory={directory()}
            supported={supported()}
            poppedOut={isBindingPoppedOut(binding())}
            consumePendingFile={() => {
              const currentBinding = binding()
              const next = pendingFiles.get(currentBinding)
              pendingFiles.delete(currentBinding)

              return next
            }}
            onPopoutChange={(value) => setBindingPoppedOut(binding(), value)}
            onDock={() => dockBinding(binding())}
            onFocusPopout={() => focusPopoutBinding(binding())}
          />
        </Suspense>
      )
    },
  })
}

export default setup
