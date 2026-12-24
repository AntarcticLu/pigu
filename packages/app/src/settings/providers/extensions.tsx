import { Predicate } from "effect"
import { Component, For, Show, createEffect, createMemo, createSignal, onCleanup, type JSX } from "solid-js"
import { createStore } from "solid-js/store"
import { useDialog } from "@opencode/ui/context/dialog"
import { Icon } from "@opencode/ui/icon"
import { Button } from "@opencode/ui/button"
import { Switch } from "@opencode/ui/switch"
import { Tabs } from "@opencode/ui/tabs"
import { TextInput } from "@opencode/ui/text-input"
import { TruncatedText } from "@opencode/ui/truncated-text"
import { useLanguage } from "@/runtime/i18n/language"
import { useData } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { useMcpToggle } from "@/providers/connect/mcp"
import { DialogMcp } from "@/providers/connect/mcp-dialog"
import { builtins } from "@/runtime/plugin/builtins"
import { createDesktopPluginInstaller } from "@/runtime/plugin/desktop-native"
import { usePluginHost } from "@/runtime/plugin/host"
import { usePlatform } from "@/runtime/platform/platform"
import { SettingsList } from "@/settings/list"
import type { SettingsView } from "@/settings/surface"
import { showToast } from "@/shell/notifications/toast"
import {
  localizeSkillDescription,
  resolveSkillOrigin,
  skillScopeKey,
  useExtensionScopeStore,
  type ScopedSkillInfo,
} from "@/shell/titlebar/extension-scope-store"
import "@/settings/settings.css"
import "@/shell/search-list.css"

const statusLabels = {
  connected: "mcp.status.connected",
  failed: "mcp.status.failed",
  needs_auth: "mcp.status.needs_auth",
  disabled: "mcp.status.disabled",
} as const

type McpDisplayRow = {
  name: string
  status: "connected" | "failed" | "needs_auth" | "disabled" | "pending"
  integrationID?: string
  type: "local" | "remote"
  command: string
  url: string
  custom: boolean
}

type P3PluginRow = {
  id: string
  name: string
  description: string
  enabled: boolean
  version?: string
  manifestUrl?: string
  error?: string
}

