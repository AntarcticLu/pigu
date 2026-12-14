import { Swarm } from "@opencode/schema/swarm"
import { AppIcon } from "@opencode/ui/app-icon"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitle } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { Slash } from "@opencode/ui/slash"
import { Spinner } from "@opencode/ui/spinner"
import { TextInput } from "@opencode/ui/text-input"
import { showToast } from "@opencode/ui/toast"
import { createMemo, createSignal, For, Match, Show, Switch, type Accessor } from "solid-js"
import { createKeyed, usePlugin, type MountedSession, type ServerRef, type SessionScreen } from "@opencode/plugin/gui"
import { builtinContext } from "@opencode/plugin/gui/builtin"
import { VsCode } from "../vscode/contract"
import type SwarmPluginDefinition from "./index"

const DEFAULT_VARIANT_VALUE = "__default__"

const LOCAL_HOST_VALUE = "__local__"

const DEFAULT_DIRECTORY_VALUE = "__default_dir__"

function compactDirectoryLabel(raw: string | undefined): string {
  const clean = (raw ?? "").trim().replace(/[\\/]+$/, "")

  if (!clean) return ""
  const slash = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"))

  if (slash < 0 || slash === clean.length - 1) return clean

  return clean.slice(slash + 1)
}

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
      class="min-w-0 max-w-full justify-start ![font-weight:440]"
      aria-label={props.ariaLabel}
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

