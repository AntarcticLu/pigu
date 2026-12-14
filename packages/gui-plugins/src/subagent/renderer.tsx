import { Subagent } from "@opencode/schema/subagent"
import { batch, lazy, onCleanup, Suspense } from "solid-js"
import { createStore, reconcile } from "solid-js/store"
import { Command, createKeyed, MenuItem, type MountedSession, type Plugin, type SessionRef } from "@opencode/plugin/gui"
import { builtinContext, BuiltinPanel, onIdle, type BuiltinPanelTab } from "@opencode/plugin/gui/builtin"
import type SubagentPluginDefinition from "./index"

const MAIN_TAB_ID = "main"

function normalizeDirectory(dir: string | undefined) {
  return (dir ?? "").trim().replace(/[\\/]+$/, "")
}

function SubagentTabGlyph() {
  return (
    <svg data-slot="icon-svg" width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <rect x="5.75" y="1.75" width="4.5" height="3.6" rx="0.85" stroke="currentColor" stroke-width="1.3" />
      <path
        d="M8 5.35V8M3 8H13M3 8V10.45M8 8V10.45M13 8V10.45"
        stroke="currentColor"
        stroke-width="1.25"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
      <rect x="1.35" y="10.45" width="3.3" height="3.3" rx="0.7" stroke="currentColor" stroke-width="1.25" />
      <rect x="6.35" y="10.45" width="3.3" height="3.3" rx="0.7" stroke="currentColor" stroke-width="1.25" />
      <rect x="11.35" y="10.45" width="3.3" height="3.3" rx="0.7" stroke="currentColor" stroke-width="1.25" />
    </svg>
  )
}

