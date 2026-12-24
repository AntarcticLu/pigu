import { createMemo, For, lazy, Show, Suspense, type JSX } from "solid-js"
import { createStore } from "solid-js/store"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Tabs } from "@opencode/ui/tabs"
import { Tooltip } from "@opencode/ui/tooltip"
import { Panel, type PanelSidebar, type PanelTab, type MountedSession, type SessionScreen } from "@opencode/plugin/gui"
import { useLanguage } from "@/runtime/i18n/language"
import { usePluginHost } from "./host"
import { panelKey } from "./panel-keys"
import { MobilePanel, type Region, type RegionEntry } from "./panels"

const MobilePanelDrawer = lazy(async () => {
  const { MobilePanelDrawer } = await import("@/shell/mobile-panel-drawer")

  return { default: MobilePanelDrawer }
})

export type MobileEntry = RegionEntry & { readonly mobile: NonNullable<Panel["mobile"]> }

/** Panels that offer a narrow-screen view, keyed `${plugin}:${panel id}`. */
export function createMobileViews() {
  const host = usePluginHost()

  const entries = createMemo(() =>
    host.items(Panel).flatMap((item): MobileEntry[] => {
      const mobile = item.value.mobile

      if (!mobile) return []
      const tab: PanelTab = { id: item.value.id, title: mobile.title }

      return [{ key: panelKey(item.plugin, item.value.id), plugin: item.plugin, tab, provider: item.value, mobile }]
    }),
  )

  const sorted = (kinds: readonly string[]) =>
    entries()
      .filter((entry) => kinds.includes(entry.mobile.kind))
      .toSorted((a, b) => a.mobile.order - b.mobile.order)

  return {
    entries,
    tabs: createMemo(() => sorted(["tab"])),
    menu: createMemo(() => sorted(["menu", "drawer"])),
    find: (key: string) => entries().find((entry) => entry.key === key),
  }
}

export type MobileViews = ReturnType<typeof createMobileViews>