export default function SwarmPanelView(props: {
  session: MountedSession
  screen: SessionScreen
  snapshot: Accessor<Swarm.Snapshot | undefined>
  onRemoveMember: (name: string) => Promise<void>
  onSetMemberModel: (input: { name: string; model: string }) => Promise<void>
  onSetMemberWorkspace: (input: { name: string; workspace: Swarm.WorkspaceMode }) => Promise<void>
  onSetMemberTarget: (input: {
    name: string
    serverKey?: string
    serverName?: string
    targetDirectory?: string
  }) => Promise<void>
  onStopAll: () => Promise<void>
  onMergeWorktree: (name: string) => Promise<{ ok: boolean; message: string }>
  onWorktreeDiff: (name: string) => Promise<{ diff: string; files: readonly string[] }>
  onOpenSession: (sessionID: string, serverKey?: string) => void
}) {
  const ctx = usePlugin<typeof SwarmPluginDefinition>()
  const builtin = builtinContext(ctx)
  const vscode = ctx.use(VsCode)
  const dialog = useDialog()

  const [selectedName, setSelectedName] = createSignal<string>(Swarm.LEADER_NAME)
  const [inspectorTab, setInspectorTab] = createSignal<"member" | "tasks" | "details">("member")
  const [toolScope, setToolScope] = createSignal<"member" | "all">("member")
  const [busyKey, setBusyKey] = createSignal<string | undefined>(undefined)

  const selectMember = (name: string) => {
    setSelectedName(name)

    if (inspectorTab() === "tasks") {
      setInspectorTab("member")
    }
  }

  const isStarted = () => Boolean(props.session.id)
  const gitAvailable = () => props.snapshot()?.gitAvailable ?? false

  const remoteServers = createMemo((): readonly ServerRef[] =>
    ctx.servers
      .list()
      .map((id) => ctx.servers.get(id))
      .filter((srv): srv is ServerRef => srv !== undefined && !srv.local && srv.id !== props.session.server.id),
  )

  const remoteServerByKey = (key: string | undefined): ServerRef | undefined => {
    if (!key) return undefined

    return remoteServers().find((srv) => srv.id === key) ?? ctx.servers.get(key)
  }

  const targetHostLabel = (target: Swarm.Target | undefined): string => {
    if (!target) return ctx.t("target.local")
    const live = remoteServerByKey(target.serverKey)

    return live?.name || target.serverName || target.serverKey
  }

  const isTargetOnline = (target: Swarm.Target | undefined): boolean => {
    if (!target) return true

    return Boolean(remoteServerByKey(target.serverKey)?.connected)
  }

  const remoteLocationRef = (srv: ServerRef, directory: string | undefined) => {
    const trimmed = directory?.trim()

    if (trimmed && !trimmed.startsWith("~")) return { directory: trimmed }

    return srv.data.location.default()
  }

  const catalogModels = createMemo(() => {
    const ref = props.session.directory ? { directory: props.session.directory } : undefined

    return props.session.server.data.location.model.list(ref) ?? []
  })

  const catalogProviders = createMemo(() => {
    const ref = props.session.directory ? { directory: props.session.directory } : undefined

    return props.session.server.data.location.provider.list(ref) ?? []
  })

  const modelsForTarget = (target: Swarm.Target | undefined) => {
    if (!target) return catalogModels()
    const srv = remoteServerByKey(target.serverKey)

    if (!srv) return []
    const ref = remoteLocationRef(srv, target.directory)
    const fallback = srv.data.location.default()

    return srv.data.location.model.list(ref) ?? srv.data.location.model.list(fallback) ?? []
  }

  const providersForTarget = (target: Swarm.Target | undefined) => {
    if (!target) return catalogProviders()
    const srv = remoteServerByKey(target.serverKey)

    if (!srv) return []
    const ref = remoteLocationRef(srv, target.directory)
    const fallback = srv.data.location.default()

    return srv.data.location.provider.list(ref) ?? srv.data.location.provider.list(fallback) ?? []
  }

  const providerLabelFor = (providerID: string, target?: Swarm.Target) => {
    if (providerID === "local") return target ? ctx.t("model.groupRemoteCli") : ctx.t("model.groupLocal")

    return providersForTarget(target).find((item) => item.id === providerID)?.name ?? providerID
  }

  const modelMetaForRef = (baseRef: string, target?: Swarm.Target) => {
    const ref = splitProviderModel(baseRef)

    if (!ref) return { label: baseRef, providerLabel: undefined }
    const found = modelsForTarget(target).find((item) => item.providerID === ref.providerID && item.id === ref.modelID)

    return {
      label: found?.name ?? ref.modelID,
      providerLabel: providerLabelFor(ref.providerID, target),
    }
  }

  const variantsForModelRef = (baseRef: string, target?: Swarm.Target) => {
    const ref = splitProviderModel(baseRef)

    if (!ref) return []
    const found = modelsForTarget(target).find((item) => item.providerID === ref.providerID && item.id === ref.modelID)

    return found?.variants.map((item) => item.id) ?? []
  }

  const composerModel = () => props.screen.composer.model()

  const composerModelBase = () => {
    const current = composerModel()

    return current ? `${current.providerID}/${current.modelID}` : ""
  }

  const members = createMemo(() =>
    (props.snapshot()?.members ?? []).filter((member) => member.status !== "killed"),
  )

  const leader = createMemo<Swarm.Member>(() => {
    const found = members().find((member) => member.role === "leader" || member.name === Swarm.LEADER_NAME)

    if (found) return found
    const now = Date.now()

    return {
      name: Swarm.LEADER_NAME,
      role: "leader",
      sessionID: props.session.id || "",
      model: composerModelBase()
        ? `${composerModelBase()}${composerModel()?.variant ? `#${composerModel()?.variant}` : ""}`
        : undefined,
      workspace: "inherit",
      status: "idle",
      tools: [],
      createdAt: now,
      updatedAt: now,
    }
  })

  const workers = createMemo(() => members().filter((member) => member.role === "worker"))

  // Sync remote SSH servers' provider/model catalogs whenever remote workers target them.
  createKeyed(
    () =>
      workers()
        .map((worker) => {
          const target = worker.target

          if (!target) return ""
          const srv = remoteServerByKey(target.serverKey)

          return srv?.connected ? `${srv.id}\u0000${target.directory ?? ""}` : ""
        })
        .filter(Boolean)
        .toSorted()
        .join("|") || undefined,
    () => {
      const targets = workers()
        .map((worker) => worker.target)
        .filter((target): target is Swarm.Target => target !== undefined)

      for (const target of targets) {
        const srv = remoteServerByKey(target.serverKey)

        if (!srv?.connected) continue
        void (async () => {
          await Promise.all([
            srv.data.location.syncInfo().catch(() => undefined),
            srv.data.project.sync().catch(() => undefined),
          ])
          const resolved = remoteLocationRef(srv, target.directory)
          await Promise.all([
            srv.data.location.provider.sync(resolved).catch(() => undefined),
            srv.data.location.model.sync(resolved).catch(() => undefined),
          ])
        })()
      }
    },
  )

  const tasks = createMemo(() => props.snapshot()?.tasks ?? [])
  const activeCount = createMemo(() => props.snapshot()?.activeCount ?? 0)

  const selectedMember = createMemo<Swarm.Member>(() => {
    const name = selectedName()
    const found = members().find((member) => member.name === name)

    return found ?? leader()
  })

  const leaderEffectiveModel = () => {
    if (!isStarted()) {
      const current = composerModel()

      if (current) return `${current.providerID}/${current.modelID}${current.variant ? `#${current.variant}` : ""}`
    }

    return leader().model || composerModelBase()
  }

  const cardModelLabel = (member: Swarm.Member) => {
    const raw = member.role === "leader" ? leaderEffectiveModel() : member.model

    if (!raw) {
      if (member.role === "leader") return ctx.t("leader.placeholder")

      return member.target ? ctx.t("model.remoteDefaultShort") : ctx.t("model.inheritShort")
    }

    const parsed = splitModelRef(raw)

    return modelMetaForRef(parsed.base, member.target).label || parsed.base
  }

  const cardVariantLabel = (member: Swarm.Member) => {
    const raw = member.role === "leader" ? leaderEffectiveModel() : member.model

    if (!raw) {
      if (member.role === "leader") return ctx.t("variant.none")

      return member.target ? ctx.t("variant.none") : ctx.t("variant.followMain")
    }

    const parsed = splitModelRef(raw)

    if (parsed.variant) return parsed.variant

    return variantsForModelRef(parsed.base, member.target).length > 0 ? ctx.t("variant.default") : ctx.t("variant.none")
  }

  const statusText = (status: Swarm.MemberStatus) => ctx.t(`status.${status}`)

  const confirmRemoveWorker = (worker: Swarm.Member) => {
    dialog.show(() => (
      <Dialog fit>
        <DialogHeader>
          <DialogTitle>{ctx.t("remove.confirmTitle", { name: worker.name })}</DialogTitle>
        </DialogHeader>
        <DialogBody class="max-w-[340px]">
          <p class="text-[12px] leading-5 text-v2-text-text-muted">{ctx.t("remove.confirmBody")}</p>
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="ghost-muted" size="small" onClick={() => dialog.close()}>
            {ctx.t("remove.cancel")}
          </Button>
          <Button
            type="button"
            variant="submit"
            size="small"
            data-action={`swarm-confirm-remove-${worker.name}`}
            onClick={() => {
              dialog.close()
              setBusyKey(worker.name)
              void props
                .onRemoveMember(worker.name)
                .then(
                  () => {
                    if (selectedName() === worker.name) setSelectedName(Swarm.LEADER_NAME)
                    showToast({ title: ctx.t("toast.removed", { name: worker.name }) })
                  },
                  (err) => {
                    showToast({ variant: "error", title: err instanceof Error ? err.message : String(err) })
                  },
                )
                .finally(() => setBusyKey(undefined))
            }}
          >
            {ctx.t("remove.confirm")}
          </Button>
        </DialogFooter>
      </Dialog>
    ))
  }

  const openDiffDialog = async (worker: Swarm.Member) => {
    setBusyKey(`diff:${worker.name}`)

    const result = await props
      .onWorktreeDiff(worker.name)
      .catch((err) => {
        showToast({ variant: "error", title: err instanceof Error ? err.message : String(err) })

        return undefined
      })
      .finally(() => setBusyKey(undefined))

    if (!result) return

    dialog.show(() => (
      <Dialog>
        <DialogHeader>
          <DialogTitle>{ctx.t("workspace.diffTitle", { name: worker.name })}</DialogTitle>
        </DialogHeader>
        <DialogBody class="max-w-[680px]">
          <Show
            when={result.diff.trim()}
            fallback={<p class="text-[12px] text-v2-text-text-muted">{ctx.t("workspace.diffEmpty")}</p>}
          >
            <pre class="max-h-[60vh] overflow-auto rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3 font-mono text-[11px] leading-4 text-v2-text-text-base whitespace-pre">
              {result.diff}
            </pre>
          </Show>
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="ghost-muted" size="small" onClick={() => dialog.close()}>
            {ctx.t("workspace.diffClose")}
          </Button>
        </DialogFooter>
      </Dialog>
    ))
  }

  const handleMergeWorktree = async (worker: Swarm.Member) => {
    setBusyKey(`merge:${worker.name}`)
    await props
      .onMergeWorktree(worker.name)
      .then(
        (res) => {
          showToast({
            variant: res.ok ? "default" : "error",
            title: res.ok ? ctx.t("toast.merged", { name: worker.name }) : res.message,
            description: res.ok ? res.message : undefined,
          })
        },
        (err) => {
          showToast({ variant: "error", title: err instanceof Error ? err.message : String(err) })
        },
      )
      .finally(() => setBusyKey(undefined))
  }

  const updateMemberModel = async (member: Swarm.Member, nextModel: string) => {
    setBusyKey(member.name)
    await props
      .onSetMemberModel({ name: member.name, model: nextModel })
      .then(
        () => showToast({ title: ctx.t("toast.updated") }),
        (err) => showToast({ variant: "error", title: err instanceof Error ? err.message : String(err) }),
      )
      .finally(() => setBusyKey(undefined))
  }

  const updateMemberWorkspace = async (member: Swarm.Member, nextWorkspace: Swarm.WorkspaceMode) => {
    setBusyKey(member.name)
    await props
      .onSetMemberWorkspace({ name: member.name, workspace: nextWorkspace })
      .then(
        () => showToast({ title: ctx.t("toast.updated") }),
        (err) => showToast({ variant: "error", title: err instanceof Error ? err.message : String(err) }),
      )
      .finally(() => setBusyKey(undefined))
  }

  const updateMemberTarget = async (input: {
    name: string
    serverKey?: string
    serverName?: string
    targetDirectory?: string
  }) => {
    setBusyKey(input.name)
    await props
      .onSetMemberTarget(input)
      .then(
        () => showToast({ title: ctx.t("toast.updated") }),
        (err) => showToast({ variant: "error", title: err instanceof Error ? err.message : String(err) }),
      )
      .finally(() => setBusyKey(undefined))
  }

  const openCustomDirectoryDialog = (member: Swarm.Member) => {
    const target = member.target

    if (!target) return
    const [draft, setDraft] = createSignal(target.directory ?? "")

    const submit = () => {
      const nextDir = draft().trim()
      dialog.close()
      void updateMemberTarget({
        name: member.name,
        serverKey: target.serverKey,
        serverName: targetHostLabel(target),
        targetDirectory: nextDir || undefined,
      })
    }

    void dialog.show(() => (
      <Dialog fit containerClass="!w-[340px] !min-w-0 !rounded-xl">
        <DialogHeader>
          <DialogTitle>{ctx.t("target.directoryDialogTitle")}</DialogTitle>
        </DialogHeader>
        <DialogBody>
          <form
            onSubmit={(event) => {
              event.preventDefault()
              submit()
            }}
          >
            <TextInput
              autofocus
              value={draft()}
              onInput={(event) => setDraft(event.currentTarget.value)}
              placeholder={ctx.t("target.directoryPlaceholder")}
              aria-label={ctx.t("field.directory")}
            />
          </form>
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="ghost-muted" size="small" onClick={() => dialog.close()}>
            {ctx.t("remove.cancel")}
          </Button>
          <Button type="button" variant="submit" size="small" onClick={submit}>
            {ctx.t("target.directorySave")}
          </Button>
        </DialogFooter>
      </Dialog>
    ))
  }

  const displayedTools = createMemo(() => {
    if (toolScope() === "all") {
      return members()
        .flatMap((member) => member.tools.map((tool) => ({ ...tool, memberName: member.name })))
        .toSorted((a, b) => b.updatedAt - a.updatedAt)
        .slice(0, 40)
    }

    const current = selectedMember()

    return [...current.tools]
      .toSorted((a, b) => b.updatedAt - a.updatedAt)
      .map((tool) => ({ ...tool, memberName: current.name }))
  })

  return (
    <div
      data-component="swarm-panel"
      class="flex h-full min-h-0 flex-col gap-4 overflow-y-auto px-4 py-4 select-none"
    >
      {/* Unified Flat Team Grid: default leader + all workers */}
      <div data-component="swarm-roster" class="flex shrink-0 flex-col items-center gap-3">
        <div class="flex w-full flex-wrap items-stretch justify-center gap-2.5">
          <button
            type="button"
            data-action="swarm-select-leader"
            data-selected={selectedMember().name === Swarm.LEADER_NAME ? "true" : "false"}
            onClick={() => selectMember(Swarm.LEADER_NAME)}
            class="flex h-[80px] w-[152px] flex-col justify-between gap-1 rounded-xl border bg-v2-background-bg-layer-01 px-3 py-2.5 text-start transition-all hover:border-v2-border-border-hover focus:outline-none focus-visible:border-v2-border-border-focus"
            classList={{
              "border-v2-text-text-accent ring-1 ring-v2-text-text-accent/25":
                selectedMember().name === Swarm.LEADER_NAME,
              "border-v2-text-text-accent/60":
                selectedMember().name !== Swarm.LEADER_NAME && leader().status === "working",
              "border-v2-border-border-base":
                selectedMember().name !== Swarm.LEADER_NAME && leader().status !== "working",
            }}
          >
            <div class="flex items-center gap-1.5">
              <span class="min-w-0 truncate text-[12px] font-medium leading-4 text-v2-text-text-base">
                {Swarm.LEADER_NAME}
              </span>
              <Show when={leader().status === "working"}>
                <span class="size-1.5 shrink-0 animate-pulse rounded-full bg-v2-text-text-accent" />
              </Show>
              <Show when={leader().status === "error"}>
                <span class="size-1.5 shrink-0 rounded-full bg-[var(--v2-state-fg-danger)]" />
              </Show>
            </div>
            <span class="truncate text-[11px] leading-4 text-v2-text-text-muted">{cardModelLabel(leader())}</span>
            <span
              class="truncate text-[11px] leading-4 text-v2-text-text-faint"
              classList={{ capitalize: Boolean(splitModelRef(leaderEffectiveModel()).variant) }}
            >
              {cardVariantLabel(leader())}
            </span>
          </button>

          <For each={workers()}>
            {(worker) => {
              const isSel = () => selectedMember().name === worker.name
              const isRun = () => worker.status === "working"
              const isErr = () => worker.status === "error"
              const hasExplicitVariant = () => Boolean(splitModelRef(worker.model).variant)

              return (
                <div
                  role="button"
                  tabIndex={0}
                  data-component="swarm-worker-card"
                  data-worker-name={worker.name}
                  data-selected={isSel() ? "true" : "false"}
                  onClick={() => selectMember(worker.name)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" || event.key === " ") {
                      event.preventDefault()
                      selectMember(worker.name)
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
                    data-action={`swarm-remove-${worker.name}`}
                    disabled={busyKey() === worker.name}
                    aria-label={ctx.t("remove.tooltip")}
                    onClick={(event) => {
                      event.stopPropagation()
                      confirmRemoveWorker(worker)
                    }}
                    class="absolute top-1.5 right-1.5 flex size-5 items-center justify-center rounded text-v2-text-text-faint opacity-55 transition-opacity hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base hover:opacity-100 disabled:opacity-35"
                  >
                    <Icon name="xmark-small" size="small" />
                  </button>

                  <div class="flex items-center gap-1 pr-5">
                    <span class="min-w-0 truncate text-[12px] font-medium leading-4 text-v2-text-text-base">
                      {worker.name}
                    </span>
                    <Show
                      when={worker.target}
                      fallback={
                        <Show when={worker.workspace === "worktree"}>
                          <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1 py-0.5 text-[9px] leading-none text-v2-text-text-faint">
                            WT
                          </span>
                        </Show>
                      }
                    >
                      {(target) => (
                        <span
                          data-component={`swarm-card-host-${worker.name}`}
                          class="inline-flex max-w-[54px] shrink-0 items-center gap-1 rounded bg-v2-background-bg-layer-02 px-1 py-0.5 text-[9px] leading-none text-v2-text-text-faint"
                          title={targetHostLabel(target())}
                        >
                          <Show when={!isTargetOnline(target())}>
                            <span class="size-1 shrink-0 rounded-full bg-[var(--v2-state-fg-danger)]" />
                          </Show>
                          <span class="truncate">{targetHostLabel(target())}</span>
                        </span>
                      )}
                    </Show>
                    <Show when={isRun()}>
                      <span class="size-1.5 shrink-0 animate-pulse rounded-full bg-v2-text-text-accent" />
                    </Show>
                    <Show when={isErr()}>
                      <span class="size-1.5 shrink-0 rounded-full bg-[var(--v2-state-fg-danger)]" />
                    </Show>
                  </div>

                  <span class="truncate text-[11px] leading-4 text-v2-text-text-muted">{cardModelLabel(worker)}</span>

                  <span
                    class="truncate text-[11px] leading-4 text-v2-text-text-faint"
                    classList={{ capitalize: hasExplicitVariant() }}
                  >
                    {cardVariantLabel(worker)}
                  </span>
                </div>
              )
            }}
          </For>
        </div>

        <Show when={workers().length === 0}>
          <p class="max-w-[300px] text-center text-[11.5px] leading-4 text-v2-text-text-faint">
            {ctx.t("empty.hint")}
          </p>
        </Show>
      </div>

      {/* Horizontal Divider + Frameless 3-Tab Inspector */}
      <section
        data-component="swarm-inspector"
        class="flex min-h-0 flex-1 flex-col gap-3 border-t border-v2-border-border-base pt-4"
      >
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-1">
            <button
              type="button"
              data-action="swarm-tab-member"
              onClick={() => setInspectorTab("member")}
              class="rounded-md px-2 py-1 text-[12px] font-medium transition-colors"
              classList={{
                "bg-v2-background-bg-layer-02 text-v2-text-text-base": inspectorTab() === "member",
                "text-v2-text-text-muted hover:text-v2-text-text-base": inspectorTab() !== "member",
              }}
            >
              {ctx.t("inspector.tabMember")}
            </button>
            <button
              type="button"
              data-action="swarm-tab-tasks"
              onClick={() => setInspectorTab("tasks")}
              class="flex items-center gap-1 rounded-md px-2 py-1 text-[12px] font-medium transition-colors"
              classList={{
                "bg-v2-background-bg-layer-02 text-v2-text-text-base": inspectorTab() === "tasks",
                "text-v2-text-text-muted hover:text-v2-text-text-base": inspectorTab() !== "tasks",
              }}
            >
              <span>{ctx.t("inspector.tabTasks")}</span>
              <Show when={tasks().length > 0}>
                <span class="rounded-full bg-v2-background-bg-layer-01 px-1.5 text-[10px] tabular-nums text-v2-text-text-muted">
                  {tasks().length}
                </span>
              </Show>
            </button>
            <button
              type="button"
              data-action="swarm-tab-details"
              onClick={() => setInspectorTab("details")}
              class="rounded-md px-2 py-1 text-[12px] font-medium transition-colors"
              classList={{
                "bg-v2-background-bg-layer-02 text-v2-text-text-base": inspectorTab() === "details",
                "text-v2-text-text-muted hover:text-v2-text-text-base": inspectorTab() !== "details",
              }}
            >
              {ctx.t("inspector.tabDetails")}
            </button>
          </div>

          <Show when={isStarted() && activeCount() > 0}>
            <button
              type="button"
              data-action="swarm-stop-all"
              disabled={busyKey() === "__stop_all__"}
              onClick={() => {
                setBusyKey("__stop_all__")
                void props
                  .onStopAll()
                  .then(
                    () => showToast({ title: ctx.t("toast.stopped") }),
                    (err) => showToast({ variant: "error", title: err instanceof Error ? err.message : String(err) }),
                  )
                  .finally(() => setBusyKey(undefined))
              }}
              class="rounded-md px-2 py-1 text-[11px] font-medium text-[var(--v2-state-fg-danger)] transition-colors hover:bg-v2-background-bg-layer-02 disabled:opacity-50"
            >
              {ctx.t("inspector.stopAll")}
            </button>
          </Show>
        </div>

        <Switch>
          <Match when={inspectorTab() === "member"}>
            {(() => {
              const member = selectedMember
              const isLeader = () => member().role === "leader"
              const target = () => member().target
              const targetServer = createMemo(() => remoteServerByKey(target()?.serverKey))
              const targetOnline = () => isTargetOnline(target())
              const showTargetControls = () =>
                !isLeader() &&
                (props.session.server.local || target() !== undefined || Boolean(member().worktree?.directory))

              const remoteProjects = createMemo(() => {
                const srv = targetServer()

                if (!srv) return []
                const items = srv.data.project.list() ?? []
                const seen = new Set<string>()

                return items.filter((item) => {
                  const canonical = item.canonical?.trim()

                  if (!canonical || seen.has(canonical)) return false
                  seen.add(canonical)

                  return true
                })
              })

              const rawModel = () => (isLeader() ? leaderEffectiveModel() : member().model ?? "")
              const parsed = () => splitModelRef(rawModel())
              const meta = () => modelMetaForRef(parsed().base, target())
              const variants = () => variantsForModelRef(parsed().base, target())

              const openModelPicker = () => {
                if (isLeader() && !isStarted()) {
                  builtin.layout.pickModel()

                  return
                }

                const currentRef = splitProviderModel(parsed().base)
                const memberTarget = target()
                const leaderModelLabel = modelMetaForRef(splitModelRef(leaderEffectiveModel()).base).label

                const currentChoice = currentRef
                  ? {
                      providerID: currentRef.providerID,
                      modelID: currentRef.modelID,
                      variant: parsed().variant || undefined,
                    }
                  : undefined

                const onSelect = (picked: {
                  readonly providerID: string
                  readonly modelID: string
                  readonly variant?: string | null
                }) => {
                  const nextBase = `${picked.providerID}/${picked.modelID}`
                  const nextRef = picked.variant ? `${nextBase}#${picked.variant}` : nextBase
                  void updateMemberModel(member(), nextRef)
                }

                if (isLeader()) {
                  builtin.layout.pickModel({
                    current: currentChoice,
                    onSelect,
                  })

                  return
                }

                const pickerOptions: Parameters<typeof builtin.layout.pickModel>[0] = {
                  current: currentChoice,
                  inheritLabel: memberTarget
                    ? ctx.t("model.remoteDefault")
                    : leaderModelLabel
                      ? `${ctx.t("model.inherit")} (${leaderModelLabel})`
                      : ctx.t("model.inherit"),
                  onInherit: () => {
                    void updateMemberModel(member(), "")
                  },
                  onSelect,
                }

                if (memberTarget) {
                  builtin.layout.pickModel({
                    ...pickerOptions,
                    serverID: memberTarget.serverKey,
                    directory: memberTarget.directory,
                  })

                  return
                }

                builtin.layout.pickModel(pickerOptions)
              }

              const changeVariant = (nextVariant: string) => {
                if (isLeader() && !isStarted()) {
                  props.screen.composer.setVariant(nextVariant || undefined)

                  return
                }

                if (!parsed().base) return
                const nextRef = nextVariant ? `${parsed().base}#${nextVariant}` : parsed().base
                void updateMemberModel(member(), nextRef)
              }

              const handleHostChange = (nextKey: string) => {
                if (nextKey === LOCAL_HOST_VALUE) {
                  void updateMemberTarget({ name: member().name })

                  return
                }

                const chosen = remoteServerByKey(nextKey)
                const sameServer = target()?.serverKey === nextKey
                const currentDir = target()?.directory
                void updateMemberTarget({
                  name: member().name,
                  serverKey: nextKey,
                  serverName: chosen?.name || target()?.serverName || nextKey,
                  targetDirectory: sameServer ? currentDir : undefined,
                })
              }

              const handleDirectoryChange = (nextValue: string) => {
                const currentTarget = target()

                if (!currentTarget) return
                const nextDir = nextValue === DEFAULT_DIRECTORY_VALUE ? "" : nextValue
                void updateMemberTarget({
                  name: member().name,
                  serverKey: currentTarget.serverKey,
                  serverName: targetHostLabel(currentTarget),
                  targetDirectory: nextDir || undefined,
                })
              }

              const directoryDisplayLabel = () => {
                const dir = target()?.directory?.trim()

                if (!dir) return ctx.t("target.directoryDefault")

                return compactDirectoryLabel(dir) || dir
              }

              const directoryRadioValue = () => {
                const dir = target()?.directory?.trim()

                if (!dir) return DEFAULT_DIRECTORY_VALUE

                return remoteProjects().some((item) => item.canonical === dir) ? dir : ""
              }

              return (
                <div class="flex flex-col gap-3">
                  {/* Member Name + Status + Open Session */}
                  <div class="flex items-center justify-between gap-2">
                    <div class="flex min-w-0 items-center gap-2">
                      <span class="truncate text-[14px] font-medium leading-5 text-v2-text-text-base">
                        {member().name}
                      </span>
                      <span
                        class="shrink-0 rounded-full px-2 py-0.5 text-[10.5px]"
                        classList={{
                          "bg-v2-text-text-accent/15 text-v2-text-text-accent": member().status === "working",
                          "bg-[var(--v2-state-fg-danger)]/15 text-[var(--v2-state-fg-danger)]":
                            member().status === "error",
                          "bg-v2-background-bg-layer-02 text-v2-text-text-muted":
                            member().status !== "working" && member().status !== "error",
                        }}
                      >
                        {statusText(member().status)}
                      </span>
                    </div>

                    <Show when={!isLeader() && member().sessionID}>
                      <button
                        type="button"
                        data-action={`swarm-open-session-${member().name}`}
                        onClick={() => props.onOpenSession(member().sessionID, member().target?.serverKey)}
                        class="shrink-0 rounded-md px-2 py-1 text-[11px] text-v2-text-text-muted transition-colors hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base"
                      >
                        {ctx.t("inspector.openSession")}
                      </button>
                    </Show>
                  </div>

                  {/* Execution Device + Remote Directory (cross-device SSH support) */}
                  <Show when={showTargetControls()}>
                    <div
                      data-component={`swarm-target-controls-${member().name}`}
                      class="flex flex-wrap items-center gap-0.5"
                    >
                      <Menu gutter={6} modal={false} placement="bottom-start">
                        <Menu.Trigger
                          as={Button}
                          type="button"
                          data-action={`swarm-host-menu-${member().name}`}
                          variant="ghost-muted"
                          size="normal"
                          disabled={busyKey() === member().name || member().status === "working"}
                          style={{ height: "28px" }}
                          class="-ms-2.5 max-w-[200px] justify-start ![font-weight:440]"
                          aria-label={ctx.t("field.host")}
                        >
                          <Icon
                            name={target() ? "server" : "monitor"}
                            size="small"
                            class="shrink-0 text-v2-icon-icon-muted"
                          />
                          <span class="truncate leading-5">{targetHostLabel(target())}</span>
                          <Show when={target() && !targetOnline()}>
                            <span class="shrink-0 text-[10px] text-[var(--v2-state-fg-danger)]">
                              ({ctx.t("target.offline")})
                            </span>
                          </Show>
                          <span class="-ms-0.5 -me-1 flex shrink-0">
                            <Icon name="chevron-down" />
                          </span>
                        </Menu.Trigger>
                        <Menu.Portal>
                          <Menu.Content>
                            <Menu.RadioGroup
                              value={target()?.serverKey ?? LOCAL_HOST_VALUE}
                              onChange={handleHostChange}
                            >
                              <Menu.RadioItem value={LOCAL_HOST_VALUE} closeOnSelect>
                                {ctx.t("target.local")}
                              </Menu.RadioItem>
                              <For each={remoteServers()}>
                                {(srv) => (
                                  <Menu.RadioItem value={srv.id} closeOnSelect>
                                    <span class="flex items-center gap-1.5">
                                      <span>{srv.name || srv.id}</span>
                                      <Show when={!srv.connected}>
                                        <span class="text-[10px] text-[var(--v2-state-fg-danger)]">
                                          ({ctx.t("target.offline")})
                                        </span>
                                      </Show>
                                    </span>
                                  </Menu.RadioItem>
                                )}
                              </For>
                              <Show
                                when={
                                  target() && !remoteServers().some((srv) => srv.id === target()?.serverKey)
                                }
                              >
                                <Menu.RadioItem value={target()!.serverKey} closeOnSelect>
                                  <span class="flex items-center gap-1.5">
                                    <span>{targetHostLabel(target())}</span>
                                    <span class="text-[10px] text-[var(--v2-state-fg-danger)]">
                                      ({ctx.t("target.offline")})
                                    </span>
                                  </span>
                                </Menu.RadioItem>
                              </Show>
                              <Show when={remoteServers().length === 0}>
                                <Menu.Item disabled>
                                  <span class="text-[11px] text-v2-text-text-faint">{ctx.t("target.noSsh")}</span>
                                </Menu.Item>
                              </Show>
                            </Menu.RadioGroup>
                          </Menu.Content>
                        </Menu.Portal>
                      </Menu>

                      <Show when={target()}>
                        <Menu gutter={6} modal={false} placement="bottom-start">
                          <Menu.Trigger
                            as={Button}
                            type="button"
                            data-action={`swarm-dir-menu-${member().name}`}
                            variant="ghost-muted"
                            size="normal"
                            disabled={busyKey() === member().name || member().status === "working"}
                            style={{ height: "28px" }}
                            class="max-w-[200px] justify-start ![font-weight:440]"
                            aria-label={ctx.t("field.directory")}
                          >
                            <Icon name="folder" size="small" class="shrink-0 text-v2-icon-icon-muted" />
                            <span class="truncate leading-5">{directoryDisplayLabel()}</span>
                            <span class="-ms-0.5 -me-1 flex shrink-0">
                              <Icon name="chevron-down" />
                            </span>
                          </Menu.Trigger>
                          <Menu.Portal>
                            <Menu.Content>
                              <Menu.RadioGroup value={directoryRadioValue()} onChange={handleDirectoryChange}>
                                <Menu.RadioItem value={DEFAULT_DIRECTORY_VALUE} closeOnSelect>
                                  {ctx.t("target.directoryDefault")}
                                </Menu.RadioItem>
                                <For each={remoteProjects()}>
                                  {(proj) => (
                                    <Menu.RadioItem value={proj.canonical} closeOnSelect>
                                      <span class="truncate" title={proj.canonical}>
                                        {compactDirectoryLabel(proj.canonical) || proj.canonical}
                                      </span>
                                    </Menu.RadioItem>
                                  )}
                                </For>
                              </Menu.RadioGroup>
                              <Menu.Separator />
                              <Menu.Item closeOnSelect onSelect={() => openCustomDirectoryDialog(member())}>
                                {ctx.t("target.directoryCustom")}
                              </Menu.Item>
                            </Menu.Content>
                          </Menu.Portal>
                        </Menu>
                      </Show>

                      <Show
                        when={
                          vscode().status === "active" &&
                          ((target()?.serverKey.startsWith("ssh:") && targetOnline()) ||
                            (!target() &&
                              Boolean(member().worktree?.directory) &&
                              (props.session.server.local || props.session.server.id.startsWith("ssh:"))))
                        }
                      >
                        <Button
                          type="button"
                          data-action={`swarm-open-vscode-${member().name}`}
                          variant="ghost-muted"
                          size="normal"
                          style={{ height: "28px" }}
                          class="gap-1.5 ![font-weight:440]"
                          onClick={() => {
                            const live = vscode()

                            if (live.status !== "active") return
                            const currentTarget = target()

                            if (currentTarget) {
                              const preferredRemoteProject =
                                remoteProjects().find(
                                  (item) =>
                                    !item.canonical.startsWith("/tmp") && !item.canonical.startsWith("/private/tmp"),
                                )?.canonical ?? remoteProjects()[0]?.canonical

                              const dir =
                                currentTarget.directory?.trim() ||
                                preferredRemoteProject ||
                                targetServer()?.data.location.default()?.directory ||
                                "~"

                              live.value.openWorkspace(props.session, {
                                serverKey: currentTarget.serverKey,
                                serverName: targetHostLabel(currentTarget),
                                directory: dir,
                              })

                              return
                            }

                            const worktreeDir = member().worktree?.directory

                            if (worktreeDir) {
                              live.value.openWorkspace(props.session, {
                                serverKey: props.session.server.local ? "local" : props.session.server.id,
                                serverName: props.session.server.local ? undefined : props.session.server.name,
                                label: member().name,
                                directory: worktreeDir,
                              })
                            }
                          }}
                        >
                          <AppIcon id="vscode" class="size-3.5 shrink-0" />
                          <span>VS Code</span>
                        </Button>
                      </Show>
                    </div>
                  </Show>

                  {/* Model + Thinking Variant on one row */}
                  <div class="flex flex-wrap items-center gap-0.5">
                    <ComposerStyleModelButton
                      testId={`swarm-model-picker-${member().name}`}
                      providerLabel={parsed().base ? meta().providerLabel : undefined}
                      modelLabel={
                        parsed().base
                          ? meta().label
                          : isLeader()
                            ? ctx.t("leader.placeholder")
                            : target()
                              ? ctx.t("model.remoteDefault")
                              : ctx.t("model.inherit")
                      }
                      muted={!parsed().base}
                      disabled={busyKey() === member().name || (Boolean(target()) && !targetOnline())}
                      ariaLabel={ctx.t("field.model")}
                      onClick={openModelPicker}
                    />
                    <ComposerStyleVariantMenu
                      testId={`swarm-variant-menu-${member().name}`}
                      value={parsed().variant}
                      defaultLabel={ctx.t("variant.default")}
                      variants={variants()}
                      disabled={busyKey() === member().name || (Boolean(target()) && !targetOnline())}
                      ariaLabel={ctx.t("field.variant")}
                      onChange={changeVariant}
                    />
                  </div>

                  {/* Local Worker Workspace & Worktree Controls (hidden for remote SSH workers) */}
                  <Show when={!isLeader() && !target()}>
                    <div class="flex flex-col gap-1.5">
                      <div class="flex flex-wrap items-center justify-between gap-2">
                        <span class="text-[11px] font-medium text-v2-text-text-faint">{ctx.t("field.workspace")}</span>
                        <Show
                          when={!member().sessionID}
                          fallback={
                            <span class="text-[11px] text-v2-text-text-muted">
                              {member().workspace === "worktree"
                                ? ctx.t("workspace.worktree")
                                : ctx.t("workspace.inherit")}
                            </span>
                          }
                        >
                          <div class="flex items-center gap-1">
                            <button
                              type="button"
                              onClick={() => void updateMemberWorkspace(member(), "inherit")}
                              class="rounded px-1.5 py-0.5 text-[11px] transition-colors"
                              classList={{
                                "bg-v2-background-bg-layer-02 text-v2-text-text-base": member().workspace === "inherit",
                                "text-v2-text-text-muted hover:text-v2-text-text-base":
                                  member().workspace !== "inherit",
                              }}
                            >
                              {ctx.t("workspace.inherit")}
                            </button>
                            <button
                              type="button"
                              disabled={!gitAvailable()}
                              onClick={() => void updateMemberWorkspace(member(), "worktree")}
                              class="rounded px-1.5 py-0.5 text-[11px] transition-colors disabled:opacity-40"
                              classList={{
                                "bg-v2-background-bg-layer-02 text-v2-text-text-base":
                                  member().workspace === "worktree",
                                "text-v2-text-text-muted hover:text-v2-text-text-base":
                                  member().workspace !== "worktree",
                              }}
                            >
                              {ctx.t("workspace.worktree")}
                            </button>
                          </div>
                        </Show>
                      </div>

                      <Show when={member().worktree}>
                        {(wt) => (
                          <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 px-2.5 py-2">
                            <div class="flex min-w-0 flex-col gap-0.5">
                              <div class="flex items-center gap-1.5">
                                <span class="text-[11.5px] font-medium text-v2-text-text-base">
                                  {wt().changedFiles > 0
                                    ? ctx.t("workspace.changedFiles", { count: String(wt().changedFiles) })
                                    : ctx.t("workspace.noChanges")}
                                </span>
                                <Show when={wt().merged}>
                                  <span class="rounded bg-v2-text-text-accent/15 px-1.5 py-0.5 text-[10px] text-v2-text-text-accent">
                                    {ctx.t("workspace.merged")}
                                  </span>
                                </Show>
                              </div>
                              <Show when={wt().branch}>
                                {(branch) => (
                                  <span class="truncate font-mono text-[10px] text-v2-text-text-faint">{branch()}</span>
                                )}
                              </Show>
                            </div>

                            <div class="flex items-center gap-1.5">
                              <Button
                                type="button"
                                size="small"
                                variant="ghost-muted"
                                data-action={`swarm-diff-${member().name}`}
                                disabled={busyKey() === `diff:${member().name}`}
                                onClick={() => void openDiffDialog(member())}
                              >
                                {ctx.t("workspace.viewDiff")}
                              </Button>
                              <Show when={wt().changedFiles > 0}>
                                <Button
                                  type="button"
                                  size="small"
                                  variant="neutral"
                                  data-action={`swarm-merge-${member().name}`}
                                  disabled={busyKey() === `merge:${member().name}`}
                                  onClick={() => void handleMergeWorktree(member())}
                                >
                                  {busyKey() === `merge:${member().name}`
                                    ? ctx.t("workspace.merging")
                                    : ctx.t("workspace.merge")}
                                </Button>
                              </Show>
                            </div>
                          </div>
                        )}
                      </Show>
                    </div>
                  </Show>

                  <Show when={member().lastError}>
                    {(err) => (
                      <p class="rounded-md bg-[var(--v2-state-fg-danger)]/10 px-2.5 py-1.5 text-[11.5px] text-[var(--v2-state-fg-danger)]">
                        {err()}
                      </p>
                    )}
                  </Show>

                  {/* Tool Calls Section (placed in right panel per user design) */}
                  <div
                    data-component="swarm-tools-list"
                    class="flex flex-col gap-2 border-t border-v2-border-border-base/70 pt-3"
                  >
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex items-center gap-1.5">
                        <span class="text-[11.5px] font-medium text-v2-text-text-base">{ctx.t("tools.title")}</span>
                        <span class="text-[11px] tabular-nums text-v2-text-text-faint">{displayedTools().length}</span>
                      </div>
                      <div class="flex items-center gap-1">
                        <button
                          type="button"
                          onClick={() => setToolScope("member")}
                          class="rounded px-1.5 py-0.5 text-[10.5px] transition-colors"
                          classList={{
                            "bg-v2-background-bg-layer-02 text-v2-text-text-base": toolScope() === "member",
                            "text-v2-text-text-faint hover:text-v2-text-text-base": toolScope() !== "member",
                          }}
                        >
                          {ctx.t("tools.scopeMember")}
                        </button>
                        <button
                          type="button"
                          onClick={() => setToolScope("all")}
                          class="rounded px-1.5 py-0.5 text-[10.5px] transition-colors"
                          classList={{
                            "bg-v2-background-bg-layer-02 text-v2-text-text-base": toolScope() === "all",
                            "text-v2-text-text-faint hover:text-v2-text-text-base": toolScope() !== "all",
                          }}
                        >
                          {ctx.t("tools.scopeAll")}
                        </button>
                      </div>
                    </div>

                    <Show
                      when={displayedTools().length > 0}
                      fallback={<p class="text-[11.5px] text-v2-text-text-faint">{ctx.t("tools.empty")}</p>}
                    >
                      <div class="flex max-h-60 flex-col gap-1 overflow-y-auto pr-0.5">
                        <For each={displayedTools()}>
                          {(tool) => (
                            <div
                              data-component="swarm-tool-row"
                              class="flex items-start gap-2 rounded-md bg-v2-background-bg-layer-01/75 px-2 py-1.5"
                            >
                              <span class="mt-0.5 flex size-3.5 shrink-0 items-center justify-center text-v2-icon-icon-muted">
                                <Show
                                  when={tool.status === "running"}
                                  fallback={
                                    <Icon
                                      name={tool.status === "error" ? "circle-xmark" : "check"}
                                      size="small"
                                      class={tool.status === "error" ? "text-[var(--v2-state-fg-danger)]" : undefined}
                                    />
                                  }
                                >
                                  <Spinner class="size-3 text-v2-text-text-accent" />
                                </Show>
                              </span>
                              <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                                <div class="flex items-center gap-1.5">
                                  <Show when={toolScope() === "all"}>
                                    <span class="rounded bg-v2-background-bg-layer-02 px-1 text-[10px] text-v2-text-text-muted">
                                      {tool.memberName}
                                    </span>
                                  </Show>
                                  <span class="truncate font-mono text-[11px] font-medium text-v2-text-text-base">
                                    {tool.name}
                                  </span>
                                </div>
                                <Show when={tool.summary}>
                                  {(summary) => (
                                    <span class="truncate font-mono text-[10.5px] text-v2-text-text-muted">
                                      {summary()}
                                    </span>
                                  )}
                                </Show>
                              </div>
                            </div>
                          )}
                        </For>
                      </div>
                    </Show>
                  </div>
                </div>
              )
            })()}
          </Match>

          <Match when={inspectorTab() === "tasks"}>
            <div data-component="swarm-tasks-list" class="flex flex-col gap-2">
              <Show
                when={tasks().length > 0}
                fallback={<p class="text-[12px] leading-5 text-v2-text-text-faint">{ctx.t("tasks.empty")}</p>}
              >
                <For each={tasks()}>
                  {(task) => (
                    <div class="flex items-start gap-2 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 px-2.5 py-2">
                      <span class="mt-0.5 flex size-4 shrink-0 items-center justify-center text-v2-icon-icon-muted">
                        <Show
                          when={task.status === "in_progress"}
                          fallback={
                            <Show
                              when={task.status === "completed"}
                              fallback={
                                <span
                                  class="size-2 rounded-full"
                                  classList={{
                                    "bg-[var(--v2-state-fg-danger)]": task.status === "blocked",
                                    "border border-v2-text-text-faint": task.status === "pending",
                                  }}
                                />
                              }
                            >
                              <Icon name="check" size="small" class="text-v2-text-text-accent" />
                            </Show>
                          }
                        >
                          <Spinner class="size-3 text-v2-text-text-accent" />
                        </Show>
                      </span>
                      <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                        <div class="flex items-center justify-between gap-2">
                          <span
                            class="truncate text-[12px] font-medium text-v2-text-text-base"
                            classList={{ "line-through text-v2-text-text-muted": task.status === "completed" }}
                          >
                            {task.title}
                          </span>
                          <Show when={task.owner}>
                            {(owner) => (
                              <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1.5 py-0.5 text-[10px] text-v2-text-text-muted">
                                @{owner()}
                              </span>
                            )}
                          </Show>
                        </div>
                        <Show when={task.description}>
                          {(desc) => <p class="text-[11px] leading-4 text-v2-text-text-muted">{desc()}</p>}
                        </Show>
                        <span class="text-[10px] text-v2-text-text-faint">
                          {ctx.t(`tasks.status.${task.status}`)}
                        </span>
                      </div>
                    </div>
                  )}
                </For>
              </Show>
            </div>
          </Match>

          <Match when={inspectorTab() === "details"}>
            {(() => {
              const member = selectedMember
              const isLeader = () => member().role === "leader"
              const target = () => member().target
              const rawModel = () => (isLeader() ? leaderEffectiveModel() : member().model ?? "")

              const directoryPath = () =>
                target()?.directory ||
                member().worktree?.directory ||
                props.snapshot()?.directory ||
                props.session.directory ||
                "—"

              const formattedUpdated = () => {
                const ts = member().updatedAt

                if (!ts) return "—"

                return new Intl.DateTimeFormat(undefined, {
                  hour: "2-digit",
                  minute: "2-digit",
                  second: "2-digit",
                  hour12: false,
                }).format(new Date(ts))
              }

              return (
                <div data-component="swarm-member-details" class="flex flex-col gap-3.5">
                  <div class="flex items-center justify-between gap-2">
                    <div class="flex min-w-0 items-center gap-2">
                      <span class="truncate text-[14px] font-medium leading-5 text-v2-text-text-base">
                        {member().name}
                      </span>
                      <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1.5 py-0.5 text-[10px] font-medium text-v2-text-text-muted">
                        {isLeader() ? ctx.t("detail.roleLeader") : ctx.t("detail.roleWorker")}
                      </span>
                      <span class="shrink-0 rounded-full bg-v2-background-bg-layer-02 px-2 py-0.5 text-[10.5px] text-v2-text-text-muted">
                        {statusText(member().status)}
                      </span>
                    </div>

                    <Show when={!isLeader() && member().sessionID}>
                      <button
                        type="button"
                        onClick={() => props.onOpenSession(member().sessionID, member().target?.serverKey)}
                        class="shrink-0 rounded-md px-2 py-1 text-[11px] text-v2-text-text-muted transition-colors hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base"
                      >
                        {ctx.t("inspector.openSession")}
                      </button>
                    </Show>
                  </div>

                  {/* Role Brief / Leader Summary */}
                  <div class="flex flex-col gap-1">
                    <span class="text-[11px] font-medium text-v2-text-text-faint">{ctx.t("field.brief")}</span>
                    <p class="text-[12px] leading-5 text-v2-text-text-muted whitespace-pre-wrap break-words">
                      {isLeader()
                        ? ctx.t("detail.leaderSummary")
                        : member().brief || ctx.t("inspector.briefEmpty", { name: member().name })}
                    </p>
                  </div>

                  {/* Execution Device, Workspace & Worktree Details */}
                  <div class="flex flex-col gap-2 border-t border-v2-border-border-base pt-3">
                    <div class="flex items-center justify-between gap-2">
                      <span class="text-[11px] font-medium text-v2-text-text-faint">{ctx.t("field.host")}</span>
                      <span class="text-[11.5px] text-v2-text-text-muted">
                        {targetHostLabel(target())}
                        <Show when={target() && !isTargetOnline(target())}>
                          <span class="ms-1 text-[10.5px] text-[var(--v2-state-fg-danger)]">
                            ({ctx.t("target.offline")})
                          </span>
                        </Show>
                      </span>
                    </div>

                    <Show when={!target()}>
                      <div class="flex items-center justify-between gap-2">
                        <span class="text-[11px] font-medium text-v2-text-text-faint">{ctx.t("field.workspace")}</span>
                        <span class="text-[11.5px] text-v2-text-text-muted">
                          {member().workspace === "worktree"
                            ? ctx.t("workspace.worktree")
                            : ctx.t("workspace.inherit")}
                        </span>
                      </div>
                    </Show>

                    <div class="flex flex-col gap-0.5">
                      <span class="text-[11px] font-medium text-v2-text-text-faint">{ctx.t("detail.directory")}</span>
                      <span class="font-mono text-[11px] leading-4 text-v2-text-text-muted break-all select-text">
                        {directoryPath()}
                      </span>
                    </div>

                    <Show when={member().worktree?.branch}>
                      {(branch) => (
                        <div class="flex flex-col gap-0.5">
                          <span class="text-[11px] font-medium text-v2-text-text-faint">{ctx.t("detail.branch")}</span>
                          <span class="font-mono text-[11px] leading-4 text-v2-text-text-muted break-all select-text">
                            {branch()}
                          </span>
                        </div>
                      )}
                    </Show>

                    <Show when={member().worktree}>
                      {(wt) => (
                        <div class="flex flex-col gap-1">
                          <div class="flex items-center justify-between gap-2">
                            <span class="text-[11px] font-medium text-v2-text-text-faint">
                              {ctx.t("detail.changedFiles")}
                            </span>
                            <Show when={wt().files.length > 0}>
                              <button
                                type="button"
                                onClick={() => void openDiffDialog(member())}
                                class="text-[11px] text-v2-text-text-accent hover:underline"
                              >
                                {ctx.t("workspace.viewDiff")}
                              </button>
                            </Show>
                          </div>
                          <Show
                            when={wt().files.length > 0}
                            fallback={
                              <span class="text-[11.5px] text-v2-text-text-faint">
                                {ctx.t("detail.noChangedFiles")}
                              </span>
                            }
                          >
                            <div class="flex flex-col gap-1 rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 px-2.5 py-2">
                              <For each={wt().files}>
                                {(file) => (
                                  <span class="font-mono text-[11px] leading-4 text-v2-text-text-base break-all select-text">
                                    {file}
                                  </span>
                                )}
                              </For>
                            </div>
                          </Show>
                        </div>
                      )}
                    </Show>
                  </div>

                  {/* Metadata */}
                  <div class="flex flex-col gap-1.5 border-t border-v2-border-border-base pt-3 text-[11.5px]">
                    <div class="flex items-center justify-between gap-3">
                      <span class="shrink-0 text-v2-text-text-faint">{ctx.t("detail.modelId")}</span>
                      <span class="truncate font-mono text-[11px] text-v2-text-text-muted select-text">
                        {rawModel() || (target() ? ctx.t("model.remoteDefault") : ctx.t("model.inherit"))}
                      </span>
                    </div>
                    <div class="flex items-center justify-between gap-3">
                      <span class="shrink-0 text-v2-text-text-faint">{ctx.t("detail.sessionId")}</span>
                      <span class="truncate font-mono text-[11px] text-v2-text-text-muted select-text">
                        {member().sessionID || ctx.t("detail.sessionPending")}
                      </span>
                    </div>
                    <div class="flex items-center justify-between gap-3">
                      <span class="shrink-0 text-v2-text-text-faint">{ctx.t("detail.updatedAt")}</span>
                      <span class="tabular-nums text-v2-text-text-muted">{formattedUpdated()}</span>
                    </div>
                  </div>

                  <Show when={member().lastError}>
                    {(err) => (
                      <p class="rounded-md bg-[var(--v2-state-fg-danger)]/10 px-2.5 py-1.5 text-[11.5px] text-[var(--v2-state-fg-danger)]">
                        {err()}
                      </p>
                    )}
                  </Show>
                </div>
              )
            })()}
          </Match>
        </Switch>
      </section>
    </div>
  )
}
