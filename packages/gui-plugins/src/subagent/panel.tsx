import type { Permission } from "@opencode/schema/permission"
import { Subagent } from "@opencode/schema/subagent"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogFooter, DialogHeader, DialogTitle } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { Slash } from "@opencode/ui/slash"
import { Spinner } from "@opencode/ui/spinner"
import { showToast } from "@opencode/ui/toast"
import { createMemo, createSignal, For, Match, Show, Switch, type Accessor } from "solid-js"
import { usePlugin, type MountedSession, type SessionScreen } from "@opencode/plugin/gui"
import { builtinContext } from "@opencode/plugin/gui/builtin"
import type SubagentPluginDefinition from "./index"

const SUPERVISOR_NODE_ID = "__supervisor__"

const ADD_NODE_ID = "__add__"

const DEFAULT_VARIANT_VALUE = "__default__"

function splitModelRef(raw: string | undefined) {
  const trimmed = raw?.trim() ?? ""

  if (!trimmed) return { base: "", variant: "" }
  const hash = trimmed.indexOf("#")

  if (hash <= 0) return { base: trimmed, variant: "" }

  return {
    base: trimmed.slice(0, hash).trim(),
    variant: trimmed.slice(hash + 1).trim(),
  }
}

function splitProviderModel(baseRef: string) {
  const slash = baseRef.indexOf("/")

  if (slash <= 0 || slash >= baseRef.length - 1) return undefined

  return {
    providerID: baseRef.slice(0, slash),
    modelID: baseRef.slice(slash + 1),
  }
}

function formatRunModel(model: { readonly providerID: string; readonly id: string; readonly variant?: string } | undefined) {
  if (!model) return undefined

  return `${model.providerID}/${model.id}${model.variant ? `#${model.variant}` : ""}`
}

function summarizePermissions(
  permissions: readonly Permission.Rule[],
  readOnly: boolean,
  t: (key: string) => string,
) {
  const labelFor = (action: string) => {
    if (action === "read") return t("perm.read")

    if (action === "grep" || action === "glob") return t("perm.search")

    if (action === "edit" || action === "patch") return t("perm.edit")

    if (action === "write") return t("perm.write")

    if (action === "shell") return t("perm.shell")

    if (action === "webfetch" || action === "websearch") return t("perm.web")

    if (action === "question") return t("perm.question")

    if (action === "subagent") return t("perm.subagent")

    if (action === "external_directory") return t("perm.externalDir")

    return action
  }

  const denyByDefault = permissions.some((rule) => rule.action === "*" && rule.resource === "*" && rule.effect === "deny")
  const allowed = new Set<string>()
  const denied = new Set<string>()
  const ask = new Set<string>()

  if (denyByDefault && readOnly) {
    denied.add(t("perm.edit"))
    denied.add(t("perm.write"))
  }

  if (!denyByDefault) {
    allowed.add(readOnly ? t("perm.readOnlyTools") : t("perm.allTools"))
  }

  for (const rule of permissions) {
    if (rule.action === "*") continue
    const label = labelFor(rule.action)

    if (rule.effect === "allow" && rule.resource === "*") {
      allowed.add(label)
      denied.delete(label)
    }

    if (rule.effect === "deny" && rule.resource === "*") {
      denied.add(label)
      allowed.delete(label)
    }

    if (rule.effect === "ask") {
      ask.add(rule.resource === "*" ? label : `${label} (${rule.resource})`)
    }
  }

  return {
    allowed: [...allowed],
    denied: [...denied],
    ask: [...ask],
  }
}

function ComposerStyleModelButton(props: {
  testId: string
  providerLabel?: string
  modelLabel: string
  muted?: boolean
  disabled?: boolean
  ariaLabel: string
  onClick: () => void
}) {
  return (
    <Button
      type="button"
      data-action={props.testId}
      variant="ghost-muted"
      size="normal"
      disabled={props.disabled}
      style={{ height: "28px" }}
      class="-ms-2.5 min-w-0 max-w-full justify-start ![font-weight:440]"
      aria-label={props.ariaLabel}
      onMouseDown={(event: MouseEvent) => event.preventDefault()}
      onClick={props.onClick}
    >
      <span class="flex min-w-0 whitespace-nowrap leading-4">
        <Show when={props.providerLabel}>
          {(name) => (
            <>
              <bdi class="min-w-0 shrink-[2] truncate text-v2-text-text-faint">{name()}</bdi>
              <Slash />
              <span class="sr-only">{" / "}</span>
            </>
          )}
        </Show>
        <bdi class="min-w-0 truncate" classList={{ "text-v2-text-text-muted": !!props.muted }}>
          {props.modelLabel}
        </bdi>
      </span>
      <span class="-ml-0.5 -mr-1 flex shrink-0">
        <Icon name="chevron-down" />
      </span>
    </Button>
  )
}

