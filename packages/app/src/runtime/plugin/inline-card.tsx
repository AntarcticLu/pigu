import { Option, Schema } from "effect"
import { For, Show } from "solid-js"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { useLanguage } from "@/runtime/i18n/language"

export type GenericCardField = {
  readonly label: string
  readonly value: string
}

export type GenericCardAction = {
  readonly label: string
  readonly variant?: "primary" | "secondary" | "danger"
  readonly prompt?: string
  readonly workspace?: {
    readonly id: string
    readonly subpath?: string
  }
}

export type GenericCardPayload = {
  readonly kind: string
  readonly title: string
  readonly subtitle?: string
  readonly description?: string
  readonly badge?: string
  readonly status?: "info" | "success" | "warning" | "danger"
  readonly fields?: readonly GenericCardField[]
  readonly workspace?: {
    readonly id: string
    readonly subpath?: string
    readonly label?: string
  }
  readonly actions?: readonly GenericCardAction[]
}

export type ParsedInlineCard = {
  readonly kind: string
  readonly data: unknown
  readonly generic?: GenericCardPayload
}

const WorkspaceLinkSchema = Schema.Struct({
  id: Schema.String,
  subpath: Schema.optional(Schema.String),
  label: Schema.optional(Schema.String),
})

const CardFieldSchema = Schema.Struct({
  label: Schema.String,
  value: Schema.Union([Schema.String, Schema.Number, Schema.Boolean]),
})

const CardActionSchema = Schema.Struct({
  label: Schema.String,
  variant: Schema.optional(Schema.Literals(["primary", "secondary", "danger"])),
  prompt: Schema.optional(Schema.String),
  workspace: Schema.optional(WorkspaceLinkSchema),
})

const RawCardSchema = Schema.Struct({
  kind: Schema.optional(Schema.String),
  type: Schema.optional(Schema.String),
  title: Schema.optional(Schema.String),
  subtitle: Schema.optional(Schema.String),
  description: Schema.optional(Schema.String),
  badge: Schema.optional(Schema.String),
  status: Schema.optional(Schema.Literals(["info", "success", "warning", "danger"])),
  fields: Schema.optional(Schema.Array(CardFieldSchema)),
  workspace: Schema.optional(WorkspaceLinkSchema),
  actions: Schema.optional(Schema.Array(CardActionSchema)),
})

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

const decodeCard = Schema.decodeUnknownOption(RawCardSchema)

/**
 * Parses a fenced code block for `InlineCard` dispatch and optional built-in `pigu-card` / `mcp-app` rendering.
 */
export function parseInlineCard(raw: string, language: string): ParsedInlineCard {
  const normalizedLang = language.trim().toLowerCase()
  const trimmed = raw.trim()

  if (!trimmed.startsWith("{") && !trimmed.startsWith("[")) {
    return { kind: normalizedLang, data: undefined }
  }

  const parsed = Option.getOrUndefined(decodeJson(trimmed))
  const card = Option.getOrUndefined(decodeCard(parsed))

  if (!card) return { kind: normalizedLang, data: parsed }

  const explicitKind = (card.kind?.trim() || card.type?.trim() || normalizedLang).toLowerCase()
  const title = card.title?.trim() ?? ""

  if (!title) return { kind: explicitKind, data: parsed }

  const fields = card.fields?.map((entry) => ({
    label: entry.label,
    value: String(entry.value),
  }))

  const workspace =
    card.workspace && card.workspace.id.trim()
      ? {
          id: card.workspace.id.trim(),
          subpath: card.workspace.subpath?.trim() || undefined,
          label: card.workspace.label?.trim() || undefined,
        }
      : undefined

  const actions = card.actions?.flatMap((entry): GenericCardAction[] => {
    const label = entry.label.trim()

    if (!label) return []

    const target =
      entry.workspace && entry.workspace.id.trim()
        ? { id: entry.workspace.id.trim(), subpath: entry.workspace.subpath?.trim() || undefined }
        : undefined

    return [
      {
        label,
        variant: entry.variant,
        prompt: entry.prompt?.trim() || undefined,
        workspace: target,
      },
    ]
  })

  return {
    kind: explicitKind,
    data: parsed,
    generic: {
      kind: explicitKind,
      title,
      subtitle: card.subtitle?.trim() || undefined,
      description: card.description?.trim() || undefined,
      badge: card.badge?.trim() || undefined,
      status: card.status,
      fields: fields && fields.length > 0 ? fields : undefined,
      workspace,
      actions: actions && actions.length > 0 ? actions : undefined,
    },
  }
}

