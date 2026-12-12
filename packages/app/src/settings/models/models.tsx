import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { useFilteredList } from "@opencode/ui/hooks"
import { Icon } from "@opencode/ui/icon"
import { Switch } from "@opencode/ui/switch"
import { type Component, createEffect, createMemo, createSignal, For, type JSX, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { Schema } from "effect"
import { useLanguage } from "@/runtime/i18n/language"
import { Persistence } from "@/runtime/persistence/schema"
import { useServerSDK } from "@/runtime/server/client"
import { useGlobal } from "@/runtime/server/runtime"
import { ServerConnection } from "@/runtime/server/registry"
import { useModels } from "@/providers/models/models"
import { popularProviders } from "@/providers/catalog/providers"
import { DialogServer } from "@/servers/connect/dialog"
import { AddServerMenu } from "@/servers/registry/add-menu"
import { SettingsList } from "@/settings/list"
import {
  ModelModalitySelect,
  ModelProtocolSelect,
  NON_TEXT_MODALITIES,
  type NonTextModality,
  currentModalityDefaultKey,
  effectiveModelModality,
  pickPreferredModalityDefault,
  saveModalityDefaultKey,
} from "@/providers/models/protocol"
import { providerGroupKey } from "@/providers/models/select-dialog"
import { SettingsProviders } from "@/settings/providers/providers"
import { SettingsSearchField } from "@/settings/search-field"
import { SettingsServerDataScope } from "@/settings/server-scope"
import { settingsServerReachable, useSettingsServers, type SettingsServer } from "@/settings/servers/inventory"
import { ServerConnectionRow } from "@/settings/servers/servers"
import { useSettingsSurface } from "@/settings/surface"

import "@/settings/settings.css"

type ModelItem = ReturnType<ReturnType<typeof useModels>["list"]>[number]

export const ModelProvidersSchema = Schema.Struct({
  collapsed: Persistence.record(Persistence.fallback(Schema.Boolean, () => false)),
})

function DeviceProvidersSection(props: {
  server: ServerConnection.Any
  query: string
  deviceMatched: boolean
  syncDefaultsOnMount: boolean
  onRegisterAdd: (open: () => void) => void
}) {
  const serverSdk = useServerSDK()
  const models = useModels()
  const allItems = createMemo(() => models.list().filter((item) => item.provider.id !== "native-cli"))
  const cloudItems = createMemo(() => allItems().filter((item) => item.provider.id !== "local"))

  const syncModalityDefault = (modality: NonTextModality, preferredKey?: string) => {
    const visibleKeys = cloudItems().flatMap((item) => {
      if (effectiveModelModality(item.provider.id, item.id) !== modality) return []

      if (!models.visible({ providerID: item.provider.id, modelID: item.id })) return []

      return [`${item.provider.id}/${item.id}`]
    })

    const current = currentModalityDefaultKey(modality) ?? ""

    const next = pickPreferredModalityDefault({
      modality,
      visibleKeys,
      currentDefault: current || undefined,
      preferredKey,
    })

    if (next === current) return
    saveModalityDefaultKey(serverSdk, modality, next)
  }

  createEffect(() => {
    if (!props.syncDefaultsOnMount || !models.ready() || cloudItems().length === 0) return

    for (const modality of NON_TEXT_MODALITIES) {
      syncModalityDefault(modality)
    }
  })

  const effectiveFilter = createMemo(() => {
    const q = props.query.trim()

    if (!q) return ""

    const lower = q.toLowerCase()
    const anyModelOrProviderMatch = allItems().some(
      (item) =>
        item.name.toLowerCase().includes(lower) ||
        item.id.toLowerCase().includes(lower) ||
        item.provider.name.toLowerCase().includes(lower) ||
        item.provider.id.toLowerCase().includes(lower),
    )

    if (!anyModelOrProviderMatch && props.deviceMatched) return ""

    return q
  })

  const list = useFilteredList<ModelItem>({
    get filter() {
      return effectiveFilter()
    },
    items: (_filter) => allItems(),
    key: (x) => `${x.provider.id}:${x.id}`,
    filterKeys: ["provider.name", "name", "id"],
    sortBy: (a, b) => {
      if (a.provider.id === "local" && b.provider.id === "local") {
        const aIsDefault = !a.id.includes("/")
        const bIsDefault = !b.id.includes("/")

        if (aIsDefault && !bIsDefault) return -1

        if (!aIsDefault && bIsDefault) return 1

        return 0
      }

      return a.name.localeCompare(b.name)
    },
    groupBy: (x) => providerGroupKey(x),
    sortGroupsBy: (a, b) => {
      const aIndex = popularProviders.indexOf(a.category)
      const bIndex = popularProviders.indexOf(b.category)
      const aPopular = aIndex >= 0
      const bPopular = bIndex >= 0

      if (aPopular && !bPopular) return -1

      if (!aPopular && bPopular) return 1

      if (aPopular && bPopular) return aIndex - bIndex

      const aName = a.items[0].provider.name
      const bName = a.items[0] ? (b.items[0]?.provider.name ?? "") : ""

      return aName.localeCompare(bName)
    },
  })

  function ProviderModelsInline(inlineProps: { providerID: string }) {
    const items = () => list.grouped.latest.find((group) => group.category === inlineProps.providerID)?.items ?? []

    return (
      <Show when={items().length > 0}>
        <div
          data-component="provider-inline-models"
          class="ms-2.5 mb-1 flex flex-col divide-y divide-v2-border-border-muted/30 border-l border-v2-border-border-muted/60 ps-4"
        >
          <For each={items()}>
            {(item) => {
              const key = { providerID: item.provider.id, modelID: item.id }

              return (
                <div class="flex min-h-9 items-center justify-between gap-3 py-1.5">
                  <span class="min-w-0 truncate text-[13px] text-v2-text-text-base">{item.name}</span>
                  <div class="flex shrink-0 items-center gap-2">
                    <Show when={item.provider.id !== "local"}>
                      <ModelModalitySelect
                        providerID={item.provider.id}
                        modelID={item.id}
                        onModalityChange={(prev, next) => {
                          const fullKey = `${item.provider.id}/${item.id}`

                          if (prev !== "text") syncModalityDefault(prev)

                          if (next !== "text") syncModalityDefault(next, models.visible(key) ? fullKey : undefined)
                        }}
                      />
                      <ModelProtocolSelect providerID={item.provider.id} modelID={item.id} />
                    </Show>
                    <Switch
                      checked={models.visible(key)}
                      onChange={(checked) => {
                        models.setVisibility(key, checked)

                        if (item.provider.id === "local") return
                        const modality = effectiveModelModality(item.provider.id, item.id)

                        if (modality === "text") return
                        syncModalityDefault(modality, checked ? `${item.provider.id}/${item.id}` : undefined)
                      }}
                      hideLabel
                    >
                      {item.name}
                    </Switch>
                  </div>
                </div>
              )
            }}
          </For>
        </div>
      </Show>
    )
  }

  return (
    <div class="ms-2.5 border-l border-v2-border-border-muted/70 ps-4">
      <SettingsProviders
        directory={undefined}
        embedded
        filter={effectiveFilter()}
        onRegisterAdd={props.onRegisterAdd}
        hasMatchingModels={(providerID) =>
          !effectiveFilter()
            ? true
            : list.grouped.latest.some((group) => group.category === providerID && group.items.length > 0)
        }
        renderModels={(providerID) => <ProviderModelsInline providerID={providerID} />}
      />
    </div>
  )
}

export const SettingsModels: Component<{
  active?: boolean
  provider?: string
  onReveal?: () => void
  headerAction?: JSX.Element
}> = (props) => {
  const language = useLanguage()
  const dialog = useDialog()
  const global = useGlobal()
  const surface = useSettingsSurface()
  const inventory = useSettingsServers()

  const [query, setQuery] = createSignal("")
  const [expandedDevices, setExpandedDevices] = createStore<Record<string, boolean>>({})
  const [addProviderHandlers, setAddProviderHandlers] = createStore<Record<string, (() => void) | undefined>>({})

  const selectServer = (server: ServerConnection.Any) => {
    const key = ServerConnection.key(server)
    surface.selectServer(key)
    setExpandedDevices(key, true)
  }

  const addServer = () => void dialog.push(() => <DialogServer mode="add" onSave={selectServer} />)

  const isReachable = (entry: SettingsServer) =>
    settingsServerReachable(entry, global.servers.health[entry.key]) && !!entry.connection

  const deviceMatches = (entry: SettingsServer) => {
    const q = query().trim().toLowerCase()

    if (!q) return true

    return entry.name.toLowerCase().includes(q) || entry.key.toLowerCase().includes(q)
  }

  const isDeviceExpanded = (entry: SettingsServer) =>
    Boolean(query().trim()) || (expandedDevices[entry.key] ?? !entry.source)

  const toggleDevice = (key: string, defaultExpanded = false) => {
    const current = expandedDevices[key] ?? defaultExpanded
    setExpandedDevices(key, !current)
  }

  return (
    <>
      <div class="settings-tab-header settings-tab-header--stacked">
        <div class="settings-tab-header-row">
          <div class="flex min-w-0 items-center">
            <h2 class="settings-tab-title">{language.tr("模型", "Models")}</h2>
          </div>
          <div class="settings-tab-header-actions">
            <AddServerMenu onAddServer={addServer} />
          </div>
        </div>
        <SettingsSearchField
          value={query()}
          active={props.active ?? true}
          onInput={setQuery}
          placeholder={language.tr("搜索设备、供应商或模型...", "Search devices, providers, or models...")}
        />
      </div>

      <div class="settings-tab-body settings-models">
        <SettingsList variant="catalog">
          <div class="flex flex-col divide-y divide-v2-border-border-base">
            <For each={inventory()}>
              {(entry) => (
                <div class="flex flex-col py-1" data-component="settings-device-model-group" aria-label={entry.name}>
                  <div
                    class="flex min-h-11 cursor-pointer select-none items-center gap-2 rounded-md px-1 transition-colors hover:bg-v2-overlay-simple-overlay-hover/40"
                    onClick={(event) => {
                      if (
                        event.target instanceof Element &&
                        event.target.closest(".settings-servers-actions, button, [role='button'], [role='menuitem']")
                      ) {
                        return
                      }
                      toggleDevice(entry.key, !entry.source)
                    }}
                  >
                    <button
                      type="button"
                      data-action={`device-toggle-${entry.key}`}
                      aria-expanded={isDeviceExpanded(entry)}
                      class="flex size-5 shrink-0 items-center justify-center rounded text-v2-icon-icon-muted hover:text-v2-icon-icon-base focus-visible:outline-none"
                      onClick={() => toggleDevice(entry.key, !entry.source)}
                    >
                      <Icon
                        name="chevron-down"
                        size="small"
                        class="shrink-0 transition-transform duration-150"
                        classList={{ "-rotate-90": !isDeviceExpanded(entry) }}
                      />
                    </button>
                    <div class="min-w-0 flex-1">
                      <ServerConnectionRow entry={entry} onServerChange={selectServer} />
                    </div>
                    <Show when={isDeviceExpanded(entry) && isReachable(entry) && addProviderHandlers[entry.key]}>
                      {(openAdd) => (
                        <Button
                          size="small"
                          variant="ghost-muted"
                          icon="plus"
                          data-action={`device-provider-add-${entry.key}`}
                          onClick={() => openAdd()()}
                        >
                          {language.tr("新增供应商", "Add Provider")}
                        </Button>
                      )}
                    </Show>
                  </div>

                  <Show when={isDeviceExpanded(entry)}>
                    <div class="pb-1.5 ps-3">
                      <Show
                        when={isReachable(entry) ? entry.connection : undefined}
                        keyed
                        fallback={
                          <div class="ms-2.5 border-l border-v2-border-border-muted/70 py-2 ps-4 text-12-regular text-v2-text-text-muted">
                            {language.tr(
                              "当前设备未连接，请先在上方连接或检查 SSH 配置。",
                              "This device is currently disconnected. Please connect above or check SSH settings.",
                            )}
                          </div>
                        }
                      >
                        {(conn) => (
                          <SettingsServerDataScope server={conn}>
                            <DeviceProvidersSection
                              server={conn}
                              query={query()}
                              deviceMatched={deviceMatches(entry)}
                              syncDefaultsOnMount={!entry.source || inventory().length === 1}
                              onRegisterAdd={(fn) => setAddProviderHandlers(entry.key, () => fn)}
                            />
                          </SettingsServerDataScope>
                        )}
                      </Show>
                    </div>
                  </Show>
                </div>
              )}
            </For>
          </div>
        </SettingsList>
      </div>
    </>
  )
}
