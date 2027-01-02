import {
  createEffect,
  createMemo,
  ErrorBoundary,
  For,
  getOwner,
  onCleanup,
  onMount,
  runWithOwner,
  Show,
  untrack,
  type Component,
  type JSX,
  type ParentProps,
} from "solid-js"
import { Portal, render } from "solid-js/web"
import {
  MarkdownProvider,
  useMarkdown,
  type MarkdownCodeAction,
  type MarkdownCodeBlock,
  type MarkdownCodeBlocks,
} from "@opencode/session-ui/context/markdown"
import { HtmlWidget } from "@opencode/session-ui/html-widget"
import { SourcesProvider } from "@opencode/session-ui/context/sources"
import { sourcesExperiment } from "@opencode/session-ui/sources/experiment"
import { useTheme } from "@opencode/ui/theme/context"
import type { DesktopTheme } from "@opencode/ui/theme/types"
import {
  CodeBlock,
  CodeBlockAction,
  InlineCard,
  Style,
  Theme,
  type CodeBlockProps,
  type InlineCardProps,
  type MountedSession,
} from "@opencode/plugin/gui"
import { BuiltinSlot, type BuiltinSlotMap } from "@opencode/plugin/gui/builtin"
import { PluginContext } from "@opencode/plugin/gui/host"
import { usePluginAttachment } from "./host-apis"
import { usePluginHost, type Item } from "./host"
import { GenericInlineCard, parseInlineCard } from "./inline-card"
import { createLinkCheck } from "./link-check"
import { parseWorkspaceDeepLink } from "./workspace-host"

/**
 * Renders one plugin contribution with its context and error isolation: a contribution that throws records the
 * error and renders nothing, then runs `failed`, and the rest of the window keeps working. Contributions render on
 * timeline rows only as code block content, for a block whose language a plugin claimed, once it is complete; the
 * session header slot is per timeline.
 */
export function Contribution(props: { plugin: string; failed?: () => void; children: () => JSX.Element }) {
  const host = usePluginHost()

  return (
    <Show when={host.context(props.plugin)} keyed>
      {(context) => (
        <ErrorBoundary
          fallback={(error) => {
            onMount(() => {
              host.fail(props.plugin, error)
              props.failed?.()
            })

            return null
          }}
        >
          {/* Untracked: a contribution renders once; its own reactivity updates it in place. */}
          <PluginContext.Provider value={context}>{untrack(props.children)}</PluginContext.Provider>
        </ErrorBoundary>
      )}
    </Show>
  )
}

export function PluginSlot<At extends keyof BuiltinSlotMap>(props: {
  at: At
  input: BuiltinSlotMap[At]
  fallback?: JSX.Element
}) {
  const host = usePluginHost()

  const items = createMemo(() =>
    host
      .items(BuiltinSlot)
      .filter((item) => item.value.at === props.at)
      .toSorted((a, b) => (a.value.order ?? 0) - (b.value.order ?? 0)),
  )

  return (
    <For each={items()} fallback={props.fallback}>
      {(item) => (
        <Contribution plugin={item.plugin}>
          {() =>
            // SAFETY: items are filtered to `at === props.at`, and a slot's render takes that slot's input.
            (item.value.render as (input: BuiltinSlotMap[At]) => JSX.Element)(props.input)
          }
        </Contribution>
      )}
    </For>
  )
}

export function PluginStyles() {
  const host = usePluginHost()

  return (
    <Portal mount={document.head}>
      <For each={host.items(Style)}>{(item) => <style data-plugin={item.plugin}>{item.value}</style>}</For>
    </Portal>
  )
}

/**
 * Lists each contributed theme in the theme picker, keyed by plugin, while it is contributed. Once every plugin the
 * window runs has settled (`loaded`: the plugin list has arrived), a selected theme no plugin contributed is not
 * coming, and the theme provider shows the default theme.
 */
export function PluginThemes(props: { loaded: () => boolean }) {
  const host = usePluginHost()
  const theme = useTheme()

  const settled = createMemo(
    () =>
      props.loaded() &&
      host.ready() &&
      host.definitions().every((definition) => {
        if (!definition.windowEntry) return true

        const status = host.status(definition.id)

        return status === "active" || status === "failed" || status === "disabled"
      }),
  )

  // Hands the settled plugin set to the theme provider, outside the plugin host.
  createEffect(() => {
    if (settled()) theme.settle()
  })

  return (
    <For each={host.items(Theme)}>
      {(item) => {
        // SAFETY: an SDK theme has the bundled themes' shape with colors typed as plain strings; the resolver parses
        // any string without throwing (a malformed color resolves to black), so the narrower color types add nothing.
        onCleanup(theme.registerTheme({ ...item.value, id: `${item.plugin}:${item.value.id}` } as DesktopTheme))

        return null
      }}
    </For>
  )
}