function ComposerStyleVariantMenu(props: {
  testId: string
  value: string
  defaultLabel: string
  variants: readonly string[]
  disabled?: boolean
  ariaLabel: string
  onChange: (value: string) => void
}) {
  const displayLabel = () => props.value || props.defaultLabel

  return (
    <Show when={props.variants.length > 0}>
      <Menu gutter={6} modal={false} placement="bottom-start">
        <Menu.Trigger
          as={Button}
          type="button"
          data-action={props.testId}
          variant="ghost-muted"
          size="normal"
          disabled={props.disabled}
          style={{ height: "28px" }}
          class="max-w-[180px] justify-start ![font-weight:440]"
          aria-label={props.ariaLabel}
        >
          <span class="truncate leading-5" classList={{ capitalize: !!props.value }}>
            {displayLabel()}
          </span>
          <span class="-ms-0.5 -me-1 flex shrink-0">
            <Icon name="chevron-down" />
          </span>
        </Menu.Trigger>
        <Menu.Portal>
          <Menu.Content>
            <Menu.RadioGroup
              value={props.value || DEFAULT_VARIANT_VALUE}
              onChange={(next) => props.onChange(next === DEFAULT_VARIANT_VALUE ? "" : next)}
            >
              <Menu.RadioItem value={DEFAULT_VARIANT_VALUE} closeOnSelect>
                {props.defaultLabel}
              </Menu.RadioItem>
              <For each={props.variants}>
                {(variant) => (
                  <Menu.RadioItem value={variant} class="capitalize" closeOnSelect>
                    {variant}
                  </Menu.RadioItem>
                )}
              </For>
            </Menu.RadioGroup>
          </Menu.Content>
        </Menu.Portal>
      </Menu>
    </Show>
  )
}

