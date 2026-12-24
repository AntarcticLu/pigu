import {
  createEffect,
  createMemo,
  createSignal,
  For,
  onCleanup,
  Show,
} from "solid-js"
import type { SessionMessageInfo } from "@opencode/client/promise"
import type { WorkspaceContextItem, WorkspaceSendOptions } from "@opencode/plugin/gui"
import { Markdown } from "@opencode/session-ui/markdown"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Spinner } from "@opencode/ui/spinner"
import { Tooltip } from "@opencode/ui/tooltip"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { usePluginAttachment } from "@/runtime/plugin/host-apis"
import { PluginLinks } from "@/runtime/plugin/render"
import { formatWorkspacePromptContext } from "@/runtime/plugin/workspace-host"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { showToast } from "@/shell/notifications/toast"
import { useLayout } from "@/shell/state/layout"
import { useTabs } from "@/shell/tabs/tabs"
import { SessionPanelFrame } from "@/session/session-frame"
import { WorkspaceContextChips } from "./context-chips"

export function CompanionChatPane(props: {
  workspaceTitle: string
  workspaceId: string
  fullscreen?: boolean
  onClose: () => void
  onOpenContext: (item: WorkspaceContextItem) => void
  registerSend: (fn: (prompt: string, options?: WorkspaceSendOptions) => Promise<void>) => () => void
}) {
  const language = useLanguage()
  const platform = usePlatform()
  const global = useGlobal()
  const servers = useServers()
  const tabs = useTabs()
  const layout = useLayout()
  const attachment = usePluginAttachment()
  const macTrafficLights = () =>
    Boolean(props.fullscreen) && platform.platform === "desktop" && platform.os === "macos" && !platform.windowFullscreen?.()

  const [draft, setDraft] = createSignal("")
  const [sending, setSending] = createSignal(false)
  const [pickerOpen, setPickerOpen] = createSignal(false)

  let scroller: HTMLDivElement | undefined

  const serverEntry = createMemo(() => {
    const list = global.servers.list()
    const conn = list.find(ServerConnection.builtin) ?? list.find((item) => servers.local(item)) ?? list[0]

    if (!conn) return undefined
    const key = ServerConnection.key(conn)
    const ctx = global.serverCtx(key)

    return ctx ? { key, conn, ctx } : undefined
  })

  const recentSessions = createMemo(() => {
    const entry = serverEntry()

    if (!entry) return []

    return entry.ctx.data.session
      .list()
      .filter((item) => !item.parentID && !item.time.archived)
      .toSorted((a, b) => b.time.updated - a.time.updated)
      .slice(0, 20)
  })

  const activeSessionId = createMemo(() => {
    const stored = attachment.workspace.activeSessionId()
    const entry = serverEntry()

    if (stored && entry?.ctx.data.session.get(stored)) return stored

    return recentSessions()[0]?.id
  })

  const activeSession = createMemo(() => {
    const id = activeSessionId()
    const entry = serverEntry()

    if (!id || !entry) return undefined

    return entry.ctx.data.session.get(id)
  })

  const messages = createMemo<readonly SessionMessageInfo[]>(() => {
    const id = activeSessionId()
    const entry = serverEntry()

    if (!id || !entry) return []

    return entry.ctx.data.session.message.list(id)
  })

  const running = createMemo(() => {
    const id = activeSessionId()
    const entry = serverEntry()

    if (!id || !entry) return false

    return entry.ctx.data.session.status(id) === "running"
  })

  // Keep the selected companion session's transcript hydrated.
  createEffect(() => {
    const id = activeSessionId()
    const entry = serverEntry()

    if (!id || !entry) return
    void entry.ctx.data.session.message.sync(id).catch(() => undefined)
  })

  // Auto-scroll smoothly as messages stream in.
  createEffect(() => {
    messages().length
    running()

    if (!scroller) return
    requestAnimationFrame(() => {
      if (scroller) scroller.scrollTop = scroller.scrollHeight
    })
  })

  const defaultDirectory = () => {
    const entry = serverEntry()
    const selected = layout.home.selection().directory

    if (selected) return selected

    return entry?.ctx.projects.last()?.worktree ?? entry?.ctx.projects.list()[0]?.worktree ?? "."
  }

  const sendPrompt = async (text: string, options?: WorkspaceSendOptions) => {
    const trimmed = text.trim()

    if (!trimmed) return
    const entry = serverEntry()

    if (!entry) {
      showToast({
        variant: "error",
        title: language.tr("未连接到本地服务", "No active server connected"),
      })

      return
    }

    setSending(true)
    const contextItems = options?.context ?? attachment.workspace.context()
    const contextBlock = formatWorkspacePromptContext(contextItems)
    const fullText = contextBlock ? `${contextBlock}\n\n${trimmed}` : trimmed

    const targetId = await ensureSession(entry, options?.newSession ? undefined : activeSessionId(), trimmed)

    if (!targetId) {
      setSending(false)

      return
    }

    await entry.ctx.data.session
      .prompt({
        sessionID: targetId,
        delivery: "steer",
        text: fullText,
        metadata: {
          displayText: trimmed,
          workspaceId: props.workspaceId,
        },
      })
      .catch((error: unknown) => {
        showToast({
          variant: "error",
          title: language.tr("发送失败", "Failed to send prompt"),
          description: error instanceof Error ? error.message : String(error),
        })
      })
      .finally(() => setSending(false))
  }

  const ensureSession = async (
    entry: NonNullable<ReturnType<typeof serverEntry>>,
    existingId: string | undefined,
    firstPrompt: string,
  ): Promise<string | undefined> => {
    if (existingId && entry.ctx.data.session.get(existingId)) {
      attachment.workspace.setActiveSessionId(existingId)

      return existingId
    }

    const created = entry.ctx.data.session.create({
      location: { directory: defaultDirectory() },
      title: `${props.workspaceTitle}: ${firstPrompt.slice(0, 42)}`,
    })
    attachment.workspace.setActiveSessionId(created.id)

    return created.request.then(
      () => created.id,
      (error: unknown) => {
        showToast({
          variant: "error",
          title: language.tr("创建会话失败", "Failed to create session"),
          description: error instanceof Error ? error.message : String(error),
        })

        return undefined
      },
    )
  }

  onCleanup(props.registerSend(sendPrompt))

  const submitDraft = async () => {
    const text = draft().trim()

    if (!text || sending()) return
    setDraft("")
    await sendPrompt(text)
  }

  const startNewChat = () => {
    attachment.workspace.setActiveSessionId(undefined)
    setPickerOpen(false)
    const entry = serverEntry()

    if (!entry) return
    const created = entry.ctx.data.session.create({
      location: { directory: defaultDirectory() },
      title: `${props.workspaceTitle} · ${language.tr("新对话", "New chat")}`,
    })
    attachment.workspace.setActiveSessionId(created.id)
    void created.request.catch(() => undefined)
  }

  const openInFullChat = () => {
    const entry = serverEntry()
    const id = activeSessionId()

    if (!entry || !id) {
      attachment.workspace.openChat()

      return
    }

    tabs.select(tabs.addSessionTab({ server: entry.key, sessionId: id }))
  }

  const interrupt = () => {
    const entry = serverEntry()
    const id = activeSessionId()

    if (!entry || !id) return
    void entry.ctx.sdk.api.session.interrupt({ sessionID: id }).catch(() => undefined)
  }

  const paneBody = () => (
      <div data-slot="workspace-companion-pane" class="flex min-h-0 flex-1 flex-col bg-v2-background-bg-base">
        {/* Header */}
        <div
          class="relative flex h-11 shrink-0 items-center justify-between gap-1.5 border-b border-v2-border-border-muted pe-3"
          classList={{
            "ps-[84px] pt-2": macTrafficLights(),
            "ps-3": !macTrafficLights(),
          }}
          data-tauri-drag-region={props.fullscreen ? "" : undefined}
        >
          <div class="flex min-w-0 flex-1 items-center gap-1.5 [app-region:no-drag]">
            <Icon name="speech-bubble" size="small" class="shrink-0 text-v2-icon-icon-muted" />
            <button
              type="button"
              class="flex min-w-0 items-center gap-1 rounded-[6px] px-1.5 py-1 text-[12px] font-medium text-v2-text-text-base transition-colors hover:bg-v2-background-bg-layer-02"
              onClick={() => setPickerOpen((open) => !open)}
            >
              <span class="truncate">
                {activeSession()?.title || language.tr("AI 协同对话", "AI Companion")}
              </span>
              <Icon name="chevron-down" size="small" class="shrink-0 text-v2-icon-icon-muted" />
            </button>
          </div>
          <div class="flex shrink-0 items-center gap-0.5 [app-region:no-drag]">
            <Tooltip value={language.tr("新建对话", "New chat")} placement="bottom">
              <IconButton
                type="button"
                variant="ghost-muted"
                size="small"
                icon={<Icon name="plus" size="small" />}
                aria-label={language.tr("新建对话", "New chat")}
                onClick={startNewChat}
              />
            </Tooltip>
            <Tooltip value={language.tr("在完整对话视图打开", "Open in full Chat")} placement="bottom">
              <IconButton
                type="button"
                variant="ghost-muted"
                size="small"
                icon={<Icon name="arrow-up-right" size="small" />}
                aria-label={language.tr("在完整对话视图打开", "Open in full Chat")}
                onClick={openInFullChat}
              />
            </Tooltip>
            <Show
              when={props.fullscreen}
              fallback={
                <Tooltip value={language.tr("收起为悬浮栏", "Collapse to floating bar")} placement="bottom">
                  <IconButton
                    type="button"
                    variant="ghost-muted"
                    size="small"
                    icon={<Icon name="close" size="small" />}
                    aria-label={language.tr("收起 AI 协同栏", "Collapse AI Companion")}
                    onClick={props.onClose}
                  />
                </Tooltip>
              }
            >
              <button
                type="button"
                data-action="close-fullscreen-companion"
                class="flex h-7 shrink-0 items-center gap-1 rounded-[6px] px-2 text-[12px] font-medium text-v2-text-text-muted hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base focus-visible:outline-none"
                onClick={props.onClose}
              >
                <Icon name="arrow-left" size="small" />
                <span>{language.tr("返回", "Back")}</span>
              </button>
            </Show>
          </div>

          <Show when={pickerOpen()}>
            <div class="absolute inset-x-2 top-11 z-30 flex max-h-64 flex-col gap-0.5 overflow-y-auto rounded-[10px] border border-v2-border-border-base bg-v2-background-bg-base p-1.5 shadow-[var(--v2-elevation-floating)]">
              <button
                type="button"
                class="flex items-center gap-2 rounded-[6px] px-2 py-1.5 text-left text-[12px] font-medium text-v2-text-text-base hover:bg-v2-background-bg-layer-02"
                onClick={startNewChat}
              >
                <Icon name="plus" size="small" class="text-v2-icon-icon-muted" />
                <span>{language.tr("新建对话", "New chat")}</span>
              </button>
              <Show when={recentSessions().length > 0}>
                <div class="my-1 h-px bg-v2-border-border-muted" />
              </Show>
              <For each={recentSessions()}>
                {(item) => (
                  <button
                    type="button"
                    class="flex items-center justify-between gap-2 rounded-[6px] px-2 py-1.5 text-left text-[12px] transition-colors hover:bg-v2-background-bg-layer-02"
                    classList={{
                      "bg-v2-background-bg-layer-02 text-v2-text-text-base font-medium": item.id === activeSessionId(),
                      "text-v2-text-text-muted": item.id !== activeSessionId(),
                    }}
                    onClick={() => {
                      attachment.workspace.setActiveSessionId(item.id)
                      setPickerOpen(false)
                    }}
                  >
                    <span class="truncate">{item.title || item.id}</span>
                  </button>
                )}
              </For>
            </div>
          </Show>
        </div>

        {/* Message stream */}
        <div
          ref={scroller}
          class="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-3 py-3"
        >
          <PluginLinks onSendReply={(reply) => void sendPrompt(reply)}>
            <Show
              when={messages().some((item) => item.type === "user" || item.type === "assistant")}
              fallback={
                <div class="flex flex-1 flex-col items-center justify-center gap-2 px-4 py-10 text-center">
                  <div class="flex size-9 items-center justify-center rounded-[10px] border border-v2-border-border-muted bg-v2-background-bg-layer-01">
                    <Icon name="speech-bubble" class="text-v2-icon-icon-muted" />
                  </div>
                  <p class="m-0 text-[13px] font-medium text-v2-text-text-base">
                    {language.tr("AI 协同助手已就绪", "AI Companion Ready")}
                  </p>
                  <p class="m-0 max-w-[260px] text-[12px] leading-5 text-v2-text-text-muted">
                    {language.tr(
                      "在左侧工作区选中对象或视图后，上下文会自动附着在下方输入框中；所有对话自动同步到「对话」历史。",
                      "Select items in the workspace to attach live context automatically. All turns sync to Chats history.",
                    )}
                  </p>
                </div>
              }
            >
              <For each={messages()}>
                {(message) => <CompanionMessageRow message={message} />}
              </For>
            </Show>
          </PluginLinks>

          <Show when={running()}>
            <div class="flex items-center gap-2 px-1 text-[12px] text-v2-text-text-muted">
              <Spinner class="size-3.5" />
              <span>{language.tr("思考与执行中...", "Thinking & working...")}</span>
            </div>
          </Show>
        </div>

        {/* Composer footer */}
        <div class="shrink-0 border-t border-v2-border-border-muted bg-v2-background-bg-base p-2.5">
          <div class="flex flex-col gap-2 rounded-[10px] border border-v2-border-border-base bg-v2-background-bg-layer-01 p-2">
            <WorkspaceContextChips
              items={attachment.workspace.context()}
              onRemove={(id) => attachment.workspace.removeContext(id)}
              onOpen={props.onOpenContext}
            />
            <textarea
              rows={2}
              value={draft()}
              onInput={(event) => setDraft(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
                  event.preventDefault()
                  void submitDraft()
                }
              }}
              placeholder={language.tr(
                "输入指令，Enter 发送，Shift+Enter 换行...",
                "Ask AI... Enter to send, Shift+Enter for newline",
              )}
              class="max-h-32 w-full resize-none bg-transparent text-[13px] leading-5 text-v2-text-text-base placeholder:text-v2-text-text-faint focus:outline-none"
            />
            <div class="flex items-center justify-between gap-2">
              <span class="truncate text-[11px] text-v2-text-text-faint">
                {attachment.workspace.context().length > 0
                  ? language.tr(
                      `已关联 ${attachment.workspace.context().length} 项工作区上下文`,
                      `${attachment.workspace.context().length} workspace context item(s)`,
                    )
                  : language.tr("对话将自动保存到历史", "Synced with Chats history")}
              </span>
              <div class="flex items-center gap-1">
                <Show
                  when={running()}
                  fallback={
                    <button
                      type="button"
                      data-action="companion-send"
                      disabled={!draft().trim() || sending()}
                      class="flex size-7 items-center justify-center rounded-[7px] bg-v2-text-text-base text-v2-background-bg-base transition-opacity disabled:opacity-35"
                      aria-label={language.tr("发送", "Send")}
                      onClick={() => void submitDraft()}
                    >
                      <Icon name="arrow-up" size="small" />
                    </button>
                  }
                >
                  <button
                    type="button"
                    data-action="companion-stop"
                    class="flex size-7 items-center justify-center rounded-[7px] bg-v2-background-bg-layer-02 text-v2-text-text-base hover:bg-v2-border-border-base"
                    aria-label={language.tr("停止", "Stop")}
                    onClick={interrupt}
                  >
                    <Icon name="stop" size="small" />
                  </button>
                </Show>
              </div>
            </div>
          </div>
        </div>
      </div>
  )

  return (
    <Show when={props.fullscreen} fallback={<SessionPanelFrame raised>{paneBody()}</SessionPanelFrame>}>
      {paneBody()}
    </Show>
  )
}