function statusDotClass(status: GenericCardPayload["status"]): string {
  if (status === "success") return "bg-emerald-500"

  if (status === "warning") return "bg-amber-500"

  if (status === "danger") return "bg-rose-500"

  return "bg-v2-icon-icon-accent"
}

/** Built-in generic interactive card rendered for ```pigu-card / ```mcp-app blocks when no custom InlineCard claims them. */
export function GenericInlineCard(props: {
  card: GenericCardPayload
  openWorkspace: (workspaceId: string, subpath?: string) => void
  sendReply: (text: string) => void
}) {
  const language = useLanguage()

  return (
    <div
      data-slot="pigu-inline-card"
      data-card-kind={props.card.kind}
      class="my-2 flex flex-col gap-2.5 rounded-[10px] border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3.5 text-v2-text-text-base shadow-xs"
    >
      <div class="flex items-start justify-between gap-2">
        <div class="flex min-w-0 items-start gap-2">
          <span
            class={`mt-1.5 size-2 shrink-0 rounded-full ${statusDotClass(props.card.status)}`}
            aria-hidden="true"
          />
          <div class="flex min-w-0 flex-col gap-0.5">
            <div class="flex flex-wrap items-center gap-1.5">
              <span class="text-[13px] font-medium leading-5 text-v2-text-text-base">{props.card.title}</span>
              <Show when={props.card.badge}>
                {(badge) => (
                  <span class="rounded-full border border-v2-border-border-muted bg-v2-background-bg-layer-02 px-1.5 py-0.5 text-[11px] leading-none text-v2-text-text-muted">
                    {badge()}
                  </span>
                )}
              </Show>
            </div>
            <Show when={props.card.subtitle}>
              {(subtitle) => <span class="text-[12px] leading-4 text-v2-text-text-muted">{subtitle()}</span>}
            </Show>
          </div>
        </div>
        <Show when={props.card.workspace}>
          {(target) => (
            <button
              type="button"
              class="inline-flex shrink-0 items-center gap-1 rounded-[6px] border border-v2-border-border-base bg-v2-background-bg-base px-2 py-1 text-[11px] font-medium text-v2-text-text-base transition-colors hover:bg-v2-background-bg-layer-02"
              onClick={() => props.openWorkspace(target().id, target().subpath)}
            >
              <span>{target().label ?? language.tr("在工作区打开", "Open Workspace")}</span>
              <Icon name="arrow-up-right" size="small" />
            </button>
          )}
        </Show>
      </div>

      <Show when={props.card.description}>
        {(description) => <p class="m-0 text-[12px] leading-5 text-v2-text-text-muted">{description()}</p>}
      </Show>

      <Show when={props.card.fields}>
        {(fields) => (
          <div class="grid grid-cols-[repeat(auto-fit,minmax(120px,1fr))] gap-2 rounded-[8px] border border-v2-border-border-muted/70 bg-v2-background-bg-base/70 px-2.5 py-2">
            <For each={fields()}>
              {(field) => (
                <div class="flex min-w-0 flex-col gap-0.5">
                  <span class="truncate text-[11px] text-v2-text-text-faint">{field.label}</span>
                  <span class="truncate text-[12px] font-medium text-v2-text-text-base">{field.value}</span>
                </div>
              )}
            </For>
          </div>
        )}
      </Show>

      <Show when={props.card.actions}>
        {(actions) => (
          <div class="flex flex-wrap items-center gap-1.5 pt-0.5">
            <For each={actions()}>
              {(action) => (
                <Button
                  size="small"
                  variant={action.variant === "primary" ? "contrast" : action.variant === "danger" ? "danger" : "ghost"}
                  onClick={() => {
                    if (action.workspace) props.openWorkspace(action.workspace.id, action.workspace.subpath)

                    if (action.prompt) props.sendReply(action.prompt)
                  }}
                >
                  {action.label}
                </Button>
              )}
            </For>
          </div>
        )}
      </Show>
    </div>
  )
}
