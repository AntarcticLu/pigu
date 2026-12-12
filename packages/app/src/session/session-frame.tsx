import type { ParentProps } from "solid-js"

export function SessionRouteFrame(props: ParentProps<{ padded?: boolean }>) {
  return (
    <div
      class="relative flex size-full flex-col"
      classList={{
        "px-[var(--shell-inline-inset,8px)] pb-[var(--shell-bottom-inset,8px)] pt-[var(--shell-top-inset,8px)]":
          props.padded,
      }}
    >
      {props.children}
    </div>
  )
}

export function SessionPanelFrame(props: ParentProps<{ raised?: boolean; connectedEnd?: boolean }>) {
  return (
    <div
      data-app-background-surface=""
      class="relative isolate flex min-h-0 flex-1 flex-col overflow-hidden bg-v2-background-bg-base"
      classList={{
        "rounded-[10px]": !props.connectedEnd,
        "rounded-s-[10px] rounded-e-none border-e border-v2-border-border-base": props.connectedEnd,
        "shadow-[var(--v2-elevation-raised)]": props.raised,
      }}
    >
      {props.children}
    </div>
  )
}
