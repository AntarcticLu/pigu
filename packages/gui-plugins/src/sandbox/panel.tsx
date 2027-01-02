// oxlint-disable-next-line no-restricted-imports -- synchronizes sandbox file editor content and preview reloads when active file changes
import { createEffect, createMemo, createSignal, ErrorBoundary, lazy, onCleanup, Show, Suspense } from "solid-js"
import { makeEventListener } from "@solid-primitives/event-listener"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Tooltip } from "@opencode/ui/tooltip"
import { showToast } from "@opencode/ui/toast"
import { usePlugin, type MountedSession, type SessionScreen } from "@opencode/plugin/gui"
import type { Sandbox } from "@opencode/schema/sandbox"
import { uuid } from "@opencode/util/uuid"
import type SandboxDefinition from "./index"
import { buildSandboxDocument } from "./runtime"

const CodeEditor = lazy(() => import("../shared/code-editor"))

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

export default function SandboxPanelView(props: {
  session: MountedSession
  screen: SessionScreen
  item: () => Sandbox.Item | undefined
  onSaveCode?: (item: Sandbox.Item, nextCode: string) => Promise<void> | void
  onDelete: (id: string) => void
}) {
  const ctx = usePlugin<typeof SandboxDefinition>()
  const [mode, setMode] = createSignal<"preview" | "source">("preview")
  const [reloadNonce, setReloadNonce] = createSignal(0)
  const [errorRecord, setErrorRecord] = createSignal<{ readonly token: string; readonly message: string }>()
  const [draft, setDraft] = createSignal<{ readonly id: string; readonly base: string; readonly code: string }>()
  const [saving, setSaving] = createSignal(false)

  // Keep draft synced when switching sandbox items or receiving fresh external code while clean.
  createEffect(() => {
    const current = props.item()

    if (!current) {
      setDraft(undefined)

      return
    }

    setDraft((prev) => {
      if (!prev || prev.id !== current.id) {
        return { id: current.id, base: current.code, code: current.code }
      }

      if (prev.code === prev.base && prev.base !== current.code) {
        return { id: current.id, base: current.code, code: current.code }
      }

      return prev
    })
  })

  const currentCode = () => draft()?.code ?? props.item()?.code ?? ""
  const dirty = () => {
    const current = props.item()
    const state = draft()

    return Boolean(current && state && state.id === current.id && state.code !== current.code)
  }

  const saveSource = async (switchToPreview = false) => {
    const current = props.item()
    const state = draft()

    if (!current || !state || state.id !== current.id || saving()) return

    if (state.code === current.code) {
      if (switchToPreview) setMode("preview")

      return
    }

    setSaving(true)
    const nextCode = state.code
    await Promise.resolve(props.onSaveCode?.(current, nextCode))
      .then(() => {
        setDraft({ id: current.id, base: nextCode, code: nextCode })
        setReloadNonce((n) => n + 1)

        if (switchToPreview) {
          setMode("preview")

          return
        }

        showToast({ variant: "success", title: ctx.t("view.saved") })
      })
      .finally(() => setSaving(false))
  }

  const toggleMode = () => {
    if (mode() === "source") {
      if (dirty()) {
        void saveSource(true)

        return
      }

      setMode("preview")

      return
    }

    setMode("source")
  }

  const frameToken = createMemo(() => {
    const current = props.item()
    const rev = reloadNonce()
    return current ? `${current.id}:${current.updatedAt}:${rev}:${uuid().slice(0, 8)}` : ""
  })

  const runtimeError = () => {
    const record = errorRecord()
    return record?.token === frameToken() ? record.message : undefined
  }

  makeEventListener(window, "message", (event: MessageEvent) => {
    const data = event.data
    if (!isRecord(data)) return
    const currentToken = frameToken()
    if (data.source !== "pigu-sandbox" || data.token !== currentToken) return
    if (data.kind === "error" && typeof data.message === "string" && data.message.trim()) {
      setErrorRecord({ token: currentToken, message: data.message.trim().slice(0, 2_000) })
    }
  })

  const blobUrl = createMemo(() => {
    const current = props.item()
    const token = frameToken()
    if (!current || !token) return undefined
    const html = buildSandboxDocument(current, token)
    const url = URL.createObjectURL(new Blob([html], { type: "text/html;charset=utf-8" }))
    onCleanup(() => URL.revokeObjectURL(url))
    return url
  })

  const copyCode = () => {
    const current = props.item()
    if (!current) return
    void ctx.system
      .copy(currentCode())
      .then(() => {
        if (!ctx.signal.aborted) showToast({ variant: "success", title: ctx.t("common.copied") })
      })
      .catch(() => {
        if (!ctx.signal.aborted) showToast({ variant: "error", title: ctx.t("common.requestFailed") })
      })
  }

  const downloadHtml = () => {
    const current = props.item()
    if (!current) return
    const safeBase = current.title
      .trim()
      .replace(/[^a-zA-Z0-9\u4e00-\u9fa5_-]+/g, "-")
      .replace(/^-+|-+$/g, "") || "sandbox-preview"
    const html = buildSandboxDocument(current, "standalone")
    void ctx.system.save({ name: `${safeBase}.html`, content: html }).catch(() => {
      if (!ctx.signal.aborted) showToast({ variant: "error", title: ctx.t("common.requestFailed") })
    })
  }

  const quoteErrorToComposer = () => {
    const err = runtimeError()
    const current = props.item()
    if (!err || !current) return
    const commentID = uuid()
    const text = `[${current.title} (${current.id}, ${current.language}) 沙盒运行报错]\n${err}`
    props.screen.composer.attach({
      type: "quote",
      commentID,
      text,
      source: {
        label: ctx.t("quote.label"),
        icon: "flask",
        subject: current.title,
      },
    })
    props.screen.composer.focus(commentID)
  }

  return (
    <Show
      when={props.item()}
      fallback={
        <div class="flex size-full flex-1 flex-col items-center justify-center gap-3 p-8 text-center">
          <div class="flex size-10 items-center justify-center rounded-lg bg-surface-raised-base text-icon-weak">
            <Icon name="flask" size="normal" />
          </div>
          <div class="text-14-medium text-text-strong">{ctx.t("empty.title")}</div>
          <div class="max-w-xs text-13-regular text-text-weak">{ctx.t("empty.description")}</div>
        </div>
      }
    >
      {(current) => (
        <div data-slot="sandbox-panel" class="flex size-full min-h-0 flex-1 flex-col overflow-hidden">
          <div class="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border-weak-base px-3">
            <div class="flex min-w-0 items-center gap-2">
              <Icon name="flask" size="small" class="shrink-0 text-icon-weak" />
              <span class="truncate text-13-medium text-text-strong" title={current().title}>
                {current().title}
              </span>
              <span class="shrink-0 rounded bg-surface-raised-base px-1.5 py-0.5 font-mono text-11-regular uppercase text-text-weak">
                {current().language}
              </span>
              <Show when={dirty()}>
                <span class="inline-flex shrink-0 items-center gap-1 rounded bg-surface-raised-base px-1.5 py-0.5 text-11-regular text-text-weak">
                  <span class="size-1.5 rounded-full bg-[var(--v2-state-fg-info,#3b82f6)]" aria-hidden="true" />
                  {ctx.t("view.unsaved")}
                </span>
              </Show>
            </div>
            <div class="flex shrink-0 items-center gap-0.5">
              <Show when={mode() === "source" && dirty()}>
                <Tooltip value={ctx.t("view.resetSource")}>
                  <IconButton
                    variant="ghost-muted"
                    size="normal"
                    aria-label={ctx.t("view.resetSource")}
                    onClick={() => setDraft({ id: current().id, base: current().code, code: current().code })}
                    icon={<Icon name="outline-undo" size="small" />}
                  />
                </Tooltip>
                <Button
                  size="small"
                  variant="contrast"
                  disabled={saving()}
                  data-slot="sandbox-apply-preview"
                  onClick={() => void saveSource(true)}
                >
                  <Icon name="check" size="small" />
                  <span>{ctx.t("view.applyPreview")}</span>
                </Button>
              </Show>
              <Tooltip value={ctx.t(mode() === "preview" ? "view.viewSource" : "view.viewPreview")}>
                <IconButton
                  variant="ghost-muted"
                  size="normal"
                  aria-label={ctx.t(mode() === "preview" ? "view.viewSource" : "view.viewPreview")}
                  onClick={toggleMode}
                  icon={<Icon name={mode() === "preview" ? "outline-code-brackets" : "outline-eye"} size="small" />}
                />
              </Tooltip>
              <Tooltip value={ctx.t("view.reload")}>
                <IconButton
                  variant="ghost-muted"
                  size="normal"
                  aria-label={ctx.t("view.reload")}
                  onClick={() => {
                    setMode("preview")
                    setReloadNonce((n) => n + 1)
                  }}
                  icon={<Icon name="refresh" size="small" />}
                />
              </Tooltip>
              <Tooltip value={ctx.t("view.copy")}>
                <IconButton
                  variant="ghost-muted"
                  size="normal"
                  aria-label={ctx.t("view.copy")}
                  onClick={copyCode}
                  icon={<Icon name="outline-copy" size="small" />}
                />
              </Tooltip>
              <Tooltip value={ctx.t("view.download")}>
                <IconButton
                  variant="ghost-muted"
                  size="normal"
                  aria-label={ctx.t("view.download")}
                  onClick={downloadHtml}
                  icon={<Icon name="download" size="small" />}
                />
              </Tooltip>
              <Tooltip value={ctx.t("view.delete")}>
                <IconButton
                  variant="ghost-muted"
                  size="normal"
                  aria-label={ctx.t("view.delete")}
                  onClick={() => props.onDelete(current().id)}
                  icon={<Icon name="outline-trash" size="small" />}
                />
              </Tooltip>
            </div>
          </div>

          <Show
            when={mode() === "preview"}
            fallback={
              <div class="min-h-0 flex-1 overflow-hidden">
                <ErrorBoundary
                  fallback={(err, reset) => (
                    <div class="flex flex-col items-start gap-2 px-6 py-4 text-13-regular text-text-weak">
                      <div>{err instanceof Error ? err.message : ctx.t("common.requestFailed")}</div>
                      <Button size="small" variant="outline" onClick={reset}>
                        {ctx.t("view.reload")}
                      </Button>
                    </div>
                  )}
                >
                  <Suspense fallback={<div class="px-6 py-4 text-text-weak">{ctx.t("common.loading")}…</div>}>
                    <CodeEditor
                      value={currentCode()}
                      pathOrLanguage={current().language}
                      autoFocus
                      onChange={(nextCode) =>
                        setDraft((prev) => ({
                          id: current().id,
                          base: prev?.id === current().id ? prev.base : current().code,
                          code: nextCode,
                        }))
                      }
                      onSave={() => void saveSource(false)}
                      onToggleMode={toggleMode}
                    />
                  </Suspense>
                </ErrorBoundary>
              </div>
            }
          >
            <div class="flex min-h-0 w-full flex-1 flex-col overflow-hidden bg-white">
              <div data-slot="sandbox-preview-frame" class="relative min-h-0 w-full flex-1 overflow-hidden">
                <Show when={blobUrl()} keyed>
                  {(src) => (
                    <iframe
                      class="absolute inset-0 block size-full border-0 bg-white"
                      title={current().title}
                      src={src}
                      sandbox="allow-scripts allow-popups allow-forms allow-modals allow-downloads"
                      referrerPolicy="no-referrer"
                    />
                  )}
                </Show>
              </div>

              <Show when={runtimeError()}>
                {(err) => (
                  <div class="flex max-h-44 shrink-0 flex-col gap-2 border-t border-border-weak-base bg-surface-raised-base p-3">
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex items-center gap-1.5 text-12-medium text-text-strong">
                        <Icon name="circle-exclamation" size="small" />
                        <span>{ctx.t("error.title")}</span>
                      </div>
                      <div class="flex items-center gap-1.5">
                        <Button size="small" variant="outline" onClick={quoteErrorToComposer}>
                          {ctx.t("error.quote")}
                        </Button>
                        <Button size="small" variant="ghost" onClick={() => setErrorRecord(undefined)}>
                          {ctx.t("error.dismiss")}
                        </Button>
                      </div>
                    </div>
                    <pre class="max-h-24 overflow-auto whitespace-pre-wrap font-mono text-11-regular text-text-weak">
                      {err()}
                    </pre>
                  </div>
                )}
              </Show>
            </div>
          </Show>
        </div>
      )}
    </Show>
  )
}
