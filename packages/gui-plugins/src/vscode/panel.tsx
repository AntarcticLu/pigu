import { createSignal, onCleanup, Show } from "solid-js"
import { AppIcon } from "@opencode/ui/app-icon"
import { Button } from "@opencode/ui/button"
import { Spinner } from "@opencode/ui/spinner"
import { createKeyed, usePanel, usePlugin } from "@opencode/plugin/gui"
import type { VsCodeFileTarget } from "./contract"
import type VsCodeDefinition from "./index"
import { VsCodePane } from "./ipc"

type OpenPanelRequest = {
  binding: string
  directory: string
  serverID?: string
  serverName?: string
  file?: string
  line?: number
  endLine?: number
  theme: "dark" | "light"
}

export default function VsCodePanelView(props: {
  binding: string
  serverKey: string
  serverName?: string
  directory: string
  supported: boolean
  poppedOut: boolean
  consumePendingFile: () => VsCodeFileTarget | undefined
  onPopoutChange: (poppedOut: boolean) => void
  onDock: () => void
  onFocusPopout: () => void
}) {
  const ctx = usePlugin<typeof VsCodeDefinition>()
  const panel = usePanel()
  const pane = ctx.use(VsCodePane)
  const embeds = ctx.embeds

  const [embedID, setEmbedID] = createSignal<string>()
  const [phase, setPhase] = createSignal<"starting" | "downloading" | "loading" | "ready">("starting")
  const [error, setError] = createSignal<{ readonly code: "not_found" | "failed"; readonly message: string }>()
  const [retryNonce, setRetryNonce] = createSignal(0)

  const isRemote = () => props.serverKey !== "local"

  const embedVisible = () => !props.poppedOut && panel.visible() && phase() === "ready" && !error()

  const activeClient = () => {
    const current = pane()

    return current.status === "active" ? current.value : undefined
  }

  createKeyed(
    () => {
      const client = activeClient()
      const dir = props.directory

      if (!client || !dir || !props.supported) return undefined

      return `${props.binding}\u0000${props.serverKey}\u0000${dir}\u0000${retryNonce()}`
    },
    () => {
      const client = activeClient()
      const dir = props.directory
      const currentBinding = props.binding
      const serverKey = props.serverKey
      const serverName = props.serverName

      if (!client || !dir) return
      let cancelled = false
      let heardStatusPhase = false
      let heardError = false
      setEmbedID(undefined)
      setError(undefined)
      setPhase("starting")

      const off = client.on("event", (payload) => {
        if (cancelled || payload.binding !== currentBinding) return

        if (payload.event.type === "status") {
          heardStatusPhase = true
          setError(undefined)
          setPhase(payload.event.phase)

          return
        }

        if (payload.event.type === "popout") {
          props.onPopoutChange(payload.event.poppedOut)

          if (payload.event.embed) setEmbedID(payload.event.embed)

          return
        }

        if (payload.event.type === "error") {
          heardError = true
          setError({ code: payload.event.code, message: payload.event.message })
        }
      })

      const pending = props.consumePendingFile()

      const openPayload: OpenPanelRequest = {
        binding: currentBinding,
        directory: dir,
        theme: ctx.appearance.mode(),
      }

      if (serverKey !== "local") {
        openPayload.serverID = serverKey

        if (serverName) openPayload.serverName = serverName
      }

      if (pending) {
        openPayload.file = pending.path

        if (pending.line !== undefined) openPayload.line = pending.line

        if (pending.endLine !== undefined) openPayload.endLine = pending.endLine
      }

      void client
        .open(openPayload)
        .then((res) => {
          if (cancelled) return
          setEmbedID(res.embed)

          if (!heardStatusPhase || res.phase === "ready") {
            setPhase(res.phase)
          }

          props.onPopoutChange(res.poppedOut)
        })
        .catch((err: Error | string) => {
          if (cancelled || heardError) return
          const msg = err instanceof Error ? err.message : String(err)
          setError({
            code: serverKey === "local" && msg.includes("Visual Studio Code CLI not found") ? "not_found" : "failed",
            message: msg,
          })
        })

      onCleanup(() => {
        cancelled = true
        off()
      })
    },
  )

  const statusText = () => {
    const current = phase()

    if (current === "downloading") return ctx.t("status.downloading")

    if (current === "loading") return ctx.t("status.loading")

    return isRemote() ? ctx.t("status.startingRemote") : ctx.t("status.starting")
  }

  return (
    <div
      id="vscode-panel"
      data-component="vscode-panel"
      data-phase={phase()}
      data-server={props.serverKey}
      data-directory={props.directory}
      data-popped-out={props.poppedOut ? "true" : "false"}
      class="flex size-full min-h-0 flex-1 flex-col overflow-hidden bg-v2-background-bg-base"
    >
      <Show
        when={props.supported}
        fallback={
          <div class="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center">
            <AppIcon id="vscode" class="size-8 opacity-75" />
            <p class="max-w-xs text-[12.5px] text-v2-text-text-muted">{ctx.t("remote.unsupported")}</p>
          </div>
        }
      >
        <embeds.View
          id={embedID()}
          visible={embedVisible()}
          radius={10}
          class="relative flex min-h-0 flex-1 items-center justify-center bg-v2-background-bg-base"
        >
          <Show when={error()}>
            {(err) => (
              <div class="flex max-w-sm flex-col items-center gap-3 p-6 text-center">
                <AppIcon id="vscode" class="size-8 opacity-75" />
                <div class="text-[13px] font-medium text-v2-text-text-base">{ctx.t("error.title")}</div>
                <p class="text-[12px] leading-5 text-v2-text-text-muted">
                  {err().code === "not_found" ? ctx.t("error.notFound") : err().message}
                </p>
                <Button size="small" variant="neutral" onClick={() => setRetryNonce((n) => n + 1)}>
                  {ctx.t("error.retry")}
                </Button>
              </div>
            )}
          </Show>

          <Show when={!error() && props.poppedOut}>
            <div
              data-slot="vscode-popout-placeholder"
              class="flex max-w-xs flex-col items-center gap-3 p-6 text-center"
            >
              <AppIcon id="vscode" class="size-8 opacity-85" />
              <div class="text-[13px] font-medium text-v2-text-text-base">
                {props.serverName ? `${ctx.t("tab.title")} · ${props.serverName}` : ctx.t("popout.title")}
              </div>
              <p class="text-[12px] leading-5 text-v2-text-text-muted">{ctx.t("popout.description")}</p>
              <div class="mt-1 flex items-center gap-2">
                <Button
                  size="small"
                  variant="neutral"
                  data-action="vscode-focus-popout"
                  onClick={props.onFocusPopout}
                >
                  {ctx.t("popout.focus")}
                </Button>
                <Button size="small" variant="ghost" data-action="vscode-dock-back" onClick={props.onDock}>
                  {ctx.t("popout.dock")}
                </Button>
              </div>
            </div>
          </Show>

          <Show when={!error() && !props.poppedOut && phase() !== "ready"}>
            <div class="flex flex-col items-center gap-2.5 p-6 text-center">
              <Spinner class="size-5 text-v2-text-text-muted" />
              <span class="text-[12px] text-v2-text-text-muted">{statusText()}</span>
            </div>
          </Show>
        </embeds.View>
      </Show>
    </div>
  )
}
