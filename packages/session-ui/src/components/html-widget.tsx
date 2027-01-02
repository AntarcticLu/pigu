import { createEffect, createMemo, createSignal, createUniqueId, onCleanup, onMount, Show } from "solid-js"
import { useI18n } from "@opencode/ui/context/i18n"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogHeader, DialogTitle } from "@opencode/ui/dialog"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Tooltip } from "@opencode/ui/tooltip"
import { writeClipboard } from "./markdown-clipboard"
import {
  buildSandboxedHtmlDocument,
  detectWidgetFormat,
  looksRenderableHtml,
  MAX_INLINE_WIDGET_HEIGHT,
  MIN_WIDGET_HEIGHT,
  parseWidgetBridgeMessage,
  readDocumentWidgetTheme,
  type HtmlWidgetFormat,
} from "./html-widget-document"

export type HtmlWidgetMode = "preview" | "code"

export type HtmlWidgetProps = {
  code: string
  language?: string
  title?: string
  description?: string
  initialHeight?: number
  allowNetwork?: boolean
  defaultMode?: HtmlWidgetMode
  onSendPrompt?: (text: string) => void
  onSizeChange?: () => void
}

function downloadWidgetFile(code: string, format: HtmlWidgetFormat, title?: string) {
  const safeBase = (title?.trim() || (format === "svg" ? "pigu-graphic" : "pigu-widget"))
    .replace(/[^\w\u4e00-\u9fff-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64)
  const ext = format === "svg" ? "svg" : "html"
  const mime = format === "svg" ? "image/svg+xml;charset=utf-8" : "text/html;charset=utf-8"
  const blob = new Blob([code], { type: mime })
  const url = URL.createObjectURL(blob)
  const link = document.createElement("a")
  link.href = url
  link.download = `${safeBase || "pigu-widget"}.${ext}`
  document.body.appendChild(link)
  link.click()
  link.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

function resolveDefaultMode(props: HtmlWidgetProps, format: HtmlWidgetFormat): HtmlWidgetMode {
  if (props.defaultMode) return props.defaultMode

  const lang = props.language?.trim().toLowerCase() ?? ""

  if (format === "svg" || lang === "pigu-widget" || lang === "html-preview") return "preview"

  if (lang === "html") return looksRenderableHtml(props.code) ? "preview" : "code"

  return "preview"
}

function WidgetFrame(props: {
  code: string
  format: HtmlWidgetFormat
  allowNetwork: boolean
  initialHeight: number
  fullscreen?: boolean
  reloadKey: number
  onSendPrompt?: (text: string) => void
  onSizeChange?: () => void
}) {
  const widgetId = createUniqueId()
  const [height, setHeight] = createSignal(
    Math.min(MAX_INLINE_WIDGET_HEIGHT, Math.max(MIN_WIDGET_HEIGHT, props.initialHeight)),
  )
  let iframeRef: HTMLIFrameElement | undefined

  const srcdoc = createMemo(() => {
    void props.reloadKey
    return buildSandboxedHtmlDocument({
      code: props.code,
      format: props.format,
      widgetId,
      allowNetwork: props.allowNetwork,
      theme: readDocumentWidgetTheme(),
    })
  })

  const postTheme = () => {
    const win = iframeRef?.contentWindow

    if (!win) return
    const theme = readDocumentWidgetTheme()
    win.postMessage(
      {
        source: "pigu-host",
        widgetId,
        type: "theme",
        colorScheme: theme.colorScheme,
        vars: theme.vars,
      },
      "*",
    )
  }

  onMount(() => {
    const onMessage = (event: MessageEvent) => {
      if (!iframeRef || event.source !== iframeRef.contentWindow) return
      const msg = parseWidgetBridgeMessage(event.data, widgetId)

      if (!msg) return

      if (msg.type === "resize") {
        if (!props.fullscreen && msg.height !== height()) {
          setHeight(msg.height)
          props.onSizeChange?.()
        }

        return
      }

      if (msg.type === "send-prompt") {
        props.onSendPrompt?.(msg.text)

        return
      }

      if (msg.type === "copy") {
        void writeClipboard(msg.text)

        return
      }

      if (msg.type === "open-link") {
        window.open(msg.href, "_blank", "noopener,noreferrer")
      }
    }

    window.addEventListener("message", onMessage)

    const observer = new MutationObserver(postTheme)
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "style", "data-theme", "data-color-scheme"],
    })

    onCleanup(() => {
      window.removeEventListener("message", onMessage)
      observer.disconnect()
    })
  })

  createEffect(() => {
    void props.code
    void props.reloadKey
    void props.allowNetwork
    if (!props.fullscreen) {
      setHeight(Math.min(MAX_INLINE_WIDGET_HEIGHT, Math.max(MIN_WIDGET_HEIGHT, props.initialHeight)))
    }
  })

  return (
    <iframe
      ref={(el) => (iframeRef = el)}
      data-slot="html-widget-frame"
      data-sandbox-network={props.allowNetwork ? "https" : "none"}
      title={props.format === "svg" ? "SVG Preview" : "HTML Widget Preview"}
      sandbox="allow-scripts allow-forms"
      referrerPolicy="no-referrer"
      srcdoc={srcdoc()}
      onLoad={postTheme}
      style={props.fullscreen ? { height: "100%" } : { height: `${height()}px` }}
    />
  )
}

