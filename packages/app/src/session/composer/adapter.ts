import { Swarm } from "@opencode/schema/swarm"
import { createMemo, type Accessor } from "solid-js"
import type { ActiveComposerAdapter, ComposerControls, ComposerSession } from "@/composer/adapter"
import { resolveSessionCollaborationMode } from "@/composer/collaboration-mode"
import { useComposerState } from "@/composer/persistence"
import { useData } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { createSessionMessageHandoff } from "@/session/handoff"
import { createSwarmSnapshot } from "@/session/swarm-state"
import { useCommand } from "@/shell/commands/command"
import { useWorkspaceLocation } from "@/workspaces/location"
import { useTabs } from "@/shell/tabs/tabs"
import { ServerConnection } from "@/runtime/server/registry"

export function createActiveComposerAdapter(input: {
  sessionID: string
  sessionKey: Accessor<string>
  controls: Accessor<ComposerControls>
  submitted: () => void
  setEditor: (element: HTMLDivElement) => void
  background: NonNullable<ComposerSession["background"]>
}) {
  const id = input.sessionID

  const prompt = useComposerState()
  prompt.current()
  const state = prompt.capture()
  const data = useData()
  const server = useServerSDK()
  const location = useWorkspaceLocation()
  const command = useCommand()

  const tabs = useTabs()

  const preview = tabs.preview()

  const collaborationMode = createMemo(() => {
    const info = data.session.get(id)

    if (!info) {
      const pending = tabs.pendingSession(ServerConnection.key(server.server), id)

      if (pending?.draft.collaborationMode) return pending.draft.collaborationMode
    }

    return resolveSessionCollaborationMode({
      metadata: info?.metadata,
      hasChildren: data.session.list().some((item) => item.parentID === id),
    })
  })

  const isSwarmRoot = createMemo(() => !data.session.get(id)?.parentID && collaborationMode() === "swarm")

  const swarm = createSwarmSnapshot({
    sessionID: () => id,
    directory: () => location().directory,
    enabled: isSwarmRoot,
  })

  const adapter: ActiveComposerAdapter = {
    kind: "active-session",
    state,
    ready: prompt.ready,
    controls: input.controls,
    collaboration: {
      mode: collaborationMode,
      locked: () => true,
      openPanel: () => {
        if (collaborationMode() === "swarm") {
          void command.trigger("swarm.open")

          return
        }

        void command.trigger("subagent.open")
      },
      mentions: () => (isSwarmRoot() ? swarm.mentionTargets() : []),
    },
    working: () => (isSwarmRoot() ? swarm.workingMembers().length > 0 : false) || data.session.status(id) === "running",
    beforeSubmit:
      preview?.server === ServerConnection.key(server.server) &&
      (preview.sessionId === id || preview.sessionId === data.session.root(id))
        ? () => tabs.keepPreview(preview)
        : undefined,
    submitted: input.submitted,
    setEditor: input.setEditor,
    session: () => ({
      id,
      directory: location().directory,
      handoff: createSessionMessageHandoff(input.sessionKey(), id, server.event),
      api: server.api.session,
      data,
      current: () => data.session.get(id),
      admitted: (messageID) => data.session.input.has(id, messageID) || !!data.session.message.get(id, messageID),
      background: input.background,
      post: isSwarmRoot()
        ? async (text: string) => {
            const directory = location().directory
            const ref = directory ? { directory } : undefined
            await server.api.rpc(Swarm.Definition).post(
              { directory, sessionID: id, from: "user", text },
              { location: ref },
            )
          }
        : undefined,
    }),
    interrupt: async () => {
      if (isSwarmRoot()) {
        const directory = location().directory
        const ref = directory ? { directory } : undefined
        await server.api
          .rpc(Swarm.Definition)
          .stopAll({ directory, sessionID: id }, { location: ref })
          .catch(() => undefined)
      }

      await server.api.session
        .interrupt({ sessionID: id, resume: true })
        .then(() => undefined)
        .catch(() => undefined)
    },
  }

  return adapter
}
