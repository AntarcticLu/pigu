import { Swarm } from "@opencode/schema/swarm"
import { batch, lazy, onCleanup, Suspense } from "solid-js"
import { createStore, reconcile } from "solid-js/store"
import { Command, createKeyed, MenuItem, type MountedSession, type Plugin, type SessionRef } from "@opencode/plugin/gui"
import { builtinContext, BuiltinPanel, onIdle, type BuiltinPanelTab } from "@opencode/plugin/gui/builtin"
import type SwarmPluginDefinition from "./index"

const MAIN_TAB_ID = "main"

function normalizeDirectory(dir: string | undefined) {
  return (dir ?? "").trim().replace(/[\\/]+$/, "")
}

function SwarmTabGlyph() {
  return (
    <svg data-slot="icon-svg" width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
      <path
        d="M5.55 3.65H10.45M5.55 12.35H10.45M3.65 5.55V10.45M12.35 5.55V10.45M5.3 5.3L10.7 10.7M10.7 5.3L5.3 10.7"
        stroke="currentColor"
        stroke-width="1.15"
        stroke-linecap="round"
      />
      <rect x="1.75" y="1.75" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
      <rect x="10.45" y="1.75" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
      <rect x="1.75" y="10.45" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
      <rect x="10.45" y="10.45" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
    </svg>
  )
}