function CompanionMessageRow(props: { message: SessionMessageInfo }) {
  if (props.message.type === "user") {
    const metadata = props.message.metadata as Record<string, unknown> | undefined
    const displayText =
      typeof metadata?.displayText === "string" && metadata.displayText.trim()
        ? metadata.displayText
        : props.message.text

    return (
      <div class="flex justify-end">
        <div class="max-w-[90%] rounded-[10px] bg-v2-background-bg-layer-02 px-3 py-2 text-[13px] leading-5 text-v2-text-text-base whitespace-pre-wrap break-words">
          {displayText}
        </div>
      </div>
    )
  }

  if (props.message.type !== "assistant") return null
  const assistant = props.message

  const textParts = () =>
    assistant.content.flatMap((part) => (part.type === "text" && part.text.trim() ? [part.text] : []))

  const toolParts = () => assistant.content.flatMap((part) => (part.type === "tool" ? [part] : []))

  return (
    <Show when={textParts().length > 0 || toolParts().length > 0}>
      <div class="flex flex-col gap-1.5 text-[13px] leading-5 text-v2-text-text-base">
        <Show when={toolParts().length > 0}>
          <div class="flex flex-wrap items-center gap-1">
            <For each={toolParts()}>
              {(tool) => (
                <span class="inline-flex items-center gap-1 rounded-[5px] border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-1.5 py-0.5 text-[11px] text-v2-text-text-muted">
                  <Icon
                    name={tool.state.status === "error" ? "circle-exclamation" : tool.state.status === "completed" ? "check-small" : "console"}
                    size="small"
                  />
                  <span>{tool.name}</span>
                </span>
              )}
            </For>
          </div>
        </Show>
        <For each={textParts()}>
          {(chunk) => (
            <div class="min-w-0 break-words">
              <Markdown text={chunk} />
            </div>
          )}
        </For>
      </div>
    </Show>
  )
}
