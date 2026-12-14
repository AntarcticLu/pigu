import { Swarm } from "@opencode/schema/swarm"
import { Markdown } from "@opencode/session-ui/markdown"
import { Spinner } from "@opencode/ui/spinner"
import { createEffect, createMemo, For, onCleanup, Show, type Accessor } from "solid-js"
import { CollaborationModeIcon } from "@/composer/collaboration-mode"
import { useLanguage } from "@/runtime/i18n/language"
import { createSwarmSnapshot } from "./swarm-state"

function formatTime(ms: number, locale: string) {
  return new Intl.DateTimeFormat(locale, { hour: "2-digit", minute: "2-digit" }).format(new Date(ms))
}

function splitMentionSegments(text: string, knownNames: ReadonlySet<string>) {
  const segments: Array<{ readonly text: string; readonly mention: boolean }> = []
  const pattern = /(?:^|[^\w/@.])(@[a-z0-9][a-z0-9_-]{0,23})(?![\w/.:-])/gi
  let cursor = 0

  for (const match of text.matchAll(pattern)) {
    const full = match[0]
    const token = match[1]
    const matchIndex = match.index ?? -1

    if (!token || matchIndex < 0) continue
    const tokenOffset = full.length - token.length
    const index = matchIndex + tokenOffset
    const name = token.slice(1).toLowerCase()

    if (!knownNames.has(name)) continue

    if (index > cursor) {
      segments.push({ text: text.slice(cursor, index), mention: false })
    }

    segments.push({ text: token, mention: true })
    cursor = index + token.length
  }

  if (cursor < text.length) {
    segments.push({ text: text.slice(cursor), mention: false })
  }

  return segments.length > 0 ? segments : [{ text, mention: false }]
}

