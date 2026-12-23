import { For, Show } from "solid-js"
import type { WorkspaceContextItem } from "@opencode/plugin/gui"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { useLanguage } from "@/runtime/i18n/language"

export function WorkspaceContextChips(props: {
  items: readonly WorkspaceContextItem[]
  onRemove: (id: string) => void
  onOpen?: (item: WorkspaceContextItem) => void
}) {
  const language = useLanguage()

  return (
    <Show when={props.items.length > 0}>
      <div
        data-slot="workspace-context-chips"
        class="flex flex-wrap items-center gap-1.5"
      >
        <For each={props.items}>
          {(item) => (
            <Tooltip value={item.detail ?? item.promptContext.slice(0, 140)} placement="top">
              <div class="inline-flex max-w-[240px] items-center gap-1 rounded-[6px] border border-v2-border-border-base bg-v2-background-bg-layer-02 px-2 py-0.5 text-[11px] leading-4 text-v2-text-text-base">
                <button
                  type="button"
                  class="flex min-w-0 items-center gap-1 truncate text-left focus-visible:outline-none"
                  onClick={() => props.onOpen?.(item)}
                >
                  <Icon name={item.icon ?? "workspace"} size="small" class="shrink-0 text-v2-icon-icon-muted" />
                  <span class="truncate">{item.label}</span>
                </button>
                <button
                  type="button"
                  class="ms-0.5 flex size-3.5 shrink-0 items-center justify-center rounded-[4px] text-v2-icon-icon-muted transition-colors hover:bg-v2-background-bg-layer-01 hover:text-v2-text-text-base"
                  aria-label={language.tr(`移除上下文 ${item.label}`, `Remove context ${item.label}`)}
                  onClick={() => props.onRemove(item.id)}
                >
                  <Icon name="close-small" size="small" />
                </button>
              </div>
            </Tooltip>
          )}
        </For>
      </div>
    </Show>
  )
}