/** The narrow-screen view switcher: the conversation, each tab view, and a More drawer with the other views. */
export function MobileViewTabs(props: {
  views: MobileViews
  region: Region
  current: string
  session: MountedSession
  screen: SessionScreen
  sidebar: PanelSidebar
  bottom?: boolean
  compact?: boolean
  onSelect: (key: string) => void
}): JSX.Element {
  const language = useLanguage()

  const [store, setStore] = createStore<{
    open: boolean
    loaded: boolean
    drawer: string | undefined
  }>({
    open: false,
    loaded: false,
    drawer: undefined,
  })

  const drawer = createMemo(() => (store.drawer ? props.views.find(store.drawer) : undefined))

  const tab = createMemo(() =>
    props.current === "session" || props.views.tabs().some((entry) => entry.key === props.current)
      ? props.current
      : "more",
  )

  const compactSelectable = createMemo(() => [
    ...props.views.tabs(),
    ...props.views.menu().filter((entry) => entry.mobile.kind === "menu"),
  ])
  const compactDrawers = createMemo(() => props.views.menu().filter((entry) => entry.mobile.kind === "drawer"))
  const hasCompactViews = () => compactSelectable().length > 0 || compactDrawers().length > 0

  let trigger: HTMLButtonElement | undefined

  return (
    <div
      class={
        props.compact
          ? "relative flex shrink-0 items-center gap-1 [app-region:no-drag]"
          : "relative flex shrink-0 items-center before:pointer-events-none before:absolute before:inset-x-0 before:h-px before:bg-v2-border-border-base before:content-['']"
      }
      classList={props.compact ? undefined : { "before:top-0": props.bottom, "before:bottom-0": !props.bottom }}
      data-slot="session-mobile-view-navigation"
    >
      <Show
        when={!props.compact}
        fallback={
          <div class="flex shrink-0 items-center gap-1" data-slot="session-mobile-view-tabs">
            <Show when={props.current !== "session"}>
              <button
                type="button"
                data-action="mobile-view-back-session"
                class="flex h-7 shrink-0 items-center gap-1 rounded-[6px] px-2 text-[12px] font-medium text-v2-text-text-muted hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base focus-visible:outline-none"
                onClick={() => props.onSelect("session")}
              >
                <Icon name="arrow-left" size="small" class="shrink-0" />
                <span>{language.tr("返回", "Back")}</span>
              </button>
            </Show>
            <Show when={hasCompactViews()}>
              <Tooltip value={language.tr("更多面板", "Panels")} placement="bottom">
                <IconButton
                  ref={(element: HTMLButtonElement) => {
                    trigger = element
                  }}
                  type="button"
                  variant="ghost-muted"
                  size="large"
                  icon={<Icon name="layout-right" />}
                  data-action="mobile-view-more"
                  aria-label={language.tr("更多面板", "Panels")}
                  aria-haspopup="dialog"
                  aria-expanded={store.open}
                  onClick={() => setStore({ open: true, loaded: true, drawer: undefined })}
                />
              </Tooltip>
            </Show>
          </div>
        }
      >
        <Tabs
          value={tab()}
          variant="line"
          class="!h-auto min-w-0 flex-1"
          data-slot="session-mobile-view-tabs"
        >
          <Tabs.List
            aria-label={language.t("session.view.select")}
            class="!h-9 !gap-0 !px-0 before:!hidden"
          >
            <Tabs.Trigger
              value="session"
              class="min-w-0 flex-1"
              classes={{ button: "w-full justify-center" }}
              onClick={() => props.onSelect("session")}
            >
              {language.t("session.tab.session")}
            </Tabs.Trigger>
            <For each={props.views.tabs()}>
              {(entry) => (
                <Tabs.Trigger
                  value={entry.key}
                  class="min-w-0 flex-1"
                  classes={{ button: "w-full justify-center" }}
                  onClick={() => props.onSelect(entry.key)}
                >
                  {entry.mobile.title}
                </Tabs.Trigger>
              )}
            </For>
            <Show when={props.views.menu().length}>
              <Tabs.Trigger
                value="more"
                ref={(element: HTMLButtonElement) => {
                  trigger = element
                }}
                class="min-w-0 flex-1"
                classes={{ button: "w-full justify-center" }}
                aria-haspopup="dialog"
                aria-expanded={store.open}
                onClick={() => setStore({ open: true, loaded: true, drawer: undefined })}
              >
                {language.t("session.tab.more")}
              </Tabs.Trigger>
            </Show>
          </Tabs.List>
        </Tabs>
      </Show>
      <Show when={store.loaded}>
        <Suspense>
          <MobilePanelDrawer
            title={drawer()?.mobile.title ?? (props.compact ? language.tr("面板", "Panels") : language.t("common.moreOptions"))}
            closeLabel={language.tr("返回对话", "Back")}
            hideHeader={!props.compact}
            open={store.open}
            onOpenChange={(open) => setStore("open", open)}
            returnFocus={() => trigger}
          >
            <Show
              when={drawer()}
              keyed
              fallback={
                <div
                  data-slot="session-mobile-view-options"
                  class="flex flex-col gap-0.5 rounded-[8px] bg-v2-background-bg-base p-1 shadow-[var(--v2-elevation-raised)] [[data-color-scheme=dark]_&]:bg-v2-background-bg-layer-01"
                >
                  <Show when={props.compact && props.current !== "session"}>
                    <button
                      type="button"
                      class="flex min-h-11 w-full items-center gap-2 rounded-[6px] py-1 ps-3 pe-2 text-start text-[13px] font-[440] leading-[var(--line-height-base)] text-v2-text-text-base hover:bg-[var(--v2-overlay-simple-overlay-hover)] focus-visible:outline-none focus-visible:bg-[var(--v2-overlay-simple-overlay-hover)]"
                      onClick={() => {
                        props.onSelect("session")
                        setStore("open", false)
                      }}
                    >
                      <Icon name="speech-bubble" class="shrink-0 text-v2-icon-icon-muted" />
                      <span class="min-w-0 flex-1 truncate">{language.t("session.tab.session")}</span>
                    </button>
                  </Show>
                  <For each={props.compact ? compactSelectable() : props.views.menu().filter((entry) => entry.mobile.kind === "menu")}>
                    {(entry) => (
                      <button
                        type="button"
                        class="flex min-h-11 w-full items-center gap-2 rounded-[6px] py-1 ps-3 pe-2 text-start text-[13px] font-[440] leading-[var(--line-height-base)] text-v2-text-text-base hover:bg-[var(--v2-overlay-simple-overlay-hover)] focus-visible:outline-none focus-visible:bg-[var(--v2-overlay-simple-overlay-hover)] aria-pressed:bg-[var(--v2-overlay-simple-overlay-pressed)]"
                        aria-pressed={props.current === entry.key}
                        onClick={() => {
                          props.onSelect(entry.key)
                          setStore("open", false)
                        }}
                      >
                        <Show when={entry.mobile.icon}>
                          {(icon) => <Icon name={icon()} class="shrink-0 text-v2-icon-icon-muted" />}
                        </Show>
                        <span class="min-w-0 flex-1 truncate">{entry.mobile.title}</span>
                        <Show when={props.current === entry.key}>
                          <Icon name="check" class="ms-1 shrink-0 text-v2-icon-icon-muted" />
                        </Show>
                      </button>
                    )}
                  </For>
                  <For each={compactDrawers()}>
                    {(entry) => (
                      <button
                        type="button"
                        class="flex min-h-11 w-full items-center gap-2 rounded-[6px] py-1 ps-3 pe-2 text-start text-[13px] font-[440] leading-[var(--line-height-base)] text-v2-text-text-base hover:bg-[var(--v2-overlay-simple-overlay-hover)] focus-visible:outline-none focus-visible:bg-[var(--v2-overlay-simple-overlay-hover)]"
                        onClick={() => setStore("drawer", entry.key)}
                      >
                        <Show when={entry.mobile.icon}>
                          {(icon) => <Icon name={icon()} class="shrink-0 text-v2-icon-icon-muted" />}
                        </Show>
                        <span class="min-w-0 flex-1 truncate">{entry.mobile.title}</span>
                        <Icon name="chevron-right" class="ms-1 shrink-0 text-v2-icon-icon-muted" />
                      </button>
                    )}
                  </For>
                </div>
              }
            >
              {(entry) => (
                <div class="flex min-h-0 flex-1 flex-col">
                  <Show when={props.compact}>
                    <div class="mb-2 shrink-0">
                      <Button
                        variant="ghost"
                        icon="arrow-left"
                        class="!justify-start"
                        onClick={() => setStore("drawer", undefined)}
                      >
                        {language.tr("面板列表", "Panels")}
                      </Button>
                    </div>
                  </Show>
                  <div class="flex min-h-0 flex-1 flex-col">
                    <MobilePanel
                      entry={entry}
                      view={props.session}
                      screen={props.screen}
                      sidebar={props.sidebar}
                      visible={store.open}
                      open={() => props.region.openFor(entry.plugin)}
                    />
                  </div>
                </div>
              )}
            </Show>
          </MobilePanelDrawer>
        </Suspense>
      </Show>
    </div>
  )
}
