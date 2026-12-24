import { createEffect, createMemo, createSignal, Show } from "solid-js"
import { Portal } from "solid-js/web"
import { useParams } from "@solidjs/router"
import { createMediaQuery } from "@solid-primitives/media"
import type { WorkspaceContextItem, WorkspaceProps } from "@opencode/plugin/gui"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { ResizeHandle } from "@opencode/ui/resize-handle"
import { Tooltip } from "@opencode/ui/tooltip"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { usePluginAttachment } from "@/runtime/plugin/host-apis"
import { Contribution } from "@/runtime/plugin/render"
import { resolveWorkspaceItem, resolveWorkspaceTitle } from "@/runtime/plugin/workspace-host"
import { SessionPanelFrame, SessionRouteFrame } from "@/session/session-frame"
import { mobileHeaderActionsSlot } from "@/shell/mobile-header-slot"
import { setPanelResizing } from "@/shell/panel-motion"
import { CollapsedSidebarToggleSpace } from "@/shell/sidebar-toggle"
import { CompanionChatPane } from "./companion-chat-pane"
import { FloatingAiBar } from "./floating-ai-bar"

export function WorkspaceRoute() {
  const params = useParams<{ workspaceId: string; subpath?: string }>()
  const language = useLanguage()
  const platform = usePlatform()
  const attachment = usePluginAttachment()
  const wide = createMediaQuery("(min-width: 1024px)")
  const mobile = createMediaQuery("(max-width: 767px)")
  const desktopCompact = () => platform.platform === "desktop" && mobile()
  const [companionWidth, setCompanionWidth] = createSignal(400)

  const workspaceId = () => decodeURIComponent(params.workspaceId ?? "")
  const subpath = () => decodeURIComponent(params.subpath ?? "").replace(/^\/+/, "")

  const resolved = createMemo(() => resolveWorkspaceItem(attachment.workspace.items(), workspaceId()))
  const companionOpen = () => attachment.workspace.companionOpen()
  const [seenActive, setSeenActive] = createSignal(false)

  // If the active workspace plugin is uninstalled or disabled live while open, return smoothly to Chat.
  createEffect(() => {
    if (resolved()) {
      setSeenActive(true)

      return
    }

    if (seenActive()) attachment.workspace.openChat()
  })

  const handleOpenContext = (item: WorkspaceContextItem) => {
    const targetId = item.workspaceId ?? resolved()?.routeId

    if (!targetId) return
    attachment.workspace.open(targetId, item.subpath)
  }

  return (
    <SessionRouteFrame padded>
      <Show
        when={resolved()}
        keyed
        fallback={
          <SessionPanelFrame raised>
            <div class="flex h-12 shrink-0 items-center ps-2.5 pe-3.5" data-tauri-drag-region>
              <CollapsedSidebarToggleSpace />
            </div>
            <div class="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
              <div class="flex size-11 items-center justify-center rounded-[12px] border border-v2-border-border-muted bg-v2-background-bg-layer-01">
                <Icon name="workspace" class="text-v2-icon-icon-muted" />
              </div>
              <div class="flex flex-col gap-1">
                <h2 class="m-0 text-[15px] font-medium text-v2-text-text-base">
                  {language.tr("工作区不可用", "Workspace unavailable")}
                </h2>
                <p class="m-0 max-w-md text-[13px] text-v2-text-text-muted">
                  {language.tr(
                    `未找到已启用的工作区插件「${workspaceId()}」。请检查插件是否已启用，或返回对话视图。`,
                    `No active Workspace plugin matches "${workspaceId()}". Check Extensions › Plugins or return to Chat.`,
                  )}
                </p>
              </div>
              <Button variant="contrast" size="small" onClick={() => attachment.workspace.openChat()}>
                {language.tr("返回对话", "Back to Chat")}
              </Button>
            </div>
          </SessionPanelFrame>
        }
      >
        {(match) => {
          const workspaceProps: WorkspaceProps = {
            get subpath() {
              return subpath()
            },
            get actor() {
              return attachment.actor.current()
            },
            get context() {
              return attachment.workspace.context()
            },
            navigate(nextSubpath: string) {
              attachment.workspace.open(match.routeId, nextSubpath)
            },
          }

          const showTitle = () => match.item.value.showTitle !== false
          const showFloatingBar = () => match.item.value.floatingAiBar !== false
          const title = () =>
            resolveWorkspaceTitle(match.item.value.title, attachment.workspace.title(match.item.plugin, match.item.value.id))

          const companionToggle = (compact: boolean) => (
            <Tooltip
              value={
                companionOpen()
                  ? language.tr("收起 AI 协同栏", "Collapse AI Companion")
                  : language.tr("打开 AI 协同栏", "Open AI Companion")
              }
              placement="bottom"
            >
              <Show
                when={compact}
                fallback={
                  <button
                    type="button"
                    data-action="toggle-workspace-companion"
                    data-state={companionOpen() ? "pressed" : undefined}
                    aria-label={
                      companionOpen()
                        ? language.tr("收起 AI 协同栏", "Collapse AI Companion")
                        : language.tr("打开 AI 协同栏", "Open AI Companion")
                    }
                    class="flex size-7 items-center justify-center rounded-[7px] text-v2-icon-icon-muted transition-colors hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base data-[state=pressed]:bg-v2-background-bg-layer-02 data-[state=pressed]:text-v2-text-text-base"
                    onClick={() => attachment.workspace.toggleCompanion()}
                  >
                    <Icon name="layout-right" size="small" />
                  </button>
                }
              >
                <IconButton
                  type="button"
                  variant="ghost-muted"
                  size="large"
                  icon={<Icon name="layout-right" />}
                  data-action="toggle-workspace-companion"
                  data-state={companionOpen() ? "pressed" : undefined}
                  aria-label={
                    companionOpen()
                      ? language.tr("收起 AI 协同栏", "Collapse AI Companion")
                      : language.tr("打开 AI 协同栏", "Open AI Companion")
                  }
                  onClick={() => attachment.workspace.toggleCompanion()}
                />
              </Show>
            </Tooltip>
          )

          return (
            <div class="relative flex min-h-0 flex-1 flex-row gap-2">
              <Show when={desktopCompact() && mobileHeaderActionsSlot()} keyed>
                {(slot) => <Portal mount={slot}>{companionToggle(true)}</Portal>}
              </Show>
              {/* Primary full-width Workspace canvas */}
              <div class="relative flex min-h-0 min-w-0 flex-1 flex-col">
                <SessionPanelFrame raised>
                  <Show
                    when={!desktopCompact()}
                    fallback={
                      <Show when={match.item.value.renderHeader} keyed>
                        {(renderHeader) => (
                          <div
                            class="flex h-11 shrink-0 items-center gap-2 border-b border-v2-border-border-muted px-3 empty:hidden"
                            data-tauri-drag-region
                          >
                            <Contribution plugin={match.item.plugin}>{() => renderHeader(workspaceProps)}</Contribution>
                          </div>
                        )}
                      </Show>
                    }
                  >
                    <div
                      class="flex h-12 shrink-0 items-center justify-between gap-2 ps-2.5 pe-3.5"
                      classList={{ "border-b border-v2-border-border-muted": showTitle() }}
                      data-tauri-drag-region
                    >
                      <div class="flex min-w-0 flex-1 items-center gap-2" data-tauri-drag-region>
                        <CollapsedSidebarToggleSpace />
                        <Show
                          when={match.item.value.renderHeader}
                          keyed
                          fallback={
                            <Show when={showTitle()}>
                              <Icon
                                name={match.item.value.icon ?? "workspace"}
                                size="small"
                                class="shrink-0 text-v2-icon-icon-muted"
                              />
                              <span class="truncate text-[13px] font-medium text-v2-text-text-base">{title()}</span>
                              <Show when={subpath()}>
                                {(segment) => (
                                  <>
                                    <span class="text-v2-text-text-faint">/</span>
                                    <span class="truncate text-[12px] text-v2-text-text-muted">{segment()}</span>
                                  </>
                                )}
                              </Show>
                            </Show>
                          }
                        >
                          {(renderHeader) => (
                            <div class="flex min-w-0 flex-1 items-center" data-tauri-drag-region>
                              <Contribution plugin={match.item.plugin}>{() => renderHeader(workspaceProps)}</Contribution>
                            </div>
                          )}
                        </Show>
                      </div>
                      <div class="flex shrink-0 items-center gap-1.5" data-no-drag="true">
                        <Show when={showTitle() && attachment.workspace.context().length > 0}>
                          <span class="rounded-full border border-v2-border-border-muted bg-v2-background-bg-layer-02 px-2 py-0.5 text-[11px] text-v2-text-text-muted">
                            {language.tr(
                              `${attachment.workspace.context().length} 项上下文`,
                              `${attachment.workspace.context().length} context`,
                            )}
                          </span>
                        </Show>
                        {companionToggle(false)}
                      </div>
                    </div>
                  </Show>

                  <div
                    data-slot="workspace-main-canvas"
                    class="relative min-h-0 flex-1 overflow-auto"
                    classList={{ "pb-24": showFloatingBar() && (!companionOpen() || !wide()) }}
                  >
                    <Contribution plugin={match.item.plugin}>
                      {() => match.item.value.renderMain(workspaceProps)}
                    </Contribution>
                  </div>
                </SessionPanelFrame>

                {/* Bottom Floating AI Bar when enabled and third pane is collapsed */}
                <Show when={showFloatingBar() && !companionOpen()}>
                  <FloatingAiBar
                    workspaceTitle={title()}
                    contextItems={attachment.workspace.context()}
                    onRemoveContext={(id) => attachment.workspace.removeContext(id)}
                    onOpenContext={handleOpenContext}
                    onSend={(prompt) => attachment.workspace.sendToChat(prompt, { openCompanion: true })}
                    onExpand={() => attachment.workspace.toggleCompanion(true)}
                  />
                </Show>
              </div>

              {/* Symmetric Third Pane — side-by-side resizable on wide screens */}
              <Show when={companionOpen() && wide()}>
                <div
                  class="relative flex h-full min-h-0 shrink-0 flex-col"
                  style={{ width: `${companionWidth()}px` }}
                >
                  <ResizeHandle
                    direction="horizontal"
                    edge="start"
                    size={companionWidth()}
                    min={320}
                    max={640}
                    onResize={setCompanionWidth}
                    onDraggingChange={setPanelResizing}
                  />
                  <CompanionChatPane
                    workspaceTitle={title()}
                    workspaceId={match.routeId}
                    onClose={() => attachment.workspace.toggleCompanion(false)}
                    onOpenContext={handleOpenContext}
                    registerSend={attachment.workspace.registerSendHandler}
                  />
                </div>
              </Show>

              {/* Narrow screens (< 1024px): full-screen companion view instead of a floating mini popup */}
              <Show when={companionOpen() && !wide()}>
                <div
                  data-slot="workspace-companion-fullscreen"
                  class="fixed inset-0 z-50 flex flex-col bg-v2-background-bg-deep"
                >
                  <CompanionChatPane
                    workspaceTitle={title()}
                    workspaceId={match.routeId}
                    fullscreen
                    onClose={() => attachment.workspace.toggleCompanion(false)}
                    onOpenContext={handleOpenContext}
                    registerSend={attachment.workspace.registerSendHandler}
                  />
                </div>
              </Show>
            </div>
          )
        }}
      </Show>
    </SessionRouteFrame>
  )
}
