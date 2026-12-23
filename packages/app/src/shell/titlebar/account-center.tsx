import { createMemo, createSignal, For, onCleanup, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { useLanguage } from "@/runtime/i18n/language"
import { usePluginAttachment } from "@/runtime/plugin/host-apis"
import { useLayout } from "@/shell/state/layout"

/**
 * Bottom-left Unified Account & Space Center.
 * Hidden in native Chats / Home / Settings views, and shown only while inside a plugin `Workspace` route when at
 * least one plugin registers an `AuthProvider`.
 *
 * When signed out, displays only a clean "未登录 / Not signed in" trigger that directly invokes the active
 * plugin's custom `signIn()` dialog (or lets the user pick a provider when multiple providers exist).
 */
export function AccountCenter() {
  const language = useLanguage()
  const layout = useLayout()
  const attachment = usePluginAttachment()
  const [open, setOpen] = createSignal(false)
  let container: HTMLDivElement | undefined

  const authProviders = createMemo(() => {
    const all = attachment.actor.authProviders()
    // Deduplicate providers with the same shared id (prefer authenticated provider, then lowest order).
    const dedupedById = new Map<string, (typeof all)[number]>()

    for (const entry of all) {
      const existing = dedupedById.get(entry.value.id)

      if (!existing) {
        dedupedById.set(entry.value.id, entry)
        continue
      }

      if (!existing.value.actor()?.authenticated && entry.value.actor()?.authenticated) {
        dedupedById.set(entry.value.id, entry)
      }
    }

    const unique = Array.from(dedupedById.values())
    const active = attachment.workspace.active()

    if (!active) return unique

    const activeWorkspaceItem = attachment.workspace
      .items()
      .find((item) => item.plugin === active.plugin && (item.value.id === active.id || active.id === item.plugin))
    const sharedProviderId = activeWorkspaceItem?.value.authProvider?.trim()

    if (sharedProviderId) {
      const matched = unique.filter((entry) => entry.value.id === sharedProviderId)

      if (matched.length > 0) return matched
    }

    const scoped = unique.filter((entry) => entry.plugin === active.plugin)

    return scoped.length > 0 ? scoped : unique
  })

  const visible = () => layout.route().type === "workspace" && authProviders().length > 0

  const activeProviderEntry = createMemo(() => {
    const list = authProviders()
    const currentId = attachment.actor.current().providerId
    const byCurrent = list.find((entry) => entry.value.id === currentId && entry.value.actor()?.authenticated)
    if (byCurrent) return byCurrent
    return list.find((entry) => entry.value.actor()?.authenticated) ?? list[0]
  })

  const activeActor = createMemo(() => {
    const entry = activeProviderEntry()
    const provided = entry?.value.actor()
    return provided?.authenticated ? provided : undefined
  })

  const signedIn = () => Boolean(activeActor())

  const initial = () => {
    const label = activeActor()?.displayName.trim() ?? ""
    return (label[0] ?? "U").toUpperCase()
  }

  const handleOutsideClick = (event: MouseEvent) => {
    if (!open() || !container) return

    if (event.target instanceof Node && !container.contains(event.target)) {
      setOpen(false)
    }
  }

  document.addEventListener("mousedown", handleOutsideClick)
  onCleanup(() => document.removeEventListener("mousedown", handleOutsideClick))

  const handleTriggerClick = () => {
    if (signedIn()) {
      setOpen((value) => !value)
      return
    }

    const providers = authProviders()
    if (providers.length === 1) {
      const single = providers[0]
      if (single) void attachment.actor.selectProvider(single.value.id)
      return
    }

    setOpen((value) => !value)
  }

  return (
    <Show when={visible()}>
      <div
        ref={container}
        data-slot="sidebar-account-center"
        class="relative mt-1.5 w-full shrink-0 border-t border-v2-border-border-muted/60 pt-1.5"
      >
        <button
          type="button"
          data-action="account-center-trigger"
          aria-expanded={open()}
          class="flex h-9 w-full items-center gap-2 rounded-[7px] px-1.5 text-left transition-colors hover:bg-v2-background-bg-layer-02 focus-visible:outline-none"
          onClick={handleTriggerClick}
        >
          <Show
            when={activeActor()}
            fallback={
              <>
                <div class="flex size-6 shrink-0 items-center justify-center rounded-full border border-v2-border-border-base bg-v2-background-bg-layer-02 text-v2-icon-icon-muted">
                  <Icon name="globe" size="small" />
                </div>
                <span class="min-w-0 flex-1 truncate text-[12.5px] font-medium text-v2-text-text-muted">
                  {language.tr("未登录", "Not signed in")}
                </span>
              </>
            }
          >
            {(actor) => (
              <>
                <div class="relative flex size-6 shrink-0 items-center justify-center rounded-full border border-v2-border-border-base bg-v2-background-bg-layer-02 text-[11px] font-semibold text-v2-text-text-base">
                  <Show when={actor().avatarUrl} fallback={<span>{initial()}</span>}>
                    {(url) => <img src={url()} alt="" class="size-full rounded-full object-cover" />}
                  </Show>
                  <span
                    class="absolute -bottom-0.5 -right-0.5 size-2 rounded-full bg-emerald-500 ring-1 ring-v2-background-bg-deep"
                    aria-hidden="true"
                  />
                </div>
                <div class="flex min-w-0 flex-1 flex-col">
                  <span class="truncate text-[12px] font-medium leading-4 text-v2-text-text-base">
                    {actor().displayName}
                  </span>
                  <span class="truncate text-[10px] leading-3.5 text-v2-text-text-faint">{actor().workspaceName}</span>
                </div>
                <Icon name="chevron-grabber-vertical" size="small" class="shrink-0 text-v2-icon-icon-muted" />
              </>
            )}
          </Show>
        </button>

        <Show when={open()}>
          <div
            data-slot="account-center-popover"
            class="absolute bottom-11 left-0 right-0 z-50 flex flex-col gap-1.5 rounded-[10px] border border-v2-border-border-base bg-v2-background-bg-base p-2 shadow-[var(--v2-elevation-floating)]"
          >
            <For each={authProviders()}>
              {(entry) => {
                const providerActor = () => entry.value.actor()
                const spaces = () => entry.value.spaces?.() ?? []

                return (
                  <div class="flex flex-col gap-1 rounded-[7px] border border-v2-border-border-muted/70 bg-v2-background-bg-layer-01/60 p-1.5">
                    <div class="flex items-center justify-between gap-1.5">
                      <button
                        type="button"
                        class="flex min-w-0 flex-1 items-center gap-2 rounded-[5px] px-1 py-0.5 text-left hover:bg-v2-background-bg-layer-02"
                        onClick={() => {
                          void attachment.actor.selectProvider(entry.value.id)
                          setOpen(false)
                        }}
                      >
                        <Icon name={entry.value.icon ?? "globe"} size="small" class="shrink-0 text-v2-icon-icon-muted" />
                        <div class="flex min-w-0 flex-col">
                          <span class="truncate text-[12px] font-medium text-v2-text-text-base">
                            {providerActor()?.authenticated ? providerActor()?.displayName : entry.value.title}
                          </span>
                          <span class="truncate text-[10px] text-v2-text-text-faint">
                            {providerActor()?.authenticated
                              ? (providerActor()?.email ?? providerActor()?.workspaceName)
                              : (entry.value.description ?? language.tr("点击登录", "Sign in"))}
                          </span>
                        </div>
                      </button>
                      <Show
                        when={providerActor()?.authenticated}
                        fallback={
                          <button
                            type="button"
                            class="shrink-0 rounded-[5px] bg-v2-background-bg-layer-02 px-2 py-0.5 text-[11px] font-medium text-v2-text-text-base hover:bg-v2-border-border-base"
                            onClick={() => {
                              void attachment.actor.selectProvider(entry.value.id)
                              setOpen(false)
                            }}
                          >
                            {language.tr("登录", "Sign in")}
                          </button>
                        }
                      >
                        <Show when={entry.value.signOut}>
                          {(signOut) => (
                            <button
                              type="button"
                              class="shrink-0 rounded-[5px] px-1.5 py-0.5 text-[11px] text-v2-text-text-muted hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base"
                              onClick={() => {
                                void Promise.try(() => signOut()()).then(() =>
                                  attachment.actor.selectProvider("local"),
                                )
                                setOpen(false)
                              }}
                            >
                              {language.tr("退出", "Sign out")}
                            </button>
                          )}
                        </Show>
                      </Show>
                    </div>

                    <Show when={providerActor()?.authenticated && spaces().length > 1}>
                      <div class="flex flex-col gap-0.5 border-t border-v2-border-border-muted/60 pt-1">
                        <For each={spaces()}>
                          {(space) => (
                            <button
                              type="button"
                              class="flex items-center justify-between gap-2 rounded-[5px] px-1.5 py-1 text-left text-[11px] transition-colors hover:bg-v2-background-bg-layer-02"
                              classList={{
                                "bg-v2-background-bg-layer-02 font-medium text-v2-text-text-base":
                                  providerActor()?.workspaceId === space.id,
                                "text-v2-text-text-muted": providerActor()?.workspaceId !== space.id,
                              }}
                              onClick={() => {
                                void entry.value.switchSpace?.(space.id)
                                setOpen(false)
                              }}
                            >
                              <span class="truncate">{space.name}</span>
                              <Show when={space.role ?? space.badge}>
                                {(tag) => <span class="shrink-0 text-[10px] text-v2-text-text-faint">{tag()}</span>}
                              </Show>
                            </button>
                          )}
                        </For>
                      </div>
                    </Show>
                  </div>
                )
              }}
            </For>
          </div>
        </Show>
      </div>
    </Show>
  )
}