/**
 * Routes local markdown links in the session to plugin LinkHandler contributions, keeping image loading, and hands
 * fenced code blocks to plugin CodeBlock and CodeBlockAction contributions. A turn's sources chip opens its turn
 * through the Sources plugin's handler.
 */
export function PluginLinks(
  props: ParentProps<{ session?: MountedSession; active?: boolean; onSendReply?: (text: string) => void }>,
) {
  const host = usePluginHost()
  const attachment = usePluginAttachment()
  const markdown = useMarkdown()

  // Checks untracked: markdown calls this inside its render effect, which must not follow the routed session.
  const localFileExists = createLinkCheck(
    () => props.active !== false,
    (href) => {
      if (parseWorkspaceDeepLink(href)) return true

      if (!props.session) return false

      return host.links.exists({ href, session: props.session })
    },
  )

  const openLocalFile = (href: string) => {
    const target = parseWorkspaceDeepLink(href)

    if (target) {
      attachment.workspace.open(target.id, target.subpath)

      return
    }

    if (!props.session) return
    void host.links.open({ href, session: props.session })
  }

  const sendReply = (text: string) => {
    if (props.onSendReply) {
      props.onSendReply(text)

      return
    }

    if (props.session?.id) {
      void props.session.server.data.session.prompt({
        sessionID: props.session.id,
        delivery: "steer",
        text,
        metadata: { displayText: text },
      })

      return
    }

    void attachment.workspace.sendToChat(text)
  }

  const Links = (inner: ParentProps<{ codeBlocks: MarkdownCodeBlocks | false }>) => (
    <MarkdownProvider
      readImage={markdown?.readImage}
      readMedia={markdown?.readMedia}
      openLocalFile={openLocalFile}
      localFileExists={localFileExists}
      codeBlocks={inner.codeBlocks}
    >
      {inner.children}
    </MarkdownProvider>
  )

  const codeBlocks = createCodeBlocks(
    () => props.session,
    Links,
    attachment.workspace.open,
    sendReply,
  )

  return (
    <Links codeBlocks={codeBlocks}>
      <SourcesProvider
        enabled={sourcesExperiment.enabled}
        icons={sourcesExperiment.icons}
        onOpen={(from) => {
          if (!props.session) return
          void host.links.open({ href: from, origin: "sources", session: props.session })
        }}
      >
        {props.children}
      </SourcesProvider>
    </Links>
  )
}

const BUILTIN_CARD_LANGUAGES = ["pigu-card", "mcp-app"] as const
const BUILTIN_HTML_LANGUAGES = ["pigu-widget", "html-preview", "html", "svg"] as const
const BUILTIN_HTML_LANGUAGE_SET = new Set<string>(BUILTIN_HTML_LANGUAGES)

/**
 * The `CodeBlock`, `InlineCard` renderers and `CodeBlockAction` buttons for the session's Markdown, by language.
 * Markdown asks only for complete blocks of a listed language. Content renders inside `Provider` with code block
 * content off, under the plugin's error isolation: a render that throws or declines shows the code again.
 */