const setup: Plugin.Setup<typeof SubagentPluginDefinition> = (ctx) => {
  const builtin = builtinContext(ctx)
  const SubagentPanelView = lazy(() => import("./panel"))
  onCleanup(onIdle(() => void SubagentPanelView.preload()))

  const [store, setStore] = createStore<{
    byKey: Record<string, Subagent.Snapshot | undefined>
  }>({
    byKey: {},
  })

  const autoOpened = new Set<string>()
  const tabKey = `${ctx.id}:${MAIN_TAB_ID}`

  const isSubagentSession = (session: SessionRef) => builtin.layout.collaborationMode(session) === "subagent"

  const snapshotKey = (session: Pick<MountedSession, "id" | "tab" | "server" | "directory">) =>
    `${session.server.id}\u0000${session.directory}\u0000${session.id || session.tab}`

  const openSubagentTab = (session: MountedSession) => {
    if (!isSubagentSession(session)) return

    batch(() => {
      ctx.layout.open(tabKey, session, { tab: "select" })

      if (!ctx.layout.side.opened(session)) {
        ctx.layout.side.toggle(session)
      }
    })
  }

  createKeyed(
    () => {
      if (!ctx.layout.ready()) return undefined
      const session = ctx.sessions.current()

      if (!session) return undefined

      return `${session.key}\u0000${isSubagentSession(session) ? "subagent" : "other"}`
    },
    () => {
      const session = ctx.sessions.current()

      if (!session) return

      if (isSubagentSession(session)) {
        if (autoOpened.has(session.key)) return
        autoOpened.add(session.key)
        openSubagentTab(session)

        return
      }

      autoOpened.delete(session.key)

      if (ctx.layout.state(tabKey, session) !== "closed") {
        ctx.layout.close(tabKey, session)
      }
    },
  )

  createKeyed(
    () => {
      const session = ctx.sessions.current()

      if (!session || !session.server.connected || !isSubagentSession(session)) return undefined
      const ref = session.directory ? { directory: session.directory } : undefined
      const agents = session.server.data.location.agent.list(ref) ?? []

      const agentSignature = agents
        .filter((agent) => agent.mode !== "primary" && !agent.hidden)
        .map((agent) => `${agent.id}:${agent.name}:${agent.description ?? ""}`)
        .join("|")

      return `${snapshotKey(session)}\u0000${agentSignature}`
    },
    () => {
      const session = ctx.sessions.current()

      if (!session || !isSubagentSession(session)) return
      const key = snapshotKey(session)
      const ref = session.directory ? { directory: session.directory } : undefined
      const rpc = session.server.client.rpc(Subagent.Definition)
      const controller = new AbortController()
      const heard = { value: false }
      onCleanup(() => controller.abort())

      void Promise.all([
        session.server.data.location.agent.sync(ref).catch(() => undefined),
        session.server.data.location.provider.sync(ref).catch(() => undefined),
        session.server.data.location.model.sync(ref).catch(() => undefined),
      ])

      const applySnapshot = (incoming: Subagent.Snapshot) => {
        const previousRuns = store.byKey[key]?.runs
        const matchesSession =
          !!session.id &&
          incoming.runs.length > 0 &&
          incoming.runs.every((item) => item.parentSessionID === session.id)

        if (!matchesSession && previousRuns && previousRuns.length > 0) {
          setStore("byKey", key, reconcile({ ...incoming, runs: previousRuns }))

          return
        }

        if (!session.id && incoming.runs.length > 0) {
          setStore("byKey", key, reconcile({ ...incoming, runs: [] }))

          return
        }

        setStore("byKey", key, reconcile(incoming))
      }

      onCleanup(
        rpc.events.on(
          "changed",
          (event) => {
            if (normalizeDirectory(event.data.directory) !== normalizeDirectory(session.directory)) return
            heard.value = true
            applySnapshot(event.data.snapshot)
          },
          { signal: controller.signal },
        ),
      )

      void rpc
        .snapshot(
          { directory: session.directory, sessionID: session.id || undefined },
          { location: ref, signal: controller.signal },
        )
        .then(
          (snap) => {
            if (!controller.signal.aborted && !heard.value) {
              setStore("byKey", key, reconcile(snap))
            }
          },
          () => undefined,
        )
    },
  )

  const setProjectModel = async (session: MountedSession, input: { agentID: string; model: string }) => {
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Subagent.Definition)

    const updated = await rpc.setModel(
      {
        scope: "project",
        directory: session.directory,
        agentID: input.agentID,
        model: input.model,
      },
      { location: ref },
    )

    const previousRuns = store.byKey[key]?.runs

    setStore(
      "byKey",
      key,
      reconcile(
        updated.runs.length === 0 && previousRuns && previousRuns.length > 0
          ? { ...updated, runs: previousRuns }
          : updated,
      ),
    )
  }

  const setProjectEnabled = async (session: MountedSession, input: { agentID: string; enabled: boolean }) => {
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Subagent.Definition)

    const updated = await rpc.setEnabled(
      {
        directory: session.directory,
        agentID: input.agentID,
        enabled: input.enabled,
      },
      { location: ref },
    )

    const previousRuns = store.byKey[key]?.runs

    setStore(
      "byKey",
      key,
      reconcile(
        updated.runs.length === 0 && previousRuns && previousRuns.length > 0
          ? { ...updated, runs: previousRuns }
          : updated,
      ),
    )
  }

  const setProjectTarget = async (
    session: MountedSession,
    input: { agentID: string; serverKey?: string; serverName?: string; targetDirectory?: string },
  ) => {
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Subagent.Definition)

    const updated = await rpc.setTarget(
      {
        directory: session.directory,
        agentID: input.agentID,
        ...(input.serverKey ? { serverKey: input.serverKey } : {}),
        ...(input.serverName ? { serverName: input.serverName } : {}),
        ...(input.targetDirectory ? { targetDirectory: input.targetDirectory } : {}),
      },
      { location: ref },
    )

    const previousRuns = store.byKey[key]?.runs

    setStore(
      "byKey",
      key,
      reconcile(
        updated.runs.length === 0 && previousRuns && previousRuns.length > 0
          ? { ...updated, runs: previousRuns }
          : updated,
      ),
    )
  }

  ctx.add(
    Command,
    (): Command => {
      const session = ctx.sessions.current()
      const enabled = !!session && isSubagentSession(session)

      return {
        id: "open",
        title: ctx.t("tab.title"),
        group: ctx.t("command.category.view"),
        editable: true,
        enabled,
        run: () => {
          const current = ctx.sessions.current()

          if (!current || !isSubagentSession(current)) return
          openSubagentTab(current)
        },
      }
    },
  )

  ctx.add(
    MenuItem,
    (): MenuItem | undefined => {
      const session = ctx.sessions.current()

      if (!session || !isSubagentSession(session)) return undefined

      return {
        menu: "session.panel",
        id: "open",
        title: ctx.t("tab.title"),
        icon: "branch-out",
        order: 19,
        run: () => openSubagentTab(session),
      }
    },
  )

  const tab: BuiltinPanelTab = {
    id: MAIN_TAB_ID,
    get title() {
      return ctx.t("tab.title")
    },
    label: () => (
      <div class="flex items-center gap-1.5">
        <SubagentTabGlyph />
        <span>{ctx.t("tab.title")}</span>
      </div>
    ),
    group: "subagent",
    dom: {
      tab: "session-side-panel-subagent-tab",
      panel: "session-side-panel-subagent-tabpanel",
    },
  }

  ctx.add(BuiltinPanel, {
    id: MAIN_TAB_ID,
    region: "side",
    closed: () => false as const,
    list: (input) => (isSubagentSession(input.session) && input.open.includes(MAIN_TAB_ID) ? [tab] : []),
    render: (props) => {
      const snap = () => store.byKey[snapshotKey(props.session)]

      return (
        <Suspense>
          <SubagentPanelView
            session={props.session}
            screen={props.screen}
            snapshot={snap}
            onSetModel={(input) => setProjectModel(props.session, input)}
            onSetEnabled={(input) => setProjectEnabled(props.session, input)}
            onSetTarget={(input) => setProjectTarget(props.session, input)}
            onOpenRun={(sessionID, serverKey) =>
              ctx.tabs.open({ server: serverKey ?? props.session.server.id, id: sessionID }, { focus: true })
            }
          />
        </Suspense>
      )
    },
  })
}

export default setup