export function SwarmGroupChat(props: {
  readonly sessionID: Accessor<string | undefined>
  readonly directory: Accessor<string | undefined>
  readonly title: Accessor<string | undefined>
  readonly hideHeader?: boolean
  readonly reserveReviewToggle: boolean
  readonly bottomInset?: number
  readonly registerHeaderGap?: (gap: HTMLElement) => () => void
}) {
  const language = useLanguage()

  const swarm = createSwarmSnapshot({
    sessionID: props.sessionID,
    directory: props.directory,
    enabled: () => Boolean(props.sessionID()),
  })

  let scroller: HTMLDivElement | undefined
  let pinnedToBottom = true

  const knownMentionNames = createMemo(() => {
    const names = new Set<string>(["all", Swarm.LEADER_NAME])

    for (const member of swarm.activeMembers()) {
      names.add(member.name.toLowerCase())
    }

    return names
  })

  const messages = createMemo(() => swarm.snapshot()?.messages ?? [])
  const workingMembers = swarm.workingMembers
  const activeMembers = swarm.activeMembers

  const headerTitle = createMemo(
    () => swarm.snapshot()?.title || props.title() || language.tr("Team 群聊", "Team Group Chat"),
  )

  const handleScroll = () => {
    if (!scroller) return
    const distance = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight
    pinnedToBottom = distance < 72
  }

  createEffect(() => {
    props.sessionID()
    pinnedToBottom = true
  })

  createEffect(() => {
    props.sessionID()
    messages().length
    workingMembers().length
    const inset = props.bottomInset
    void inset

    if (!pinnedToBottom) return
    let raf2: number | undefined
    const raf1 = requestAnimationFrame(() => {
      raf2 = requestAnimationFrame(() => {
        if (!scroller || !pinnedToBottom) return
        scroller.scrollTop = scroller.scrollHeight
      })
    })
    onCleanup(() => {
      cancelAnimationFrame(raf1)

      if (raf2 !== undefined) cancelAnimationFrame(raf2)
    })
  })

  const workingSummary = createMemo(() => {
    const items = workingMembers().map((member) => {
      const runningTool = [...member.tools].reverse().find((tool) => tool.status === "running")

      return runningTool ? `${member.name} (${runningTool.name})` : member.name
    })

    if (items.length === 0) return ""

    return language.tr(`${items.join("、")} 正在处理中...`, `${items.join(", ")} working...`)
  })

  return (
    <div data-component="swarm-group-chat" class="flex h-full min-h-0 flex-col bg-v2-background-bg-base">
      <Show when={!props.hideHeader}>
        <header
          data-slot="swarm-chat-header"
          class="flex h-12 shrink-0 items-center gap-2 border-b border-v2-border-border-base px-4"
          classList={{ "pe-24": props.reserveReviewToggle }}
        >
          <span class="flex size-5 shrink-0 items-center justify-center text-v2-text-text-accent">
            <CollaborationModeIcon mode="swarm" class="size-4" />
          </span>
          <span class="min-w-0 truncate text-[13px] font-medium text-v2-text-text-base">{headerTitle()}</span>
          <span class="shrink-0 rounded-full bg-v2-background-bg-layer-02 px-2 py-0.5 text-[11px] text-v2-text-text-muted">
            {language.tr(`${activeMembers().length} 位成员`, `${activeMembers().length} members`)}
          </span>
          <div
            class="min-w-4 flex-1 self-stretch"
            ref={(el) => {
              const off = props.registerHeaderGap?.(el)

              if (off) onCleanup(off)
            }}
          />
        </header>
      </Show>

      <div
        ref={scroller}
        data-slot="swarm-chat-scroller"
        onScroll={handleScroll}
        class="flex-1 min-h-0 overflow-y-auto px-4 pt-4"
        style={{ "padding-bottom": `${Math.max((props.bottomInset ?? 0) + 28, 156)}px` }}
      >
        <div class="mx-auto flex w-full max-w-[760px] flex-col gap-3.5">
          <Show
            when={messages().length > 0}
            fallback={
              <div class="flex flex-col items-center justify-center py-16 text-center">
                <div class="mb-2 flex size-9 items-center justify-center rounded-xl border border-v2-border-border-base bg-v2-background-bg-layer-01 text-v2-text-text-accent">
                  <CollaborationModeIcon mode="swarm" class="size-4.5" />
                </div>
                <p class="text-[13px] font-medium text-v2-text-text-base">
                  {language.tr("Team 群聊已就绪", "Team group chat is ready")}
                </p>
                <p class="mt-1 max-w-[360px] text-[12px] text-v2-text-text-muted">
                  {language.tr(
                    "直接发消息默认由 leader 统筹分工，输入 @成员名 可直接唤醒或插话；工具调用细节展示在右侧面板。",
                    "Messages without @ go to leader; use @member to wake or steer a teammate directly. Tool calls appear in the right panel.",
                  )}
                </p>
              </div>
            }
          >
            <For each={messages()}>
              {(message) => (
                <Show
                  when={message.kind !== "system"}
                  fallback={
                    <div data-swarm-message-kind="system" class="my-1 flex justify-center">
                      <span class="rounded-full bg-v2-background-bg-layer-01 px-3 py-0.5 text-[11px] text-v2-text-text-muted">
                        {message.text}
                      </span>
                    </div>
                  }
                >
                  <Show
                    when={message.from === "user"}
                    fallback={
                      <div data-swarm-message-from={message.from} class="flex max-w-[88%] flex-col items-start">
                        <div class="mb-1 flex flex-wrap items-center gap-1.5 px-0.5">
                          <span
                            class="size-1.5 shrink-0 rounded-full"
                            classList={{
                              "bg-v2-text-text-accent": message.from === Swarm.LEADER_NAME,
                              "bg-v2-text-text-muted": message.from !== Swarm.LEADER_NAME,
                            }}
                          />
                          <span
                            class="text-[12px] font-semibold"
                            classList={{
                              "text-v2-text-text-accent": message.from === Swarm.LEADER_NAME,
                              "text-v2-text-text-base": message.from !== Swarm.LEADER_NAME,
                            }}
                          >
                            {message.from}
                          </span>
                          <Show when={message.mentions.length > 0}>
                            <span class="text-[11px] text-v2-text-text-muted">
                              {`→ ${message.mentions.map((item) => `@${item}`).join(" ")}`}
                            </span>
                          </Show>
                          <Show when={message.kind === "brief"}>
                            <span class="rounded bg-v2-background-bg-layer-02 px-1.5 py-0.5 text-[10px] text-v2-text-text-muted">
                              {language.tr("任务简报", "Brief")}
                            </span>
                          </Show>
                          <span class="text-[10px] text-v2-text-text-faint">
                            {formatTime(message.createdAt, language.locale())}
                          </span>
                        </div>
                        <div class="w-full rounded-xl border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3.5 py-2.5 text-[13.5px] leading-relaxed text-v2-text-text-base">
                          <Markdown text={message.text} class="text-14-regular" />
                        </div>
                      </div>
                    }
                  >
                    <div data-swarm-message-from="user" class="ml-auto flex max-w-[80%] flex-col items-end">
                      <div class="mb-1 flex items-center gap-1.5 px-0.5">
                        <Show when={message.mentions.length > 0}>
                          <span class="text-[11px] text-v2-text-text-accent">
                            {message.mentions.map((item) => `@${item}`).join(" ")}
                          </span>
                        </Show>
                        <span class="text-[10px] text-v2-text-text-faint">
                          {formatTime(message.createdAt, language.locale())}
                        </span>
                      </div>
                      <div class="rounded-xl border border-v2-border-border-base bg-v2-background-bg-layer-02 px-3.5 py-2.5 text-[13.5px] leading-relaxed text-v2-text-text-base whitespace-pre-wrap break-words">
                        <For each={splitMentionSegments(message.text, knownMentionNames())}>
                          {(segment) => (
                            <span classList={{ "font-medium text-v2-text-text-accent": segment.mention }}>
                              {segment.text}
                            </span>
                          )}
                        </For>
                      </div>
                    </div>
                  </Show>
                </Show>
              )}
            </For>
          </Show>

          <Show when={workingMembers().length > 0}>
            <div
              data-slot="swarm-working-strip"
              class="mt-1 flex items-center gap-2 self-start rounded-full border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-1 text-[11.5px] text-v2-text-text-muted"
            >
              <Spinner class="size-3 text-v2-text-text-accent" />
              <span>{workingSummary()}</span>
            </div>
          </Show>
        </div>
      </div>
    </div>
  )
}