export default function SubagentPanelView(props: {
  session: MountedSession
  screen: SessionScreen
  snapshot: Accessor<Subagent.Snapshot | undefined>
  onSetModel: (input: { agentID: string; model: string }) => Promise<void>
  onSetEnabled: (input: { agentID: string; enabled: boolean }) => Promise<void>
  onOpenRun: (sessionID: string) => void
}) {
  const ctx = usePlugin<typeof SubagentPluginDefinition>()
  const builtin = builtinContext(ctx)
  const dialog = useDialog()
  const [savingAgent, setSavingAgent] = createSignal<string | undefined>(undefined)
  const [selectedRawID, setSelectedRawID] = createSignal<string | undefined>(undefined)
  const [detailsOpen, setDetailsOpen] = createSignal(false)

  const isStarted = () => !!props.session.id

  const supervisorRunning = () =>
    !!props.session.id && props.session.server.data.session.status(props.session.id) === "running"

  const liveChildren = createMemo(() => {
    if (!props.session.id) return []

    const serverChildren = props.session.server.data.session
      .list()
      .filter((item) => item.parentID === props.session.id)
      .toSorted((a, b) => b.time.updated - a.time.updated)

    if (serverChildren.length > 0) {
      return serverChildren.map((child) => {
        const rawStatus = props.session.server.data.session.status(child.id)
        const snapRun = props.snapshot()?.runs.find((item) => item.sessionID === child.id)
        const status: Subagent.RunStatus = rawStatus === "running" ? "running" : (snapRun?.status ?? "completed")

        return {
          sessionID: child.id,
          title: child.title || child.id,
          agent: child.agent ?? snapRun?.agent ?? "general",
          model: formatRunModel(child.model) ?? snapRun?.model,
          status,
        }
      })
    }

    return (props.snapshot()?.runs ?? []).map((item) => ({
      sessionID: item.sessionID,
      title: item.title,
      agent: item.agent,
      model: item.model,
      status: item.status,
    }))
  })

  const runStatsByAgent = createMemo(() => {
    const map = new Map<string, { running: number; total: number }>()

    for (const run of liveChildren()) {
      const current = map.get(run.agent) ?? { running: 0, total: 0 }
      current.total += 1

      if (run.status === "running") current.running += 1
      map.set(run.agent, current)
    }

    return map
  })

  const catalogModels = createMemo(() => {
    const ref = props.session.directory ? { directory: props.session.directory } : undefined

    return props.session.server.data.location.model.list(ref) ?? []
  })

  const catalogProviders = createMemo(() => {
    const ref = props.session.directory ? { directory: props.session.directory } : undefined

    return props.session.server.data.location.provider.list(ref) ?? []
  })

  const providerLabelFor = (providerID: string) => {
    if (providerID === "local") return ctx.t("roles.groupLocal")

    return catalogProviders().find((item) => item.id === providerID)?.name ?? providerID
  }

  const variantsForModelRef = (baseRef: string) => {
    const ref = splitProviderModel(baseRef)

    if (!ref) return []
    const found = catalogModels().find((item) => item.providerID === ref.providerID && item.id === ref.modelID)

    return found?.variants.map((item) => item.id) ?? []
  }

  const modelMetaForRef = (baseRef: string) => {
    const ref = splitProviderModel(baseRef)

    if (!ref) return { label: "", providerLabel: undefined }
    const found = catalogModels().find((item) => item.providerID === ref.providerID && item.id === ref.modelID)

    return {
      label: found?.name || ref.modelID,
      providerLabel: providerLabelFor(ref.providerID),
    }
  }

  const mainModel = createMemo(() => props.screen.composer.model())

  const mainModelValue = createMemo(() => {
    const current = mainModel()

    return current ? `${current.providerID}/${current.modelID}` : ""
  })

  const mainModelMeta = createMemo(() => modelMetaForRef(mainModelValue()))
  const mainModelVariants = createMemo(() => variantsForModelRef(mainModelValue()))

  const mainCardVariantLabel = () => {
    const variant = mainModel()?.variant

    if (variant) return variant

    return mainModelVariants().length > 0 ? ctx.t("variant.default") : ctx.t("variant.none")
  }

  const roles = createMemo(() => props.snapshot()?.roles ?? [])
  const activeRoles = createMemo(() => roles().filter((role) => role.enabled))
  const inactiveRoles = createMemo(() => roles().filter((role) => !role.enabled))

  const selectedID = createMemo(() => {
    const raw = selectedRawID()

    if (raw === SUPERVISOR_NODE_ID || raw === ADD_NODE_ID) return raw

    if (raw && activeRoles().some((role) => role.id === raw)) return raw

    return activeRoles()[0]?.id ?? ADD_NODE_ID
  })

  const selectedRole = createMemo(() => activeRoles().find((role) => role.id === selectedID()))

  const selectNode = (id: string) => {
    if (selectedID() !== id) setDetailsOpen(false)
    setSelectedRawID(id)
  }

  const templateChipTag = (role: Subagent.Role) => {
    if (role.id === "explore") return ctx.t("builtin.exploreTag")

    if (role.id === "general") return ctx.t("builtin.generalTag")

    return role.readOnly ? ctx.t("roles.readonly") : ctx.t("roles.custom")
  }

  const roleCardModelLabel = (role: Subagent.Role) => {
    const parsed = splitModelRef(role.projectModel)

    if (!parsed.base) return ctx.t("roles.inheritShort")

    return modelMetaForRef(parsed.base).label || parsed.base
  }

  const roleCardVariantLabel = (role: Subagent.Role) => {
    const parsed = splitModelRef(role.projectModel)

    if (parsed.variant) return parsed.variant

    const effectiveBase = parsed.base || mainModelValue()

    if (variantsForModelRef(effectiveBase).length === 0) return ctx.t("variant.none")

    return parsed.base ? ctx.t("variant.default") : ctx.t("variant.followMain")
  }

  const updateRoleModel = async (agentID: string, model: string) => {
    setSavingAgent(agentID)
    await props
      .onSetModel({ agentID, model })
      .then(() => {
        showToast({ variant: "success", title: ctx.t("roles.saved") })
      })
      .catch((cause: unknown) => {
        showToast({
          variant: "error",
          title: cause instanceof Error ? cause.message : String(cause),
        })
      })
    setSavingAgent(undefined)
  }

  const updateRoleEnabled = async (agentID: string, enabled: boolean) => {
    setSavingAgent(agentID)
    await props
      .onSetEnabled({ agentID, enabled })
      .then(() => {
        if (enabled) {
          setDetailsOpen(false)
          setSelectedRawID(agentID)
        }

        if (!enabled && selectedID() === agentID) {
          setDetailsOpen(false)
          setSelectedRawID(undefined)
        }

        showToast({
          variant: "success",
          title: enabled ? ctx.t("roles.added") : ctx.t("roles.removed"),
        })
      })
      .catch((cause: unknown) => {
        showToast({
          variant: "error",
          title: cause instanceof Error ? cause.message : String(cause),
        })
      })
    setSavingAgent(undefined)
  }

  const confirmRemoveRole = (role: Subagent.Role) => {
    void dialog.show(() => (
      <Dialog fit containerClass="!w-[280px] !min-w-0 !rounded-xl">
        <DialogHeader hideClose>
          <DialogTitle>{ctx.t("remove.confirmTitle", { name: role.name })}</DialogTitle>
        </DialogHeader>
        <DialogFooter>
          <Button
            type="button"
            data-action="subagent-remove-cancel"
            variant="ghost-muted"
            size="small"
            onClick={() => dialog.close()}
          >
            {ctx.t("remove.cancel")}
          </Button>
          <Button
            type="button"
            data-action="subagent-remove-confirm"
            variant="danger"
            size="small"
            onClick={() => {
              dialog.close()
              void updateRoleEnabled(role.id, false)
            }}
          >
            {ctx.t("remove.confirm")}
          </Button>
        </DialogFooter>
      </Dialog>
    ))
  }

  const fillComposerAndFocus = (template: string, toastTitle: string) => {
    const existing = props.screen.composer.text().trim()

    if (!existing) {
      props.screen.composer.setText(template)
    }

    if (existing && !existing.includes(template)) {
      props.screen.composer.insert(`\n\n${template}`)
    }

    props.screen.composer.focus()
    showToast({ variant: "default", title: toastTitle })
  }

  const startCreateViaChat = () => {
    fillComposerAndFocus(ctx.t("create.prompt"), ctx.t("create.filledToast"))
  }

  const startEditViaChat = (role: Subagent.Role) => {
    const prompt = ctx.t("edit.prompt", { id: role.id, name: role.name })
    fillComposerAndFocus(prompt, ctx.t("edit.filledToast"))
  }

  return (
    <div
      data-component="subagent-side-panel"
      data-scrollable=""
      class="flex h-full min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-4 py-4 text-[13px] text-v2-text-text-base"
    >
      {/* Upper Section: Centered Main Agent + Dashed Boundary + Centered Subagents */}
      <div data-component="subagent-topology" class="flex shrink-0 flex-col items-center gap-3">
        {/* Main Agent Block (no top-left icon, 3 rows: Supervisor / Model / Thinking) */}
        <div data-component="subagent-supervisor-section" class="flex w-full justify-center">
          <button
            type="button"
            data-component="subagent-supervisor-node"
            data-selected={selectedID() === SUPERVISOR_NODE_ID ? "true" : "false"}
            onClick={() => selectNode(SUPERVISOR_NODE_ID)}
            class="flex h-[80px] w-[152px] flex-col justify-between gap-1 rounded-xl border bg-v2-background-bg-layer-01 px-3 py-2.5 text-start transition-all hover:border-v2-border-border-hover"
            classList={{
              "border-v2-text-text-accent ring-1 ring-v2-text-text-accent/25": selectedID() === SUPERVISOR_NODE_ID,
              "border-v2-text-text-accent/60": selectedID() !== SUPERVISOR_NODE_ID && supervisorRunning(),
              "border-v2-border-border-base": selectedID() !== SUPERVISOR_NODE_ID && !supervisorRunning(),
            }}
          >
            <div class="flex items-center justify-between gap-1.5">
              <span class="truncate text-[12px] font-medium leading-4 text-v2-text-text-base">{ctx.t("main.name")}</span>
              <Show when={supervisorRunning()}>
                <span class="size-2 shrink-0 animate-pulse rounded-full bg-v2-text-text-accent" />
              </Show>
            </div>
            <span class="truncate text-[11px] leading-4 text-v2-text-text-muted">
              {mainModelMeta().label || ctx.t("main.placeholder")}
            </span>
            <span
              class="truncate text-[11px] leading-4 text-v2-text-text-faint"
              classList={{ capitalize: !!mainModel()?.variant }}
            >
              {mainCardVariantLabel()}
            </span>
          </button>
        </div>

        {/* Dashed Divider: right-aligned Main Agent above, Subagent below */}
        <div data-component="subagent-tier-divider" class="flex w-full shrink-0 flex-col">
          <div class="flex justify-end pb-1">
            <span class="text-[10px] font-medium leading-none text-v2-text-text-faint">{ctx.t("divider.main")}</span>
          </div>
          <div class="w-full border-t border-dashed border-v2-border-border-base" />
          <div class="flex justify-end pt-1">
            <span class="text-[10px] font-medium leading-none text-v2-text-text-faint">{ctx.t("divider.subagent")}</span>
          </div>
        </div>

        {/* Subagent Blocks (centered, no top-left icon, top-right × delete, 3 rows: Name / Model / Thinking) */}
        <div class="flex w-full flex-wrap items-stretch justify-center gap-2.5">
          <For each={activeRoles()}>
            {(role) => {
              const isSel = () => selectedID() === role.id
              const stats = () => runStatsByAgent().get(role.id)
              const isRun = () => (stats()?.running ?? 0) > 0
              const hasExplicitVariant = () => !!splitModelRef(role.projectModel).variant

              return (
                <div
                  role="button"
                  tabIndex={0}
                  data-component="subagent-role-row"
                  data-agent-id={role.id}
                  data-selected={isSel() ? "true" : "false"}
                  onClick={() => selectNode(role.id)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" || event.key === " ") {
                      event.preventDefault()
                      selectNode(role.id)
                    }
                  }}
                  class="group relative flex h-[80px] w-[152px] cursor-pointer flex-col justify-between gap-1 rounded-xl border bg-v2-background-bg-layer-01 px-3 py-2.5 text-start transition-all hover:border-v2-border-border-hover focus:outline-none focus-visible:border-v2-border-border-focus"
                  classList={{
                    "border-v2-text-text-accent ring-1 ring-v2-text-text-accent/25": isSel(),
                    "border-v2-text-text-accent/60": !isSel() && isRun(),
                    "border-v2-border-border-base": !isSel() && !isRun(),
                  }}
                >
                  <button
                    type="button"
                    data-action={`subagent-remove-${role.id}`}
                    disabled={savingAgent() === role.id}
                    aria-label={ctx.t("roles.removeTooltip")}
                    onClick={(event) => {
                      event.stopPropagation()
                      confirmRemoveRole(role)
                    }}
                    class="absolute top-1.5 right-1.5 flex size-5 items-center justify-center rounded text-v2-text-text-faint opacity-55 transition-opacity hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base hover:opacity-100 disabled:opacity-35"
                  >
                    <Icon name="xmark-small" size="small" />
                  </button>

                  <div class="flex items-center gap-1.5 pr-5">
                    <span class="truncate text-[12px] font-medium leading-4 text-v2-text-text-base">{role.name}</span>
                    <Show when={isRun()}>
                      <span class="size-1.5 shrink-0 animate-pulse rounded-full bg-v2-text-text-accent" />
                    </Show>
                  </div>

                  <span class="truncate text-[11px] leading-4 text-v2-text-text-muted">{roleCardModelLabel(role)}</span>

                  <span
                    class="truncate text-[11px] leading-4 text-v2-text-text-faint"
                    classList={{ capitalize: hasExplicitVariant() }}
                  >
                    {roleCardVariantLabel(role)}
                  </span>
                </div>
              )
            }}
          </For>

          {/* "+" Add Block (same geometry, centered) */}
          <button
            type="button"
            data-action="subagent-select-add"
            data-selected={selectedID() === ADD_NODE_ID ? "true" : "false"}
            onClick={() => selectNode(ADD_NODE_ID)}
            class="flex h-[80px] w-[152px] flex-col items-center justify-center gap-1 rounded-xl border border-dashed bg-v2-background-bg-layer-01/50 p-2.5 text-center transition-all hover:border-v2-border-border-hover hover:bg-v2-background-bg-layer-01"
            classList={{
              "border-v2-text-text-accent bg-v2-background-bg-layer-01 ring-1 ring-v2-text-text-accent/25":
                selectedID() === ADD_NODE_ID,
              "border-v2-border-border-base": selectedID() !== ADD_NODE_ID,
            }}
          >
            <span class="flex size-5 items-center justify-center rounded-full bg-v2-background-bg-layer-02 text-v2-text-text-accent">
              <Icon name="plus" size="small" />
            </span>
            <span class="truncate text-[11px] font-medium text-v2-text-text-muted">
              {activeRoles().length === 0 ? ctx.t("canvas.addFirst") : ctx.t("canvas.addNode")}
            </span>
          </button>
        </div>
      </div>

      {/* Solid Horizontal Divider + Frameless Selected-Node Inspector */}
      <section
        data-component="subagent-inspector"
        class="flex shrink-0 flex-col gap-3 border-t border-v2-border-border-base pt-4"
      >
        <Switch>
          {/* Inspector: Main Agent Selected */}
          <Match when={selectedID() === SUPERVISOR_NODE_ID}>
            <div class="flex flex-col gap-2">
              <span class="truncate text-[14px] font-medium leading-5 text-v2-text-text-base">{ctx.t("main.name")}</span>

              <div data-component="subagent-main-controls" class="flex flex-wrap items-center gap-0.5">
                <ComposerStyleModelButton
                  testId="subagent-main-model-picker"
                  providerLabel={mainModelValue() ? mainModelMeta().providerLabel : undefined}
                  modelLabel={mainModelMeta().label || ctx.t("main.placeholder")}
                  muted={!mainModelValue()}
                  ariaLabel={ctx.t("field.model")}
                  onClick={() => builtin.layout.pickModel()}
                />
                <ComposerStyleVariantMenu
                  testId="subagent-main-variant-menu"
                  value={mainModel()?.variant ?? ""}
                  defaultLabel={ctx.t("variant.default")}
                  variants={mainModelVariants()}
                  ariaLabel={ctx.t("field.variant")}
                  onChange={(next) => props.screen.composer.setVariant(next || undefined)}
                />
              </div>
            </div>
          </Match>

          {/* Inspector: Add / Create Subagent Selected */}
          <Match when={selectedID() === ADD_NODE_ID}>
            <div data-component="subagent-add-card" class="flex flex-col gap-3">
              <div class="flex items-center justify-between gap-2">
                <span class="text-[14px] font-medium leading-5 text-v2-text-text-base">{ctx.t("add.title")}</span>
                <span class="text-[11px] text-v2-text-text-faint">.opencode/agents/</span>
              </div>

              <Show when={activeRoles().length === 0}>
                <p class="text-[12px] leading-5 text-v2-text-text-muted">{ctx.t("empty.hint")}</p>
              </Show>

              <button
                type="button"
                data-action="subagent-create-via-chat"
                onClick={startCreateViaChat}
                class="group flex w-full items-center justify-between gap-2.5 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2.5 text-start transition-colors hover:border-v2-text-text-accent/60 hover:bg-v2-background-bg-layer-02"
              >
                <div class="flex min-w-0 items-center gap-2.5">
                  <span class="flex size-7 shrink-0 items-center justify-center rounded-md bg-v2-background-bg-layer-02 text-v2-text-text-accent">
                    <Icon name="plus" size="small" />
                  </span>
                  <div class="flex min-w-0 flex-col gap-0.5">
                    <span class="truncate text-[12px] font-medium text-v2-text-text-base">{ctx.t("create.title")}</span>
                    <span class="truncate text-[11px] text-v2-text-text-muted">{ctx.t("create.subtitle")}</span>
                  </div>
                </div>
                <span class="shrink-0 text-[11px] font-medium text-v2-text-text-accent">{ctx.t("create.cta")}</span>
              </button>

              <Show when={inactiveRoles().length > 0}>
                <div class="flex flex-col gap-2 pt-1">
                  <span class="text-[11px] text-v2-text-text-muted">{ctx.t("templates.label")}</span>
                  <div class="flex flex-wrap gap-1.5">
                    <For each={inactiveRoles()}>
                      {(role) => (
                        <button
                          type="button"
                          data-action={`subagent-add-template-${role.id}`}
                          disabled={savingAgent() === role.id}
                          onClick={() => void updateRoleEnabled(role.id, true)}
                          class="flex items-center gap-1.5 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 px-2.5 py-1.5 text-[11px] text-v2-text-text-base transition-colors hover:border-v2-border-border-hover hover:bg-v2-background-bg-layer-02 disabled:opacity-50"
                        >
                          <Icon name="plus" size="small" class="text-v2-text-text-accent" />
                          <span class="font-medium">{role.name}</span>
                          <span class="text-[10px] text-v2-text-text-faint">{templateChipTag(role)}</span>
                        </button>
                      )}
                    </For>
                  </div>
                </div>
              </Show>
            </div>
          </Match>

          {/* Inspector: Active Subagent Node Selected */}
          <Match when={selectedRole()}>
            {(roleAccessor) => {
              const role = () => roleAccessor()
              const parsed = createMemo(() => splitModelRef(role().projectModel))
              const effectiveBaseForVariants = createMemo(() => parsed().base || mainModelValue())
              const roleVariants = createMemo(() => variantsForModelRef(effectiveBaseForVariants()))
              const selectedMeta = createMemo(() => modelMetaForRef(parsed().base))

              const permSummary = createMemo(() =>
                summarizePermissions(role().permissions, role().readOnly, (key) => ctx.t(key)),
              )

              const inheritLabel = () => {
                if (role().configuredModel && !role().projectModel) {
                  return `${ctx.t("roles.projectDefault")} (${role().configuredModel})`
                }

                const inherited = mainModelMeta().label

                return inherited ? `${ctx.t("roles.inherit")} (${inherited})` : ctx.t("roles.inherit")
              }

              const openRoleModelDialog = () => {
                const currentRef = splitProviderModel(parsed().base)

                builtin.layout.pickModel({
                  current: currentRef
                    ? {
                        providerID: currentRef.providerID,
                        modelID: currentRef.modelID,
                        variant: parsed().variant || undefined,
                      }
                    : undefined,
                  inheritLabel: inheritLabel(),
                  onInherit: () => {
                    void updateRoleModel(role().id, "")
                  },
                  onSelect: (picked) => {
                    const nextBase = `${picked.providerID}/${picked.modelID}`

                    if (picked.variant) {
                      void updateRoleModel(role().id, `${nextBase}#${picked.variant}`)

                      return
                    }

                    if (picked.variant === null) {
                      void updateRoleModel(role().id, nextBase)

                      return
                    }

                    const currentVariant = parsed().variant
                    const nextVariants = variantsForModelRef(nextBase)
                    const keepVariant = currentVariant && nextVariants.includes(currentVariant)
                    void updateRoleModel(role().id, keepVariant ? `${nextBase}#${currentVariant}` : nextBase)
                  },
                })
              }

              const handleVariantChange = (nextVariant: string) => {
                const currentBase = parsed().base

                if (!nextVariant) {
                  void updateRoleModel(role().id, currentBase)

                  return
                }

                const targetBase = currentBase || mainModelValue()

                if (!targetBase) return
                void updateRoleModel(role().id, `${targetBase}#${nextVariant}`)
              }

              return (
                <div class="flex flex-col gap-3">
                  {/* Row 1: Name ONLY on left, Details toggle ONLY on right */}
                  <div class="flex items-center justify-between gap-2">
                    <span class="truncate text-[14px] font-medium leading-5 text-v2-text-text-base">{role().name}</span>
                    <button
                      type="button"
                      data-action={`subagent-detail-toggle-${role().id}`}
                      aria-expanded={detailsOpen()}
                      onClick={() => setDetailsOpen((open) => !open)}
                      class="flex h-6 shrink-0 items-center gap-0.5 rounded px-1.5 text-[11px] text-v2-text-text-muted transition-colors hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base"
                    >
                      <span>{ctx.t("detail.toggle")}</span>
                      <Icon
                        name="chevron-down"
                        size="small"
                        class={detailsOpen() ? "rotate-180 transition-transform" : "transition-transform"}
                      />
                    </button>
                  </div>

                  {/* Row 2: Composer-style Model + Thinking effort on the SAME row */}
                  <div data-component={`subagent-role-controls-${role().id}`} class="flex flex-wrap items-center gap-0.5">
                    <ComposerStyleModelButton
                      testId={`subagent-model-picker-${role().id}`}
                      providerLabel={parsed().base ? selectedMeta().providerLabel : undefined}
                      modelLabel={parsed().base ? selectedMeta().label || parsed().base : inheritLabel()}
                      muted={!parsed().base}
                      disabled={savingAgent() === role().id}
                      ariaLabel={ctx.t("field.model")}
                      onClick={openRoleModelDialog}
                    />
                    <ComposerStyleVariantMenu
                      testId={`subagent-variant-menu-${role().id}`}
                      value={parsed().variant}
                      defaultLabel={parsed().base ? ctx.t("variant.default") : ctx.t("variant.followMain")}
                      variants={roleVariants()}
                      disabled={savingAgent() === role().id}
                      ariaLabel={ctx.t("field.variant")}
                      onChange={handleVariantChange}
                    />
                  </div>

                  {/* Row 3: Description directly visible */}
                  <div data-component={`subagent-role-description-${role().id}`} class="flex flex-col gap-1">
                    <span class="text-[11px] font-medium text-v2-text-text-faint">{ctx.t("detail.description")}</span>
                    <p class="text-[12px] leading-5 text-v2-text-text-muted">
                      {role().description || ctx.t("detail.descriptionEmpty")}
                    </p>
                  </div>

                  {/* Collapsible Details: everything else */}
                  <Show when={detailsOpen()}>
                    <div
                      data-component={`subagent-role-details-${role().id}`}
                      class="flex flex-col gap-2.5 border-t border-v2-border-border-base pt-3 text-[11px]"
                    >
                      <div class="flex flex-wrap items-center gap-1.5">
                        <span class="rounded bg-v2-background-bg-layer-01 px-1.5 py-0.5 font-mono text-[10px] text-v2-text-text-faint">
                          @{role().id}
                        </span>
                        <span class="rounded bg-v2-background-bg-layer-01 px-1.5 py-0.5 text-[10px] text-v2-text-text-muted">
                          {role().readOnly ? ctx.t("roles.readonly") : ctx.t("roles.readwrite")}
                        </span>
                        <Show when={!role().builtin}>
                          <span class="rounded bg-v2-background-bg-layer-01 px-1.5 py-0.5 text-[10px] text-v2-text-text-muted">
                            {ctx.t("roles.custom")}
                          </span>
                        </Show>
                      </div>

                      <div class="flex flex-col gap-1.5">
                        <span class="text-[10px] font-medium text-v2-text-text-faint">
                          {ctx.t("detail.permissions")}
                        </span>
                        <div class="flex flex-col gap-1">
                          <Show when={permSummary().allowed.length > 0}>
                            <div class="flex flex-wrap items-center gap-1">
                              <span class="text-[10px] text-v2-text-text-faint">{ctx.t("detail.allow")}</span>
                              <For each={permSummary().allowed}>
                                {(label) => (
                                  <span class="rounded bg-v2-background-bg-layer-01 px-1.5 py-0.5 text-[10px] text-v2-text-text-base">
                                    {label}
                                  </span>
                                )}
                              </For>
                            </div>
                          </Show>
                          <Show when={permSummary().denied.length > 0}>
                            <div class="flex flex-wrap items-center gap-1">
                              <span class="text-[10px] text-v2-text-text-faint">{ctx.t("detail.deny")}</span>
                              <For each={permSummary().denied}>
                                {(label) => (
                                  <span class="rounded bg-v2-background-bg-layer-01 px-1.5 py-0.5 text-[10px] text-v2-text-text-muted">
                                    {label}
                                  </span>
                                )}
                              </For>
                            </div>
                          </Show>
                          <Show when={permSummary().ask.length > 0}>
                            <div class="flex flex-wrap items-center gap-1">
                              <span class="text-[10px] text-v2-text-text-faint">{ctx.t("detail.ask")}</span>
                              <For each={permSummary().ask}>
                                {(label) => (
                                  <span class="rounded bg-v2-background-bg-layer-01 px-1.5 py-0.5 text-[10px] text-v2-text-text-faint">
                                    {label}
                                  </span>
                                )}
                              </For>
                            </div>
                          </Show>
                        </div>
                      </div>

                      <div class="flex items-center justify-between gap-2">
                        <span class="text-[10px] font-medium text-v2-text-text-faint">{ctx.t("detail.steps")}</span>
                        <span class="text-[11px] text-v2-text-text-muted">
                          {role().steps !== undefined
                            ? ctx.t("detail.stepsValue", { count: String(role().steps) })
                            : ctx.t("detail.stepsUnlimited")}
                        </span>
                      </div>

                      <div class="flex flex-col gap-1">
                        <span class="text-[10px] font-medium text-v2-text-text-faint">{ctx.t("detail.system")}</span>
                        <Show
                          when={role().system}
                          fallback={
                            <div class="rounded-md border border-dashed border-v2-border-border-muted px-2.5 py-2 text-[11px] text-v2-text-text-faint">
                              {ctx.t("detail.systemDefault")}
                            </div>
                          }
                        >
                          {(system) => (
                            <pre class="max-h-36 overflow-y-auto whitespace-pre-wrap rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01/70 p-2 font-mono text-[11px] leading-4 text-v2-text-text-muted">
                              {system()}
                            </pre>
                          )}
                        </Show>
                      </div>

                      <div class="flex items-center justify-end pt-0.5">
                        <button
                          type="button"
                          data-action={`subagent-edit-via-chat-${role().id}`}
                          onClick={() => startEditViaChat(role())}
                          class="rounded-md px-2 py-1 text-[11px] font-medium text-v2-text-text-accent transition-colors hover:bg-v2-background-bg-layer-02"
                        >
                          {ctx.t("detail.editViaChat")}
                        </button>
                      </div>
                    </div>
                  </Show>
                </div>
              )
            }}
          </Match>
        </Switch>
      </section>

      {/* Live Session Runs Section (only when runs exist) */}
      <Show when={isStarted() && liveChildren().length > 0}>
        <section class="flex shrink-0 flex-col gap-2 border-t border-v2-border-border-base pt-4">
          <div class="flex items-center justify-between gap-2">
            <h3 class="text-[12px] font-medium text-v2-text-text-base">{ctx.t("runs.title")}</h3>
            <span class="text-[11px] tabular-nums text-v2-text-text-faint">{liveChildren().length}</span>
          </div>

          <div class="flex flex-col gap-1.5">
            <For each={liveChildren()}>
              {(run) => (
                <button
                  type="button"
                  data-component="subagent-run-row"
                  data-session-id={run.sessionID}
                  onClick={() => props.onOpenRun(run.sessionID)}
                  class="flex w-full items-center justify-between gap-2.5 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 px-2.5 py-2 text-start transition-colors hover:border-v2-border-border-hover hover:bg-v2-background-bg-layer-02"
                >
                  <div class="flex min-w-0 flex-1 items-start gap-2">
                    <span class="mt-0.5 flex size-4 shrink-0 items-center justify-center text-v2-icon-icon-muted">
                      <Show
                        when={run.status === "running"}
                        fallback={
                          <Icon
                            name={run.status === "error" ? "circle-xmark" : "check"}
                            size="small"
                            class={run.status === "error" ? "text-[var(--v2-state-fg-danger)]" : undefined}
                          />
                        }
                      >
                        <Spinner />
                      </Show>
                    </span>
                    <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span class="truncate text-[12px] font-medium text-v2-text-text-base">{run.title}</span>
                      <div class="flex flex-wrap items-center gap-1.5 text-[11px] text-v2-text-text-faint">
                        <span class="capitalize">{run.agent}</span>
                        <Show when={run.model}>
                          <span aria-hidden="true">·</span>
                          <span class="truncate font-mono">{run.model}</span>
                        </Show>
                      </div>
                    </div>
                  </div>
                  <span class="shrink-0 text-[11px] text-v2-text-text-muted">{ctx.t("runs.open")}</span>
                </button>
              )}
            </For>
          </div>
        </section>
      </Show>
    </div>
  )
}
