import type { SessionMetadata } from "@opencode/schema/session-metadata"
import { Subagent } from "@opencode/schema/subagent"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Menu } from "@opencode/ui/menu"
import { Tooltip } from "@opencode/ui/tooltip"
import { Match, Show, Switch } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import type { ComposerCollaboration } from "./adapter"

export function resolveSessionCollaborationMode(input: {
  readonly metadata?: SessionMetadata
  readonly hasChildren: boolean
}): Subagent.CollaborationMode {
  const explicit = Subagent.readCollaborationMode(input.metadata)

  if (explicit) return explicit

  return input.hasChildren ? "subagent" : "single"
}

export function CollaborationModeIcon(props: { mode: Subagent.CollaborationMode; class?: string }) {
  return (
    <Switch>
      <Match when={props.mode === "single"}>
        <svg
          data-slot="icon-svg"
          width="16"
          height="16"
          viewBox="0 0 16 16"
          fill="none"
          aria-hidden="true"
          class={props.class}
        >
          <circle cx="8" cy="2.1" r="0.9" fill="currentColor" />
          <path d="M8 3V4.8" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
          <rect x="2.75" y="4.8" width="10.5" height="8.4" rx="2.2" stroke="currentColor" stroke-width="1.25" />
          <path d="M1.4 8.1V9.9M14.6 8.1V9.9" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" />
          <circle cx="6.05" cy="8.5" r="0.95" fill="currentColor" />
          <circle cx="9.95" cy="8.5" r="0.95" fill="currentColor" />
          <path d="M6.2 11.1H9.8" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
        </svg>
      </Match>
      <Match when={props.mode === "subagent"}>
        <svg
          data-slot="icon-svg"
          width="16"
          height="16"
          viewBox="0 0 16 16"
          fill="none"
          aria-hidden="true"
          class={props.class}
        >
          <rect x="5.75" y="1.75" width="4.5" height="3.6" rx="0.85" stroke="currentColor" stroke-width="1.25" />
          <path
            d="M8 5.35V8M3 8H13M3 8V10.45M8 8V10.45M13 8V10.45"
            stroke="currentColor"
            stroke-width="1.2"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
          <rect x="1.35" y="10.45" width="3.3" height="3.3" rx="0.7" stroke="currentColor" stroke-width="1.2" />
          <rect x="6.35" y="10.45" width="3.3" height="3.3" rx="0.7" stroke="currentColor" stroke-width="1.2" />
          <rect x="11.35" y="10.45" width="3.3" height="3.3" rx="0.7" stroke="currentColor" stroke-width="1.2" />
        </svg>
      </Match>
      <Match when={props.mode === "swarm"}>
        <svg
          data-slot="icon-svg"
          width="16"
          height="16"
          viewBox="0 0 16 16"
          fill="none"
          aria-hidden="true"
          class={props.class}
        >
          <path
            d="M5.55 3.65H10.45M5.55 12.35H10.45M3.65 5.55V10.45M12.35 5.55V10.45M5.3 5.3L10.7 10.7M10.7 5.3L5.3 10.7"
            stroke="currentColor"
            stroke-width="1.1"
            stroke-linecap="round"
          />
          <rect x="1.75" y="1.75" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
          <rect x="10.45" y="1.75" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
          <rect x="1.75" y="10.45" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
          <rect x="10.45" y="10.45" width="3.8" height="3.8" rx="0.8" stroke="currentColor" stroke-width="1.2" />
        </svg>
      </Match>
    </Switch>
  )
}

function modeLabel(mode: Subagent.CollaborationMode) {
  if (mode === "subagent") return "SubAgent"

  if (mode === "swarm") return "Team"

  return "Agent"
}

