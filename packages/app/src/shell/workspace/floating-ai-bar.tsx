import { createSignal, Show } from "solid-js"
import type { WorkspaceContextItem } from "@opencode/plugin/gui"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { useLanguage } from "@/runtime/i18n/language"
import { WorkspaceContextChips } from "./context-chips"

export function FloatingAiBar(props: {
  workspaceTitle: string
  contextItems: readonly WorkspaceContextItem[]
  onRemoveContext: (id: string) => void
  onOpenContext: (item: WorkspaceContextItem) => void
  onSend: (prompt: string) => Promise<void>
  onExpand: () => void
}) {
  const language = useLanguage()
  const [draft, setDraft] = createSignal("")
  const [sending, setSending] = createSignal(false)

  const submit = async () => {
    const text = draft().trim()

    if (!text || sending()) return
    setSending(true)
    setDraft("")
    await props.onSend(text).finally(() => setSending(false))
  }

  return (
    <div
      data-slot="workspace-floating-ai-bar"
      class="pointer-events-none absolute inset-x-0 bottom-4 z-20 flex justify-center px-4"
    >
      <div class="pointer-events-auto flex w-full max-w-[640px] flex-col gap-2 rounded-[14px] border border-v2-border-border-base bg-v2-background-bg-base/95 px-3 py-2.5 shadow-[var(--v2-elevation-floating)] backdrop-blur-md">
        <Show when={props.contextItems.length > 0}>
          <WorkspaceContextChips
            items={props.contextItems}
            onRemove={props.onRemoveContext}
            onOpen={props.onOpenContext}
          />
        </Show>
        <div class="flex items-center gap-2">
          <Icon name="speech-bubble" size="small" class="shrink-0 text-v2-icon-icon-muted" />
          <input
            type="text"
            value={draft()}
            onInput={(event) => setDraft(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
                event.preventDefault()
                void submit()
              }
            }}
            placeholder={
              props.contextItems.length > 0
                ? language.tr(
                    `向 AI 提问（已关联 ${props.contextItems.length} 项上下文）...`,
                    `Ask AI (${props.contextItems.length} context item${props.contextItems.length > 1 ? "s" : ""} attached)...`,
                  )
                : language.tr(
                    `在「${props.workspaceTitle}」中向 AI 提问...`,
                    `Ask AI about ${props.workspaceTitle}...`,
                  )
            }
            class="min-w-0 flex-1 bg-transparent text-[13px] leading-5 text-v2-text-text-base placeholder:text-v2-text-text-faint focus:outline-none"
          />
          <Tooltip value={language.tr("展开右侧 AI 协同栏", "Expand AI Companion Pane")} placement="top">
            <button
              type="button"
              data-action="expand-companion-ai"
              class="flex size-7 shrink-0 items-center justify-center rounded-[7px] text-v2-icon-icon-muted transition-colors hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base"
              aria-label={language.tr("展开 AI 协同栏", "Expand AI Companion")}
              onClick={props.onExpand}
            >
              <Icon name="layout-right" size="small" />
            </button>
          </Tooltip>
          <button
            type="button"
            data-action="floating-ai-send"
            disabled={!draft().trim() || sending()}
            class="flex size-7 shrink-0 items-center justify-center rounded-[7px] bg-v2-text-text-base text-v2-background-bg-base transition-opacity disabled:opacity-35"
            aria-label={language.tr("发送", "Send")}
            onClick={() => void submit()}
          >
            <Icon name="arrow-up" size="small" />
          </button>
        </div>
      </div>
    </div>
  )
}