function createCodeBlocks(
  session: () => MountedSession | undefined,
  Provider: Component<ParentProps<{ codeBlocks: false }>>,
  openWorkspace: (workspaceId: string, subpath?: string) => void,
  sendReply: (text: string) => void,
): MarkdownCodeBlocks {
  const host = usePluginHost()
  const owner = getOwner()
  const wrapped = new WeakMap<Item<CodeBlockAction>, MarkdownCodeAction>()

  // The renderer each language goes to and the action buttons; a new value only when one of them changes, so markdown
  // decorates its blocks again only then.
  const current = createMemo(
    () => {
      const renderers = new Map<string, Item<CodeBlock>>()
      host.items(CodeBlock).forEach((item) =>
        item.value.languages.forEach((language) => {
          const key = language.toLowerCase()

          if (!renderers.has(key)) renderers.set(key, item)
        }),
      )
      const cards = host.items(InlineCard).toSorted((a, b) => (a.value.order ?? 0) - (b.value.order ?? 0))
      const cardLanguages = new Set<string>([...BUILTIN_CARD_LANGUAGES, ...BUILTIN_HTML_LANGUAGES])
      cards.forEach((item) => item.value.kinds.forEach((kind) => cardLanguages.add(kind.toLowerCase())))
      const actions = host.items(CodeBlockAction).toSorted((a, b) => (a.value.order ?? 0) - (b.value.order ?? 0))

      return {
        renderers,
        cards,
        items: actions,
        render: new Set([...renderers.keys(), ...cardLanguages]),
        actions: new Set(actions.flatMap((item) => item.value.languages.map((language) => language.toLowerCase()))),
      }
    },
    undefined,
    {
      equals: (a, b) =>
        a.items.length === b.items.length &&
        a.items.every((item, index) => item === b.items[index]) &&
        a.cards.length === b.cards.length &&
        a.cards.every((item, index) => item === b.cards[index]) &&
        a.renderers.size === b.renderers.size &&
        [...a.renderers].every(([language, item]) => b.renderers.get(language) === item),
    },
  )

  const input = (block: MarkdownCodeBlock): CodeBlockProps | undefined => {
    const activeSession = session()

    if (!activeSession) return undefined

    return {
      code: block.code,
      language: block.language,
      get session() {
        return session() ?? activeSession
      },
    }
  }

  const action = (item: Item<CodeBlockAction>) => {
    const known = wrapped.get(item)

    if (known) return known

    // Getters, so a title read from the locale follows it.
    const next: MarkdownCodeAction = {
      get icon() {
        return item.value.icon
      },
      get title() {
        return item.value.title
      },
      run: (block) => {
        const blockInput = input(block)

        if (!blockInput) return
        void Promise.try(() => item.value.run(blockInput)).catch((cause: unknown) =>
          console.error(`[plugin] ${item.plugin}`, cause),
        )
      },
    }

    wrapped.set(item, next)

    return next
  }

  return {
    current,
    render(target, block, fallback) {
      const snapshot = untrack(current)
      const parsedCard = parseInlineCard(block.code, block.language)
      const matchedCard = snapshot.cards.find((card) => {
        const matchesKind = card.value.kinds.some(
          (kind) => kind.toLowerCase() === parsedCard.kind || kind.toLowerCase() === block.language,
        )

        if (!matchesKind) return false

        if (!card.value.match) return true

        return card.value.match({ kind: parsedCard.kind, data: parsedCard.data, raw: block.code })
      })

      if (matchedCard) {
        const cardProps: InlineCardProps = {
          kind: parsedCard.kind,
          raw: block.code,
          data: parsedCard.data,
          get session() {
            return session()
          },
          openWorkspace,
          sendReply,
        }

        return runWithOwner(owner, () =>
          render(
            () => (
              <Provider codeBlocks={false}>
                <Contribution plugin={matchedCard.plugin} failed={fallback}>
                  {() => {
                    const view = matchedCard.value.render(cardProps)

                    if (view === undefined || view === null) queueMicrotask(fallback)

                    return view
                  }}
                </Contribution>
              </Provider>
            ),
            target,
          ),
        )
      }

      if (
        (block.language === "pigu-card" || block.language === "mcp-app") &&
        parsedCard.generic
      ) {
        const card = parsedCard.generic

        return runWithOwner(owner, () =>
          render(
            () => (
              <Provider codeBlocks={false}>
                <GenericInlineCard card={card} openWorkspace={openWorkspace} sendReply={sendReply} />
              </Provider>
            ),
            target,
          ),
        )
      }

      const item = snapshot.renderers.get(block.language)
      const blockInput = input(block)

      if (item && blockInput) {
        return runWithOwner(owner, () =>
          render(
            () => (
              <Provider codeBlocks={false}>
                <Contribution plugin={item.plugin} failed={fallback}>
                  {() => {
                    const view = item.value.render(blockInput)

                    // Declined: markdown shows the code again once this render returns.
                    if (view === undefined || view === null) queueMicrotask(fallback)

                    return view
                  }}
                </Contribution>
              </Provider>
            ),
            target,
          ),
        )
      }

      if (BUILTIN_HTML_LANGUAGE_SET.has(block.language) && block.code.trim()) {
        return runWithOwner(owner, () =>
          render(
            () => (
              <Provider codeBlocks={false}>
                <HtmlWidget code={block.code} language={block.language} onSendPrompt={sendReply} />
              </Provider>
            ),
            target,
          ),
        )
      }

      return
    },
    actions: (language) =>
      current()
        .items.filter((item) => item.value.languages.some((name) => name.toLowerCase() === language))
        .map(action),
  }
}