export function HtmlWidget(props: HtmlWidgetProps) {
  const i18n = useI18n()
  const dialog = useDialog()
  const isZh = () => i18n.locale().toLowerCase().startsWith("zh")
  const tr = (zh: string, en: string) => (isZh() ? zh : en)

  const format = createMemo(() => detectWidgetFormat(props.code, props.language))
  const [mode, setMode] = createSignal<HtmlWidgetMode>(resolveDefaultMode(props, format()))
  const [allowNetwork, setAllowNetwork] = createSignal(props.allowNetwork === true)
  const [reloadKey, setReloadKey] = createSignal(0)
  const [copied, setCopied] = createSignal(false)
  let copyTimer: ReturnType<typeof setTimeout> | undefined

  onCleanup(() => {
    if (copyTimer) clearTimeout(copyTimer)
  })

  createEffect(() => {
    if (props.allowNetwork !== undefined) setAllowNetwork(props.allowNetwork)
  })

  const badgeLabel = createMemo(() => {
    if (format() === "svg") return "SVG"

    const lang = props.language?.trim().toLowerCase()

    if (lang === "pigu-widget" || lang === "html-preview") return "Widget"

    return "HTML"
  })

  const initialHeight = createMemo(() => props.initialHeight ?? (format() === "svg" ? 220 : 280))

  const handleCopy = async () => {
    const ok = await writeClipboard(props.code)

    if (!ok) return
    setCopied(true)

    if (copyTimer) clearTimeout(copyTimer)
    copyTimer = setTimeout(() => setCopied(false), 2000)
  }

  const openFullscreen = () => {
    dialog.show(() => (
      <Dialog size="x-large" fit class="html-widget-fullscreen-dialog">
        <DialogHeader>
          <DialogTitle>{props.title || (format() === "svg" ? tr("SVG 预览", "SVG Preview") : tr("HTML 交互预览", "HTML Preview"))}</DialogTitle>
        </DialogHeader>
        <DialogBody class="html-widget-fullscreen-body">
          <WidgetFrame
            code={props.code}
            format={format()}
            allowNetwork={allowNetwork()}
            initialHeight={initialHeight()}
            fullscreen
            reloadKey={reloadKey()}
            onSendPrompt={props.onSendPrompt}
          />
        </DialogBody>
      </Dialog>
    ))
  }

  return (
    <div
      data-component="html-widget"
      data-widget-format={format()}
      data-widget-mode={mode()}
    >
      <div data-slot="html-widget-header">
        <div data-slot="html-widget-meta">
          <span data-slot="html-widget-badge">{badgeLabel()}</span>
          <Show when={props.title}>
            {(title) => <span data-slot="html-widget-title">{title()}</span>}
          </Show>
          <Show when={props.description}>
            {(desc) => <span data-slot="html-widget-description">{desc()}</span>}
          </Show>
        </div>

        <div data-slot="html-widget-actions">
          <div data-slot="html-widget-mode-switch" role="tablist" aria-label={tr("显示模式", "Display mode")}>
            <button
              type="button"
              role="tab"
              aria-selected={mode() === "preview"}
              data-slot="html-widget-tab"
              data-active={mode() === "preview" ? "" : undefined}
              onClick={() => {
                setMode("preview")
                props.onSizeChange?.()
              }}
            >
              <Icon name="outline-eye" size="small" />
              <span>{tr("预览", "Preview")}</span>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode() === "code"}
              data-slot="html-widget-tab"
              data-active={mode() === "code" ? "" : undefined}
              onClick={() => {
                setMode("code")
                props.onSizeChange?.()
              }}
            >
              <Icon name="code-slash" size="small" />
              <span>{tr("源码", "Code")}</span>
            </button>
          </div>

          <Show when={mode() === "preview"}>
            <Tooltip
              placement="top"
              value={
                allowNetwork()
                  ? tr("已允许 HTTPS 外部资源（点击切回离线沙箱）", "HTTPS resources allowed (click for offline sandbox)")
                  : tr("离线沙箱模式（点击允许加载外部 HTTPS 资源）", "Offline sandbox (click to allow external HTTPS resources)")
              }
            >
              <IconButton
                type="button"
                size="normal"
                variant="ghost-muted"
                data-slot="html-widget-network-toggle"
                data-active={allowNetwork() ? "" : undefined}
                aria-label={allowNetwork() ? tr("禁用外部网络", "Disable network") : tr("允许外部 HTTPS", "Allow HTTPS")}
                icon={<Icon name={allowNetwork() ? "outline-globe" : "lock"} />}
                onClick={() => setAllowNetwork((v) => !v)}
              />
            </Tooltip>

            <Tooltip placement="top" value={tr("重新运行", "Reload")}>
              <IconButton
                type="button"
                size="normal"
                variant="ghost-muted"
                aria-label={tr("重新运行", "Reload")}
                icon={<Icon name="outline-rotate-clockwise" />}
                onClick={() => setReloadKey((k) => k + 1)}
              />
            </Tooltip>

            <Tooltip placement="top" value={tr("全屏预览", "Fullscreen")}>
              <IconButton
                type="button"
                size="normal"
                variant="ghost-muted"
                aria-label={tr("全屏预览", "Fullscreen")}
                icon={<Icon name="outline-expand" />}
                onClick={openFullscreen}
              />
            </Tooltip>
          </Show>

          <Tooltip placement="top" value={copied() ? tr("已复制", "Copied") : tr("复制源码", "Copy source")}>
            <IconButton
              type="button"
              size="normal"
              variant="ghost-muted"
              aria-label={copied() ? tr("已复制", "Copied") : tr("复制源码", "Copy source")}
              icon={<Icon name={copied() ? "check" : "outline-copy"} />}
              onClick={() => void handleCopy()}
            />
          </Tooltip>

          <Tooltip placement="top" value={format() === "svg" ? tr("导出 SVG", "Export SVG") : tr("导出 HTML", "Export HTML")}>
            <IconButton
              type="button"
              size="normal"
              variant="ghost-muted"
              aria-label={format() === "svg" ? tr("导出 SVG", "Export SVG") : tr("导出 HTML", "Export HTML")}
              icon={<Icon name="outline-square-arrow" />}
              onClick={() => downloadWidgetFile(props.code, format(), props.title)}
            />
          </Tooltip>
        </div>
      </div>

      <Show
        when={mode() === "preview"}
        fallback={
          <div data-slot="html-widget-code">
            <pre>
              <code>{props.code}</code>
            </pre>
          </div>
        }
      >
        <div data-slot="html-widget-stage">
          <WidgetFrame
            code={props.code}
            format={format()}
            allowNetwork={allowNetwork()}
            initialHeight={initialHeight()}
            reloadKey={reloadKey()}
            onSendPrompt={props.onSendPrompt}
            onSizeChange={props.onSizeChange}
          />
        </div>
      </Show>
    </div>
  )
}