export const SettingsExtensions: Component<{
  directory?: string
  subtab?: SettingsView["subtab"]
  onSubtab: (value: SettingsView["subtab"]) => void
  headerAction?: JSX.Element
}> = (props) => {
  const language = useLanguage()
  const serverSdk = useServerSDK()
  const data = useData()
  const dialog = useDialog()
  const platform = usePlatform()
  const host = usePluginHost()
  const installer = createDesktopPluginInstaller(platform.plugins)
  const scopeStore = useExtensionScopeStore()
  const location = () => (props.directory ? { directory: props.directory } : data.location.default())
  const toggleMcp = useMcpToggle(() => props.directory)

  const [mcpForm, setMcpForm] = createStore<{
    open: boolean
    editingName: string
    name: string
    type: "local" | "remote"
    command: string
    url: string
    query: string
    saving: boolean
  }>({
    open: false,
    editingName: "",
    name: "",
    type: "local",
    command: "",
    url: "",
    query: "",
    saving: false,
  })

  const [pluginQuery, setPluginQuery] = createSignal("")
  const [pluginDragging, setPluginDragging] = createSignal(false)
  const [pluginBusy, setPluginBusy] = createSignal(false)
  const [updatingPluginId, setUpdatingPluginId] = createSignal("")

  const [skillForm, setSkillForm] = createStore({
    open: false,
    editingKey: "",
    name: "",
    description: "",
    content: "",
    query: "",
  })

  createEffect(() => {
    if (serverSdk.connection.status() !== "connected") return
    const ref = location()
    void data.location.mcp.server.sync(data.location.default()).catch(() => undefined)
    void data.location.provider.sync(ref).catch(() => undefined)
    void data.location.model.sync(ref).catch(() => undefined)

    if (props.directory) void data.location.mcp.server.sync(ref).catch(() => undefined)
  })

  // Ensure custom MCP servers saved in the store are registered with the live backend.
  createEffect(() => {
    if (serverSdk.connection.status() !== "connected") return

    for (const custom of scopeStore.customMcps()) {
      const config =
        custom.type === "remote"
          ? { type: "remote" as const, url: custom.url ?? "", disabled: !custom.enabled }
          : {
              type: "local" as const,
              command: (custom.command ?? "").trim().split(/\s+/).filter(Boolean),
              disabled: !custom.enabled,
            }

      void serverSdk.api.experimental.mcp
        .add({
          server: custom.name,
          config,
          location: data.location.default(),
        })
        .catch(() => undefined)
    }
  })

  const mcps = createMemo<McpDisplayRow[]>(() => {
    const active = data.location.mcp.server.list(location())

    const serverItems = (data.location.mcp.server.list(data.location.default()) ?? []).map(
      (server) => active?.find((item) => item.name === server.name) ?? server,
    )

    const customByName = new Map(scopeStore.customMcps().map((item) => [item.name, item]))
    const byName = new Map<string, McpDisplayRow>()

    for (const item of serverItems) {
      if (scopeStore.isMcpRemoved(item.name)) continue
      const custom = customByName.get(item.name)
      byName.set(item.name, {
        name: item.name,
        status: item.status.status,
        integrationID: item.integrationID,
        type: custom?.type ?? "local",
        command: custom?.command ?? "",
        url: custom?.url ?? "",
        custom: Boolean(custom),
      })
    }

    for (const custom of scopeStore.customMcps()) {
      if (scopeStore.isMcpRemoved(custom.name) || byName.has(custom.name)) continue
      byName.set(custom.name, {
        name: custom.name,
        status: custom.enabled ? "connected" : "disabled",
        type: custom.type,
        command: custom.command ?? "",
        url: custom.url ?? "",
        custom: true,
      })
    }

    return Array.from(byName.values()).toSorted((a, b) => a.name.localeCompare(b.name))
  })

  const filteredMcps = createMemo(() => {
    const q = mcpForm.query.trim().toLowerCase()

    if (!q) return mcps()

    return mcps().filter(
      (item) =>
        item.name.toLowerCase().includes(q) ||
        item.command.toLowerCase().includes(q) ||
        item.url.toLowerCase().includes(q),
    )
  })

  const toggle = (name: string) => {
    if (toggleMcp.isPending) return
    toggleMcp.mutate(name)
  }

  const resetMcpForm = () => {
    setMcpForm({
      open: false,
      editingName: "",
      name: "",
      type: "local",
      command: "",
      url: "",
      saving: false,
    })
  }

  const openEditMcp = (item: McpDisplayRow) => {
    setMcpForm({
      open: true,
      editingName: item.name,
      name: item.name,
      type: item.type,
      command: item.command,
      url: item.url,
    })
  }

  const saveMcp = async () => {
    const name = mcpForm.name.trim()
    const command = mcpForm.command.trim()
    const url = mcpForm.url.trim()

    if (!name) return

    if (mcpForm.type === "local" && !command) return

    if (mcpForm.type === "remote" && !url) return

    setMcpForm("saving", true)

    const config =
      mcpForm.type === "remote"
        ? { type: "remote" as const, url }
        : { type: "local" as const, command: command.split(/\s+/).filter(Boolean) }

    if (mcpForm.editingName && mcpForm.editingName !== name) {
      await serverSdk.api.experimental.mcp
        .remove({ server: mcpForm.editingName, location: location() })
        .catch(() => undefined)
    }

    await serverSdk.api.experimental.mcp.add({ server: name, config, location: location() }).catch(() => undefined)
    scopeStore.saveCustomMcp(
      {
        name,
        type: mcpForm.type,
        command: mcpForm.type === "local" ? command : undefined,
        url: mcpForm.type === "remote" ? url : undefined,
        enabled: true,
      },
      mcpForm.editingName || undefined,
    )
    data.location.mcp.server.invalidate(data.location.default())
    void data.location.mcp.server.sync(data.location.default()).catch(() => undefined)
    resetMcpForm()
    showToast({ variant: "success", title: language.tr("MCP 已保存", "MCP saved") })
  }

  const deleteMcp = async (name: string) => {
    scopeStore.removeMcp(name)
    await serverSdk.api.experimental.mcp.remove({ server: name, location: location() }).catch(() => undefined)
    data.location.mcp.server.invalidate(data.location.default())
    void data.location.mcp.server.sync(data.location.default()).catch(() => undefined)
    showToast({ variant: "success", title: language.tr("MCP 已删除", "MCP deleted") })
  }

  // P3 Desktop GUI plugins live on the local Pigu Desktop host and remain mounted regardless of
  // which server (local or remote SSH) is selected in Settings.
  const hasDesktopPlugins = () => !!platform.plugins

  const plugins = createMemo<P3PluginRow[]>(() => {
    if (!hasDesktopPlugins()) return []
    const builtinSet = new Set(builtins.map((item) => item.id))

    return host
      .installed()
      .filter((inst) => !inst.builtin && !builtinSet.has(inst.id))
      .map((inst) => ({
        id: inst.id,
        name: inst.name || inst.id,
        description: inst.description ?? "",
        enabled: inst.enabled,
        version: inst.version,
        manifestUrl: inst.manifestUrl,
        error: inst.error,
      }))
      .toSorted((a, b) => {
        if (a.enabled !== b.enabled) return a.enabled ? -1 : 1

        return a.name.localeCompare(b.name)
      })
  })

  const filteredPlugins = createMemo(() => {
    const q = pluginQuery().trim().toLowerCase()

    if (!q) return plugins()

    return plugins().filter(
      (item) =>
        item.name.toLowerCase().includes(q) ||
        item.id.toLowerCase().includes(q) ||
        item.description.toLowerCase().includes(q),
    )
  })

  const togglePlugin = (item: P3PluginRow, enabled: boolean) => {
    const manager = platform.plugins?.manager

    if (!manager) return
    void (enabled ? manager.enable(item.id) : manager.disable(item.id)).catch(() => undefined)
  }

  const installDesktopPluginFromPath = async (localPath: string) => {
    if (!installer) return
    setPluginBusy(true)
    const installed = await installer.installFromPath(localPath).catch((err: unknown) => {
      showToast({
        variant: "error",
        title: language.tr("安装插件失败", "Plugin install failed"),
        description: err instanceof Error ? err.message : String(err),
      })

      return undefined
    })
    setPluginBusy(false)
    if (!installed) return
    showToast({
      variant: "success",
      title: language.tr(`已安装插件 ${installed.name ?? installed.id}`, `Installed ${installed.name ?? installed.id}`),
      description: installed.version ? `v${installed.version}` : undefined,
    })
  }

  // Listen for native OS drag-and-drop of `.zip` / `.p3` archives or plugin folders while on the Plugins tab.
  createEffect(() => {
    if (!hasDesktopPlugins() || !installer || (props.subtab ?? "mcps") !== "plugins") {
      setPluginDragging(false)

      return
    }

    const onDragEnter = () => setPluginDragging(true)
    const onDragLeave = () => setPluginDragging(false)
    const onPathDrop = (event: Event) => {
      setPluginDragging(false)
      if (!(event instanceof CustomEvent)) return
      const detail = event.detail as { paths?: unknown } | undefined
      const paths = Array.isArray(detail?.paths)
        ? detail.paths.filter((item): item is string => typeof item === "string" && item.trim().length > 0)
        : []
      if (paths.length === 0) return
      event.preventDefault()
      void (async () => {
        for (const dropped of paths) {
          await installDesktopPluginFromPath(dropped)
        }
      })()
    }

    window.addEventListener("pigu:drag-enter", onDragEnter)
    window.addEventListener("pigu:drag-leave", onDragLeave)
    window.addEventListener("pigu:path-drop", onPathDrop)
    onCleanup(() => {
      setPluginDragging(false)
      window.removeEventListener("pigu:drag-enter", onDragEnter)
      window.removeEventListener("pigu:drag-leave", onDragLeave)
      window.removeEventListener("pigu:path-drop", onPathDrop)
    })
  })

  const updateDesktopPlugin = async (id: string) => {
    if (!installer) return
    setUpdatingPluginId(id)
    const res = await installer.update(id).catch((err: unknown) => {
      showToast({
        variant: "error",
        title: language.tr("检查更新失败", "Update failed"),
        description: err instanceof Error ? err.message : String(err),
      })

      return undefined
    })
    setUpdatingPluginId("")
    if (!res) return
    showToast({
      variant: "success",
      title: res.updated
        ? language.tr(`插件 ${id} 已更新${res.version ? `至 v${res.version}` : ""}`, `Updated ${id}${res.version ? ` to v${res.version}` : ""}`)
        : language.tr(`插件 ${id} 已是最新版本`, `${id} is already up to date`),
    })
  }

  const reloadDesktopPlugin = (id: string) => {
    host.reload(id)
    void platform.plugins?.manager.reload(id).catch(() => undefined)
    showToast({ title: language.tr(`已重载插件 ${id}`, `Reloaded ${id}`) })
  }

  const deletePlugin = async (item: P3PluginRow) => {
    if (!installer) return
    const ok = await installer.uninstall(item.id).catch((err: unknown) => {
      showToast({
        variant: "error",
        title: language.tr("卸载插件失败", "Uninstall failed"),
        description: err instanceof Error ? err.message : String(err),
      })

      return false
    })

    if (!ok) return
    showToast({ variant: "success", title: language.tr(`已卸载插件 ${item.name}`, `Uninstalled ${item.name}`) })
  }

  createEffect(() => {
    if (serverSdk.connection.status() !== "connected") return
    void data.location.skill.sync().catch(() => undefined)
  })

  const skills = createMemo<ScopedSkillInfo[]>(() => scopeStore.mergeSkills(data.location.skill.list() ?? []))

  const filteredSkills = createMemo(() => {
    const q = skillForm.query.trim().toLowerCase()

    if (!q) return skills()

    return skills().filter((skill) => {
      const desc = localizeSkillDescription(skill, language.locale()).toLowerCase()

      return skill.name.toLowerCase().includes(q) || desc.includes(q) || skill.path.toLowerCase().includes(q)
    })
  })

  const resetSkillForm = () => {
    setSkillForm({
      open: false,
      editingKey: "",
      name: "",
      description: "",
      content: "",
    })
  }

  const openEditSkill = (skill: ScopedSkillInfo) => {
    const key = skillScopeKey(skill)
    const custom = scopeStore.customSkills().find((item) => item.id === key || item.name === skill.name)
    setSkillForm({
      open: true,
      editingKey: key,
      name: skill.name,
      description: custom?.description ?? localizeSkillDescription(skill, language.locale()),
      content: custom?.content ?? skill.content ?? "",
    })
  }

  const saveSkill = () => {
    const name = skillForm.name.trim()

    if (!name) return
    const id = `custom:${name}`
    scopeStore.saveCustomSkill(
      {
        id,
        name,
        description: skillForm.description.trim(),
        content: skillForm.content.trim(),
        path: `custom://${name}/SKILL.md`,
      },
      skillForm.editingKey || undefined,
    )
    resetSkillForm()
    showToast({ variant: "success", title: language.tr("技能已保存", "Skill saved") })
  }

  const deleteSkill = (skill: ScopedSkillInfo) => {
    scopeStore.removeSkill(skill)
    showToast({ variant: "success", title: language.tr("技能已删除", "Skill deleted") })
  }

  const copySkillMarkdown = async (skill: ScopedSkillInfo) => {
    const desc = localizeSkillDescription(skill, language.locale())
    const markdown = `---\nname: ${skill.name}\ndescription: ${desc}\n---\n\n${skill.content ?? ""}`
    await navigator.clipboard.writeText(markdown).then(
      () =>
        showToast({
          variant: "success",
          title: language.tr(`已复制技能 ${skill.name}`, `Copied skill ${skill.name}`),
        }),
      () =>
        showToast({
          variant: "error",
          title: language.tr("复制失败", "Copy failed"),
        }),
    )
  }

  const activeSubtab = () => props.subtab ?? "mcps"

  const activeSearchQuery = () => {
    if (activeSubtab() === "plugins") return pluginQuery()
    if (activeSubtab() === "skills") return skillForm.query
    return mcpForm.query
  }

  const setActiveSearchQuery = (value: string) => {
    if (activeSubtab() === "plugins") {
      setPluginQuery(value)

      return
    }

    if (activeSubtab() === "skills") {
      setSkillForm("query", value)

      return
    }

    setMcpForm("query", value)
  }

  const activeSearchPlaceholder = () => {
    if (activeSubtab() === "plugins") return language.tr("搜索插件...", "Search plugins...")
    if (activeSubtab() === "skills") return language.tr("搜索技能...", "Search skills...")
    return language.tr("搜索 MCP...", "Search MCPs...")
  }

  return (
    <>
      <div class="settings-tab-header">
        <div class="settings-tab-header-row">
          <div class="flex min-w-0 flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.tab.extensions")}</h2>
          </div>
          <div class="settings-tab-header-actions flex items-center gap-2">{props.headerAction}</div>
        </div>
      </div>

      <div class="settings-tab-body">
        <Tabs
          variant="pill"
          value={activeSubtab()}
          onChange={(value) => {
            if (value === "mcps" || value === "plugins" || value === "skills") props.onSubtab(value)
          }}
          class="settings-extensions-tabs settings-subtabs"
        >
          <div class="flex flex-wrap items-center justify-between gap-3">
            <Tabs.List class="shrink-0">
              <Tabs.Trigger value="mcps">
                {language.t("settings.extensions.tab.mcps")} ({mcps().length})
              </Tabs.Trigger>
              <Tabs.Trigger value="plugins">
                {language.t("settings.extensions.tab.plugins")} ({plugins().length})
              </Tabs.Trigger>
              <Tabs.Trigger value="skills">
                {language.t("settings.extensions.tab.skills")} ({skills().length})
              </Tabs.Trigger>
            </Tabs.List>
            <div class="min-w-[160px] flex-1 max-w-[240px]">
              <TextInput
                type="search"
                class="!w-full self-stretch"
                value={activeSearchQuery()}
                onInput={(event) => setActiveSearchQuery(event.currentTarget.value)}
                placeholder={activeSearchPlaceholder()}
                showClearButton={activeSearchQuery().length > 0}
                onClearClick={() => setActiveSearchQuery("")}
              />
            </div>
          </div>

          <Tabs.Content value="mcps">
            <div class="settings-section flex flex-col gap-3">
              <Show when={mcpForm.open}>
                <div class="flex flex-col gap-2.5 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3">
                  <div class="flex items-center justify-between">
                    <span class="text-12-medium text-v2-text-text-base">
                      {mcpForm.editingName
                        ? `${language.tr("编辑 MCP", "Edit MCP")}: ${mcpForm.editingName}`
                        : language.tr("新增 MCP 服务", "Add MCP Server")}
                    </span>
                    <div class="flex items-center gap-1">
                      <Button
                        size="small"
                        variant={mcpForm.type === "local" ? "outline" : "ghost"}
                        onClick={() => setMcpForm("type", "local")}
                      >
                        {language.tr("本地命令", "Local Command")}
                      </Button>
                      <Button
                        size="small"
                        variant={mcpForm.type === "remote" ? "outline" : "ghost"}
                        onClick={() => setMcpForm("type", "remote")}
                      >
                        {language.tr("远程 URL", "Remote URL")}
                      </Button>
                    </div>
                  </div>
                  <TextInput
                    class="!w-full self-stretch"
                    value={mcpForm.name}
                    onInput={(event) => setMcpForm("name", event.currentTarget.value)}
                    placeholder={language.tr("MCP 名称（例如 filesystem）", "MCP name (e.g. filesystem)")}
                  />
                  <Show
                    when={mcpForm.type === "local"}
                    fallback={
                      <TextInput
                        class="!w-full self-stretch"
                        value={mcpForm.url}
                        onInput={(event) => setMcpForm("url", event.currentTarget.value)}
                        placeholder={language.tr("远程 MCP 地址（例如 https://example.com/mcp）", "Remote MCP URL (e.g. https://example.com/mcp)")}
                      />
                    }
                  >
                    <TextInput
                      class="!w-full self-stretch"
                      value={mcpForm.command}
                      onInput={(event) => setMcpForm("command", event.currentTarget.value)}
                      placeholder={language.tr("启动命令（例如 npx -y @modelcontextprotocol/server-filesystem /path）", "Command (e.g. npx -y @modelcontextprotocol/server-filesystem /path)")}
                    />
                  </Show>
                  <div class="flex items-center justify-end gap-2">
                    <Button size="small" variant="ghost" onClick={resetMcpForm}>
                      {language.tr("取消", "Cancel")}
                    </Button>
                    <Button size="small" variant="contrast" disabled={mcpForm.saving} onClick={() => void saveMcp()}>
                      {language.tr("保存配置", "Save")}
                    </Button>
                  </div>
                </div>
              </Show>

              <SettingsList variant="catalog">
                <For each={filteredMcps()}>
                  {(item) => {
                    const busy = () => {
                      const target = toggleMcp.isPending ? toggleMcp.variables : undefined

                      return (Predicate.isString(target) ? target : target?.name) === item.name
                    }

                    const label = () =>
                      item.status === "pending" ? undefined : language.t(statusLabels[item.status])

                    return (
                      <div class="settings-extension-row settings-mcp-row" data-status={item.status}>
                        <div class="settings-extension-lead min-w-0 flex-1">
                          <span class="settings-mcp-status">
                            <span class="mcp-status-dot" data-status={item.status} aria-hidden="true" />
                          </span>
                          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                            <TruncatedText text={item.name} class="settings-extension-name" />
                            <Show when={item.command || item.url}>
                              <span class="truncate text-11-regular text-v2-text-text-faint">
                                {item.type === "remote" ? item.url : item.command}
                              </span>
                            </Show>
                          </div>
                        </div>
                        <div class="settings-extension-trailing flex items-center gap-1.5">
                          <Show when={item.status === "failed"}>
                            <Button
                              size="small"
                              variant="ghost-muted"
                              class="mcp-status-action"
                              aria-label={language.t("dialog.mcp.error.viewLabel", { name: item.name })}
                              onClick={() =>
                                dialog.show(() => <DialogMcp directory={location().directory} server={item.name} />)
                              }
                            >
                              {language.t("dialog.mcp.error.view")}
                            </Button>
                          </Show>
                          <Button size="small" variant="ghost-muted" onClick={() => openEditMcp(item)}>
                            {language.tr("编辑", "Edit")}
                          </Button>
                          <Button size="small" variant="ghost-muted" onClick={() => void deleteMcp(item.name)}>
                            {language.tr("删除", "Delete")}
                          </Button>
                          <Show
                            when={item.status === "needs_auth" && item.integrationID}
                            fallback={
                              <Switch
                                checked={item.status !== "disabled"}
                                disabled={item.status === "pending" || busy()}
                                description={label()}
                                class="[&_[data-slot=switch-description]]:sr-only"
                                onChange={(enabled) => {
                                  if (toggleMcp.isPending) return
                                  toggleMcp.mutate({ name: item.name, enabled })
                                }}
                              >
                                <span class="sr-only">{item.name}</span>
                              </Switch>
                            }
                          >
                            <Button
                              size="small"
                              variant="ghost-muted"
                              class="mcp-status-action"
                              disabled={busy()}
                              aria-busy={busy()}
                              aria-label={language.t("dialog.mcp.signIn.open", { name: item.name })}
                              onClick={() => toggle(item.name)}
                            >
                              {language.t(busy() ? "dialog.mcp.signingIn" : "dialog.mcp.signIn")}
                            </Button>
                          </Show>
                        </div>
                      </div>
                    )
                  }}
                </For>
              </SettingsList>
            </div>
          </Tabs.Content>

          <Tabs.Content value="plugins">
            <div class="settings-section flex flex-col gap-3">
              <Show
                when={filteredPlugins().length > 0}
                fallback={
                  <div class="py-10 text-center text-12-regular text-v2-text-text-muted">
                    {pluginQuery().trim()
                      ? language.tr("未找到匹配的插件", "No matching plugins")
                      : language.tr(
                          "暂无已安装插件，直接将 .zip / .p3 压缩包或插件文件夹拖入窗口即可安装",
                          "No plugins installed. Drag and drop a .zip / .p3 archive or plugin folder into this window to install.",
                        )}
                  </div>
                }
              >
                <SettingsList variant="catalog">
                  <For each={filteredPlugins()}>
                    {(item) => (
                      <div class="settings-extension-row">
                        <div class="settings-extension-lead min-w-0 flex-1">
                          <Icon name="cube" class="text-v2-icon-icon-muted shrink-0" />
                          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                            <div class="flex items-center gap-1.5">
                              <span class="settings-extension-name truncate">{item.name}</span>
                              <span class="shrink-0 rounded bg-violet-500/15 px-1.5 py-0.5 text-[10px] leading-none font-medium text-violet-500 dark:text-violet-400">
                                P3
                              </span>
                              <Show when={item.version}>
                                {(ver) => (
                                  <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1.5 py-0.5 text-[10px] leading-none text-v2-text-text-muted">
                                    v{ver()}
                                  </span>
                                )}
                              </Show>
                              <Show when={item.error}>
                                <span class="shrink-0 rounded bg-red-500/15 px-1.5 py-0.5 text-[10px] leading-none font-medium text-red-500">
                                  {language.tr("加载异常", "Load error")}
                                </span>
                              </Show>
                            </div>
                            <Show when={item.error || item.description}>
                              <span
                                class="truncate text-11-regular"
                                classList={{
                                  "text-red-500": Boolean(item.error),
                                  "text-v2-text-text-faint": !item.error,
                                }}
                              >
                                {item.error ?? item.description}
                              </span>
                            </Show>
                          </div>
                        </div>
                        <div class="settings-extension-trailing flex items-center gap-1.5">
                          <Show when={item.manifestUrl}>
                            <Button
                              size="small"
                              variant="ghost-muted"
                              disabled={updatingPluginId() === item.id}
                              onClick={() => void updateDesktopPlugin(item.id)}
                            >
                              {updatingPluginId() === item.id
                                ? language.tr("更新中...", "Updating...")
                                : language.tr("更新", "Update")}
                            </Button>
                          </Show>
                          <Button size="small" variant="ghost-muted" onClick={() => reloadDesktopPlugin(item.id)}>
                            {language.tr("重载", "Reload")}
                          </Button>
                          <Button size="small" variant="ghost-muted" onClick={() => void deletePlugin(item)}>
                            {language.tr("卸载", "Uninstall")}
                          </Button>
                          <Switch
                            hideLabel
                            checked={item.enabled}
                            onChange={(next) => togglePlugin(item, next)}
                          >
                            {item.name}
                          </Switch>
                        </div>
                      </div>
                    )}
                  </For>
                </SettingsList>
              </Show>
            </div>

            {/* Chrome-style drop overlay: appears only while dragging a plugin archive/folder over the window */}
            <Show when={hasDesktopPlugins() && installer && (pluginDragging() || pluginBusy())}>
              <div
                data-slot="p3-plugin-drop-overlay"
                class="pointer-events-none fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-6 backdrop-blur-[2px]"
              >
                <div class="flex max-w-md flex-col items-center gap-2 rounded-2xl border-2 border-dashed border-v2-icon-icon-accent bg-v2-background-bg-base/95 px-10 py-8 text-center shadow-[var(--v2-elevation-floating)]">
                  <Icon name="cube" class="size-7 text-v2-icon-icon-accent" />
                  <div class="text-14-medium text-v2-text-text-base">
                    {pluginBusy()
                      ? language.tr("正在校验并安装 P3 插件...", "Validating and installing P3 plugin...")
                      : language.tr("松手安装 P3 插件", "Drop to install P3 plugin")}
                  </div>
                  <div class="text-12-regular text-v2-text-text-muted">
                    {language.tr("支持 .zip / .p3 压缩包或插件文件夹", "Supports .zip / .p3 archive or plugin folder")}
                  </div>
                </div>
              </div>
            </Show>
          </Tabs.Content>

          <Tabs.Content value="skills">
            <div class="settings-section flex flex-col gap-3">
              <Show when={skillForm.open}>
                <div class="flex flex-col gap-2.5 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3">
                  <span class="text-12-medium text-v2-text-text-base">
                    {skillForm.editingKey
                      ? `${language.tr("编辑技能", "Edit Skill")}: ${skillForm.name}`
                      : language.tr("新增技能", "Add Skill")}
                  </span>
                  <TextInput
                    class="!w-full self-stretch"
                    value={skillForm.name}
                    onInput={(event) => setSkillForm("name", event.currentTarget.value)}
                    placeholder={language.tr("技能标识名称（例如 code-review）", "Skill ID (e.g. code-review)")}
                  />
                  <TextInput
                    class="!w-full self-stretch"
                    value={skillForm.description}
                    onInput={(event) => setSkillForm("description", event.currentTarget.value)}
                    placeholder={language.tr("技能简短描述", "Short description")}
                  />
                  <textarea
                    rows={4}
                    value={skillForm.content}
                    onInput={(event) => setSkillForm("content", event.currentTarget.value)}
                    placeholder={language.tr("输入技能指令内容 (SKILL.md)...", "Enter skill instructions (SKILL.md)...")}
                    class="w-full rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2.5 py-2 text-12-regular text-v2-text-text-base outline-none focus:border-v2-border-border-focus"
                  />
                  <div class="flex items-center justify-end gap-2">
                    <Button size="small" variant="ghost" onClick={resetSkillForm}>
                      {language.tr("取消", "Cancel")}
                    </Button>
                    <Button size="small" variant="contrast" onClick={saveSkill}>
                      {language.tr("保存技能", "Save Skill")}
                    </Button>
                  </div>
                </div>
              </Show>

              <SettingsList variant="catalog">
                <For each={filteredSkills()}>
                  {(skill) => {
                    const origin = () => resolveSkillOrigin(skill.path)
                    const enabled = () => scopeStore.isGlobalSkillEnabled(skill)
                    const desc = () => localizeSkillDescription(skill, language.locale())

                    return (
                      <div class="settings-extension-row">
                        <div class="settings-extension-lead min-w-0 flex-1">
                          <Icon name="post-skill" class="text-v2-icon-icon-muted shrink-0" />
                          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                            <div class="flex items-center gap-2">
                              <span
                                class="settings-extension-name truncate"
                                classList={{
                                  "text-v2-text-text-base": enabled(),
                                  "text-v2-text-text-faint": !enabled(),
                                }}
                              >
                                {skill.name}
                              </span>
                              <span
                                class={`shrink-0 rounded px-1.5 py-0.5 text-[10px] leading-none font-medium ${origin().class}`}
                              >
                                {origin().label}
                              </span>
                            </div>
                            <Show when={desc()}>
                              <span class="truncate text-11-regular text-v2-text-text-faint" title={desc()}>
                                {desc()}
                              </span>
                            </Show>
                          </div>
                        </div>
                        <div class="settings-extension-trailing flex items-center gap-1.5">
                          <Show
                            when={skill.path.startsWith("builtin://")}
                            fallback={
                              <>
                                <Button size="small" variant="ghost-muted" onClick={() => openEditSkill(skill)}>
                                  {language.tr("编辑", "Edit")}
                                </Button>
                                <Button size="small" variant="ghost-muted" onClick={() => deleteSkill(skill)}>
                                  {language.tr("删除", "Delete")}
                                </Button>
                              </>
                            }
                          >
                            <Button size="small" variant="ghost-muted" onClick={() => void copySkillMarkdown(skill)}>
                              {language.tr("复制", "Copy")}
                            </Button>
                          </Show>
                          <Switch
                            checked={enabled()}
                            hideLabel
                            onChange={(next) => scopeStore.setGlobalSkillEnabled(skill, next)}
                          >
                            {skill.name}
                          </Switch>
                        </div>
                      </div>
                    )
                  }}
                </For>
              </SettingsList>
            </div>
          </Tabs.Content>
        </Tabs>
      </div>
    </>
  )
}