const setup: Plugin.Setup<typeof SwarmPluginDefinition> = (ctx) => {
  const builtin = builtinContext(ctx)
  const SwarmPanelView = lazy(() => import("./panel"))
  onCleanup(onIdle(() => void SwarmPanelView.preload()))

  const [store, setStore] = createStore<{
    byKey: Record<string, Swarm.Snapshot | undefined>
  }>({
    byKey: {},
  })

  const autoOpened = new Set<string>()
  const tabKey = `${ctx.id}:${MAIN_TAB_ID}`

  const isSwarmSession = (session: SessionRef) => builtin.layout.collaborationMode(session) === "swarm"

  const snapshotKey = (session: Pick<MountedSession, "id" | "tab" | "server" | "directory">) =>
    `${session.server.id}\u0000${session.directory}\u0000${session.id || session.tab}`

  const resolvedSwarmID = (session: MountedSession): string | undefined => {
    const cached = store.byKey[snapshotKey(session)]?.swarmID

    if (cached) return cached

    return session.id || undefined
  }

  const openSwarmTab = (session: MountedSession) => {
    if (!isSwarmSession(session)) return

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

      return `${session.key}\u0000${isSwarmSession(session) ? "swarm" : "other"}`
    },
    () => {
      const session = ctx.sessions.current()

      if (!session) return

      if (isSwarmSession(session)) {
        if (autoOpened.has(session.key)) return
        autoOpened.add(session.key)
        openSwarmTab(session)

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

      if (!session || !session.server.connected || !isSwarmSession(session)) return undefined

      return snapshotKey(session)
    },
    () => {
      const session = ctx.sessions.current()

      if (!session || !isSwarmSession(session)) return
      const key = snapshotKey(session)
      const ref = session.directory ? { directory: session.directory } : undefined
      const rpc = session.server.client.rpc(Swarm.Definition)
      const controller = new AbortController()
      const heard = { value: false }
      let knownSwarmID = store.byKey[key]?.swarmID || session.id
      onCleanup(() => controller.abort())

      void Promise.all([
        session.server.data.location.provider.sync(ref).catch(() => undefined),
        session.server.data.location.model.sync(ref).catch(() => undefined),
      ])

      onCleanup(
        rpc.events.on(
          "changed",
          (event) => {
            const matchesSession = session.id
              ? event.data.swarmID === (knownSwarmID || session.id)
              : event.data.swarmID === "" &&
                normalizeDirectory(event.data.directory) === normalizeDirectory(session.directory)

            if (!matchesSession) return

            heard.value = true
            setStore("byKey", key, reconcile(event.data.snapshot))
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
            if (controller.signal.aborted) return

            if (snap.swarmID) knownSwarmID = snap.swarmID

            if (!heard.value) {
              setStore("byKey", key, reconcile(snap))
            }
          },
          () => undefined,
        )
    },
  )

  const removeMember = async (session: MountedSession, name: string) => {
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Swarm.Definition)

    const updated = await rpc.removeMember(
      {
        directory: session.directory,
        sessionID: resolvedSwarmID(session),
        name,
      },
      { location: ref },
    )

    setStore("byKey", key, reconcile(updated))
  }

  const setMemberModel = async (session: MountedSession, input: { name: string; model: string }) => {
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Swarm.Definition)

    const updated = await rpc.setMemberModel(
      {
        directory: session.directory,
        sessionID: resolvedSwarmID(session),
        name: input.name,
        model: input.model,
      },
      { location: ref },
    )

    setStore("byKey", key, reconcile(updated))
  }

  const setMemberWorkspace = async (
    session: MountedSession,
    input: { name: string; workspace: Swarm.WorkspaceMode },
  ) => {
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Swarm.Definition)

    const updated = await rpc.setMemberWorkspace(
      {
        directory: session.directory,
        sessionID: resolvedSwarmID(session),
        name: input.name,
        workspace: input.workspace,
      },
      { location: ref },
    )

    setStore("byKey", key, reconcile(updated))
  }

  const setMemberTarget = async (
    session: MountedSession,
    input: { name: string; serverKey?: string; serverName?: string; targetDirectory?: string },
  ) => {
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Swarm.Definition)

    const updated = await rpc.setMemberTarget(
      {
        directory: session.directory,
        sessionID: resolvedSwarmID(session),
        name: input.name,
        serverKey: input.serverKey,
        serverName: input.serverName,
        targetDirectory: input.targetDirectory,
      },
      { location: ref },
    )

    setStore("byKey", key, reconcile(updated))
  }

  const stopAll = async (session: MountedSession) => {
    const targetID = resolvedSwarmID(session)

    if (!targetID) return
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Swarm.Definition)
    const updated = await rpc.stopAll({ directory: session.directory, sessionID: targetID }, { location: ref })
    setStore("byKey", key, reconcile(updated))
  }

  const mergeWorktree = async (session: MountedSession, name: string) => {
    const targetID = resolvedSwarmID(session)

    if (!targetID) return { ok: false, message: "No active Swarm session." }
    const key = snapshotKey(session)
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Swarm.Definition)

    const res = await rpc.mergeWorktree(
      { directory: session.directory, sessionID: targetID, name },
      { location: ref },
    )

    setStore("byKey", key, reconcile(res.snapshot))

    return { ok: res.ok, message: res.message }
  }

  const worktreeDiff = async (
    session: MountedSession,
    name: string,
  ): Promise<{ diff: string; files: readonly string[] }> => {
    const targetID = resolvedSwarmID(session)

    if (!targetID) return { diff: "", files: [] }
    const ref = session.directory ? { directory: session.directory } : undefined
    const rpc = session.server.client.rpc(Swarm.Definition)

    return rpc.worktreeDiff({ directory: session.directory, sessionID: targetID, name }, { location: ref })
  }

  ctx.add(
    Command,
    (): Command => {
      const session = ctx.sessions.current()
      const enabled = !!session && isSwarmSession(session)

      return {
        id: "open",
        title: ctx.t("tab.title"),
        group: ctx.t("command.category.view"),
        editable: true,
        enabled,
        run: () => {
          const current = ctx.sessions.current()

          if (!current || !isSwarmSession(current)) return
          openSwarmTab(current)
        },
      }
    },
  )

  ctx.add(
    MenuItem,
    (): MenuItem | undefined => {
      const session = ctx.sessions.current()

      if (!session || !isSwarmSession(session)) return undefined

      return {
        menu: "session.panel",
        id: "open",
        title: ctx.t("tab.title"),
        icon: "branch-out",
        order: 20,
        run: () => openSwarmTab(session),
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
        <SwarmTabGlyph />
        <span>{ctx.t("tab.title")}</span>
      </div>
    ),
    group: "swarm",
    dom: {
      tab: "session-side-panel-swarm-tab",
      panel: "session-side-panel-swarm-tabpanel",
    },
  }

  ctx.add(BuiltinPanel, {
    id: MAIN_TAB_ID,
    region: "side",
    closed: () => false as const,
    list: (input) => (isSwarmSession(input.session) && input.open.includes(MAIN_TAB_ID) ? [tab] : []),
    render: (props) => {
      const snap = () => store.byKey[snapshotKey(props.session)]

      return (
        <Suspense>
          <SwarmPanelView
            session={props.session}
            screen={props.screen}
            snapshot={snap}
            onRemoveMember={(name) => removeMember(props.session, name)}
            onSetMemberModel={(input) => setMemberModel(props.session, input)}
            onSetMemberWorkspace={(input) => setMemberWorkspace(props.session, input)}
            onSetMemberTarget={(input) => setMemberTarget(props.session, input)}
            onStopAll={() => stopAll(props.session)}
            onMergeWorktree={(name) => mergeWorktree(props.session, name)}
            onWorktreeDiff={(name) => worktreeDiff(props.session, name)}
            onOpenSession={(sessionID, serverKey) =>
              ctx.tabs.open({ server: serverKey ?? props.session.server.id, id: sessionID }, { focus: true })
            }
          />
        </Suspense>
      )
    },
  })
}

export default setup