export function ComposerCollaborationControl(props: { collaboration?: ComposerCollaboration }) {
  const language = useLanguage()

  return (
    <Show when={props.collaboration}>
      {(collab) => {
        const mode = () => collab().mode()
        const locked = () => collab().locked()
        const isMulti = () => mode() !== "single"

        const tooltipText = () => {
          const title = modeLabel(mode())

          if (!locked()) {
            return language.tr(`${title}（点击切换）`, `${title} (click to switch)`)
          }

          if ((mode() === "subagent" || mode() === "swarm") && collab().openPanel) {
            return mode() === "swarm"
              ? language.tr(
                  `${title}（当前对话已锁定，不可切换；点击打开右侧 Team 面板）`,
                  `${title} (locked for this session; click to open Team panel)`,
                )
              : language.tr(
                  `${title}（当前对话已锁定，不可切换；点击打开右侧 SubAgent 面板）`,
                  `${title} (locked for this session; click to open SubAgent panel)`,
                )
          }

          return language.tr(
            `${title}（当前对话已开始，不可切换）`,
            `${title} (locked once conversation has started)`,
          )
        }

        return (
          <Tooltip placement="top" value={tooltipText()}>
            <Show
              when={!locked()}
              fallback={
                <IconButton
                  data-action="composer-collaboration-mode"
                  data-mode={mode()}
                  data-locked="true"
                  type="button"
                  variant="ghost-muted"
                  size="normal"
                  class="size-7 shrink-0 rounded-md"
                  classList={{
                    "!text-v2-text-text-accent": isMulti(),
                    "opacity-65 cursor-default": !isMulti() || !collab().openPanel,
                  }}
                  aria-label={tooltipText()}
                  aria-disabled={!isMulti() || !collab().openPanel}
                  onMouseDown={(event: MouseEvent) => event.preventDefault()}
                  onClick={() => {
                    if (mode() === "subagent" || mode() === "swarm") collab().openPanel?.()
                  }}
                  icon={<CollaborationModeIcon mode={mode()} />}
                />
              }
            >
              <Menu gutter={6} modal={false} placement="top-start">
                <Menu.Trigger
                  as={IconButton}
                  data-action="composer-collaboration-mode"
                  data-mode={mode()}
                  data-locked="false"
                  type="button"
                  variant="ghost-muted"
                  size="normal"
                  class="size-7 shrink-0 rounded-md"
                  classList={{ "!text-v2-text-text-accent": isMulti() }}
                  aria-label={tooltipText()}
                  onMouseDown={(event: MouseEvent) => event.preventDefault()}
                  icon={<CollaborationModeIcon mode={mode()} />}
                />
                <Menu.Portal>
                  <Menu.Content class="!min-w-[168px] !p-1 flex flex-col gap-0.5">
                    <Menu.Item
                      data-action="collaboration-option-single"
                      closeOnSelect
                      onSelect={() => collab().select?.("single")}
                      class="!gap-2 !px-2.5"
                    >
                      <span class="flex size-4 shrink-0 items-center justify-center text-v2-icon-icon-base">
                        <CollaborationModeIcon mode="single" />
                      </span>
                      <span class="flex-1 truncate text-[12px] font-medium text-v2-text-text-base">
                        Agent
                      </span>
                      <Show when={mode() === "single"}>
                        <Icon name="check" size="small" class="shrink-0 text-v2-text-text-accent" />
                      </Show>
                    </Menu.Item>

                    <Menu.Item
                      data-action="collaboration-option-subagent"
                      closeOnSelect
                      onSelect={() => collab().select?.("subagent")}
                      class="!gap-2 !px-2.5"
                    >
                      <span class="flex size-4 shrink-0 items-center justify-center text-v2-text-text-accent">
                        <CollaborationModeIcon mode="subagent" />
                      </span>
                      <span class="flex-1 truncate text-[12px] font-medium text-v2-text-text-base">
                        SubAgent
                      </span>
                      <Show when={mode() === "subagent"}>
                        <Icon name="check" size="small" class="shrink-0 text-v2-text-text-accent" />
                      </Show>
                    </Menu.Item>

                    <Menu.Item
                      data-action="collaboration-option-swarm"
                      closeOnSelect
                      onSelect={() => collab().select?.("swarm")}
                      class="!gap-2 !px-2.5"
                    >
                      <span class="flex size-4 shrink-0 items-center justify-center text-v2-text-text-accent">
                        <CollaborationModeIcon mode="swarm" />
                      </span>
                      <span class="flex-1 truncate text-[12px] font-medium text-v2-text-text-base">
                        Team
                      </span>
                      <Show when={mode() === "swarm"}>
                        <Icon name="check" size="small" class="shrink-0 text-v2-text-text-accent" />
                      </Show>
                    </Menu.Item>
                  </Menu.Content>
                </Menu.Portal>
              </Menu>
            </Show>
          </Tooltip>
        )
      }}
    </Show>
  )
}
