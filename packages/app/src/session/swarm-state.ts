import { Swarm } from "@opencode/schema/swarm"
import { createEffect, createMemo, onCleanup, type Accessor } from "solid-js"
import { createStore, reconcile } from "solid-js/store"
import { useServerSDK } from "@/runtime/server/client"

function normalizeDirectory(dir: string | undefined) {
  return (dir ?? "").trim().replace(/[\\/]+$/, "")
}

export function createSwarmSnapshot(input: {
  readonly sessionID: Accessor<string | undefined>
  readonly directory: Accessor<string | undefined>
  readonly enabled: Accessor<boolean>
}) {
  const server = useServerSDK()

  const [state, setState] = createStore<{
    snapshot: Swarm.Snapshot | undefined
    loading: boolean
  }>({
    snapshot: undefined,
    loading: false,
  })

  createEffect(() => {
    if (!input.enabled()) {
      setState({ snapshot: undefined, loading: false })

      return
    }

    const sessionID = input.sessionID()
    const directory = input.directory()

    if (!sessionID) {
      setState({ snapshot: undefined, loading: false })

      return
    }

    // Track server connection state so cold-start connects and reconnects automatically re-fetch & re-subscribe.
    const connected = server.connection.status() === "connected"

    if (state.snapshot?.swarmID !== sessionID) {
      setState({ snapshot: undefined, loading: connected })
    }

    if (!connected) {
      setState("loading", false)

      return
    }

    const ref = directory ? { directory } : undefined
    const rpc = server.api.rpc(Swarm.Definition)
    const controller = new AbortController()
    let heard = false
    setState("loading", true)

    onCleanup(() => controller.abort())

    onCleanup(
      rpc.events.on(
        "changed",
        (event) => {
          if (event.data.swarmID !== sessionID) return

          if (directory && normalizeDirectory(event.data.directory) !== normalizeDirectory(directory)) return
          heard = true
          setState("snapshot", reconcile(event.data.snapshot))
          setState("loading", false)
        },
        { signal: controller.signal },
      ),
    )

    void rpc
      .snapshot({ directory, sessionID }, { location: ref, signal: controller.signal })
      .then(
        (snap) => {
          if (controller.signal.aborted) return

          if (!heard) setState("snapshot", reconcile(snap))
          setState("loading", false)
        },
        () => {
          if (!controller.signal.aborted) setState("loading", false)
        },
      )
  })

  const activeMembers = createMemo(() =>
    (state.snapshot?.members ?? []).filter((member) => member.status !== "killed"),
  )

  const workingMembers = createMemo(() => activeMembers().filter((member) => member.status === "working"))

  const mentionTargets = createMemo(() => [
    "all",
    ...activeMembers().map((member) => member.name),
  ])

  return {
    snapshot: () => state.snapshot,
    loading: () => state.loading,
    activeMembers,
    workingMembers,
    mentionTargets,
  }
}
