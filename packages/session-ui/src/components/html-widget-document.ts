export type HtmlWidgetFormat = "html" | "svg"

export type HtmlWidgetTheme = {
  readonly colorScheme: "light" | "dark"
  readonly vars: Readonly<Record<string, string>>
}

export type BuildSandboxedHtmlInput = {
  readonly code: string
  readonly format: HtmlWidgetFormat
  readonly widgetId: string
  readonly allowNetwork?: boolean
  readonly theme: HtmlWidgetTheme
}

export type WidgetBridgeMessage =
  | { readonly type: "resize"; readonly height: number }
  | { readonly type: "send-prompt"; readonly text: string }
  | { readonly type: "copy"; readonly text: string }
  | { readonly type: "open-link"; readonly href: string }

export const MIN_WIDGET_HEIGHT = 120
export const MAX_INLINE_WIDGET_HEIGHT = 680
const MAX_BRIDGE_PROMPT_CHARS = 4_000

const HTML_RENDERABLE_PATTERN =
  /<!doctype\s+html|<html[\s>]|<body[\s>]|<style[\s>]|<script[\s>]|<svg[\s>]|<canvas[\s>]|<button[\s>]|<input[\s>]|<select[\s>]|<form[\s>]|<table[\s>]|style\s*=/i

/**
 * Decides whether a plain `html` fenced block looks like a visual/interactive widget worth
 * previewing by default, versus a tiny syntax snippet that should start in code view.
 */
export function looksRenderableHtml(code: string) {
  const trimmed = code.trim()

  if (!trimmed || !trimmed.includes("<")) return false

  if (HTML_RENDERABLE_PATTERN.test(trimmed)) return true

  const nonEmptyLines = trimmed.split(/\r?\n/).filter((line) => line.trim().length > 0)

  return nonEmptyLines.length >= 4 && /<\/[a-z][a-z0-9-]*>/i.test(trimmed)
}

export function detectWidgetFormat(code: string, language?: string): HtmlWidgetFormat {
  if (language?.trim().toLowerCase() === "svg") return "svg"

  if (/^\s*(?:<\?xml[^>]*>\s*)?<svg[\s>]/i.test(code)) return "svg"

  return "html"
}

export function buildWidgetCsp(allowNetwork: boolean) {
  if (allowNetwork) {
    return [
      "default-src 'none'",
      "script-src 'unsafe-inline' https:",
      "style-src 'unsafe-inline' https:",
      "img-src data: blob: https:",
      "font-src data: https:",
      "connect-src https:",
      "frame-src 'none'",
      "object-src 'none'",
      "base-uri 'none'",
      "form-action 'none'",
    ].join("; ")
  }

  return [
    "default-src 'none'",
    "script-src 'unsafe-inline'",
    "style-src 'unsafe-inline'",
    "img-src data: blob:",
    "font-src data:",
    "connect-src 'none'",
    "frame-src 'none'",
    "object-src 'none'",
    "base-uri 'none'",
    "form-action 'none'",
  ].join("; ")
}

function stripUnsafeHeadTags(html: string) {
  return html
    .replace(/<meta\b[^>]*http-equiv\s*=\s*["']?\s*(?:content-security-policy|refresh)\b[^>]*>/gi, "")
    .replace(/<base\b[^>]*>/gi, "")
}

function escapeCssValue(value: string) {
  return value.replace(/[<>};]/g, "").trim()
}

function serializeThemeCss(theme: HtmlWidgetTheme, format: HtmlWidgetFormat) {
  const varLines = Object.entries(theme.vars)
    .filter(([key, value]) => /^--[a-z0-9-]+$/i.test(key) && value.trim().length > 0)
    .map(([key, value]) => `  ${key}: ${escapeCssValue(value)};`)
    .join("\n")

  const svgLayout =
    format === "svg"
      ? `body { display: flex; align-items: center; justify-content: center; padding: 16px; }\nsvg { max-width: 100%; height: auto; display: block; }\n`
      : `body { padding: 14px; }\n`

  return [
    `:root {`,
    `  color-scheme: ${theme.colorScheme};`,
    varLines,
    `}`,
    `*, *::before, *::after { box-sizing: border-box; }`,
    `html { height: auto; background: transparent; }`,
    `body { margin: 0; font-family: var(--pigu-font-sans, system-ui, -apple-system, sans-serif); font-size: 14px; line-height: 1.5; color: var(--pigu-text, inherit); background: transparent; overflow-x: auto; }`,
    `a { color: var(--pigu-accent, #3b82f6); }`,
    `button, input, select, textarea { font: inherit; color: inherit; }`,
    svgLayout,
  ].join("\n")
}

function serializeBridgeScript(widgetId: string) {
  const safeId = JSON.stringify(widgetId).replace(/</g, "\\u003c")

  return `(function () {
  var WIDGET_ID = ${safeId};
  var raf = 0;
  var lastHeight = 0;

  function measureHeight() {
    var body = document.body;
    var root = document.documentElement;
    if (!body || !root) return 120;
    var bodyRect = body.getBoundingClientRect();
    var h = Math.max(body.scrollHeight || 0, Math.ceil(bodyRect.height || 0));
    if (h <= 0) h = root.scrollHeight || 120;
    return Math.max(40, Math.ceil(h));
  }

  function postResize() {
    raf = 0;
    var next = measureHeight();
    if (Math.abs(next - lastHeight) < 2) return;
    lastHeight = next;
    window.parent.postMessage({ source: "pigu-widget", widgetId: WIDGET_ID, type: "resize", height: next }, "*");
  }

  function scheduleResize() {
    if (raf) return;
    raf = window.requestAnimationFrame(postResize);
  }

  window.pigu = Object.freeze({
    sendPrompt: function (text) {
      if (typeof text !== "string" || !text.trim()) return;
      window.parent.postMessage({ source: "pigu-widget", widgetId: WIDGET_ID, type: "send-prompt", text: text }, "*");
    },
    copy: function (text) {
      if (typeof text !== "string") return;
      window.parent.postMessage({ source: "pigu-widget", widgetId: WIDGET_ID, type: "copy", text: text }, "*");
    },
    resize: scheduleResize
  });

  window.addEventListener("message", function (event) {
    var data = event.data;
    if (!data || data.source !== "pigu-host" || data.widgetId !== WIDGET_ID) return;
    if (data.type === "theme") {
      var root = document.documentElement;
      if (data.colorScheme === "dark" || data.colorScheme === "light") {
        root.style.colorScheme = data.colorScheme;
      }
      if (data.vars && typeof data.vars === "object") {
        Object.keys(data.vars).forEach(function (key) {
          if (/^--[a-z0-9-]+$/i.test(key) && typeof data.vars[key] === "string") {
            root.style.setProperty(key, data.vars[key]);
          }
        });
      }
      scheduleResize();
    }
  });

  document.addEventListener("click", function (event) {
    var target = event.target;
    if (!(target instanceof Element)) return;
    var link = target.closest("a[href]");
    if (!link) return;
    var href = link.getAttribute("href") || "";
    if (/^https?:\\/\\//i.test(href)) {
      event.preventDefault();
      window.parent.postMessage({ source: "pigu-widget", widgetId: WIDGET_ID, type: "open-link", href: href }, "*");
    }
  });

  function observe() {
    scheduleResize();
    if (typeof ResizeObserver !== "undefined" && document.body) {
      var ro = new ResizeObserver(scheduleResize);
      ro.observe(document.body);
    }
    if (typeof MutationObserver !== "undefined" && document.body) {
      var mo = new MutationObserver(scheduleResize);
      mo.observe(document.body, { childList: true, subtree: true, attributes: true });
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", observe, { once: true });
  } else {
    observe();
  }
  window.addEventListener("load", scheduleResize);
})();`
}

/**
 * Builds a complete, isolated HTML document suitable for `<iframe sandbox="allow-scripts allow-forms" srcdoc=...>`.
 * Injects an authoritative CSP header, live Pigu theme CSS custom properties, and the restricted postMessage bridge.
 */
export function buildSandboxedHtmlDocument(input: BuildSandboxedHtmlInput): string {
  const csp = buildWidgetCsp(input.allowNetwork === true)
  const headInjection = [
    `<meta charset="utf-8">`,
    `<meta name="viewport" content="width=device-width, initial-scale=1">`,
    `<meta http-equiv="Content-Security-Policy" content="${csp}">`,
    `<style data-pigu-theme>\n${serializeThemeCss(input.theme, input.format)}\n</style>`,
    `<script data-pigu-bridge>\n${serializeBridgeScript(input.widgetId)}\n</script>`,
  ].join("\n")

  const cleaned = stripUnsafeHeadTags(input.code.trim())

  if (input.format === "svg") {
    return `<!DOCTYPE html>\n<html>\n<head>\n${headInjection}\n</head>\n<body>\n${cleaned}\n</body>\n</html>`
  }

  const headTag = /<head\b[^>]*>/i
  if (headTag.test(cleaned)) {
    return cleaned.replace(headTag, (match) => `${match}\n${headInjection}`)
  }

  const htmlTag = /<html\b[^>]*>/i
  if (htmlTag.test(cleaned)) {
    return cleaned.replace(htmlTag, (match) => `${match}\n<head>\n${headInjection}\n</head>`)
  }

  return `<!DOCTYPE html>\n<html>\n<head>\n${headInjection}\n</head>\n<body>\n${cleaned}\n</body>\n</html>`
}

/**
 * Validates and decodes an untrusted `postMessage` payload arriving from a sandboxed widget iframe.
 */
export function parseWidgetBridgeMessage(data: unknown, expectedWidgetId: string): WidgetBridgeMessage | undefined {
  if (!data || typeof data !== "object") return

  const record = data as Record<string, unknown>

  if (record.source !== "pigu-widget" || record.widgetId !== expectedWidgetId) return

  if (record.type === "resize" && typeof record.height === "number" && Number.isFinite(record.height)) {
    const height = Math.min(MAX_INLINE_WIDGET_HEIGHT, Math.max(MIN_WIDGET_HEIGHT, Math.ceil(record.height)))

    return { type: "resize", height }
  }

  if (record.type === "send-prompt" && typeof record.text === "string") {
    const text = record.text.trim().slice(0, MAX_BRIDGE_PROMPT_CHARS)

    return text ? { type: "send-prompt", text } : undefined
  }

  if (record.type === "copy" && typeof record.text === "string") {
    return { type: "copy", text: record.text }
  }

  if (record.type === "open-link" && typeof record.href === "string" && URL.canParse(record.href)) {
    const url = new URL(record.href)

    if (url.protocol === "https:" || url.protocol === "http:") {
      return { type: "open-link", href: url.toString() }
    }
  }

  return undefined
}

export function readDocumentWidgetTheme(): HtmlWidgetTheme {
  if (typeof document === "undefined" || typeof getComputedStyle === "undefined") {
    return { colorScheme: "dark", vars: {} }
  }

  const root = document.documentElement
  const computed = getComputedStyle(root)
  const rawScheme = computed.colorScheme || root.dataset.colorScheme || ""
  const colorScheme: "light" | "dark" = rawScheme.includes("light") && !rawScheme.includes("dark") ? "light" : "dark"

  const pick = (token: string, fallback: string) => computed.getPropertyValue(token).trim() || fallback

  return {
    colorScheme,
    vars: {
      "--pigu-bg": pick("--v2-background-bg-base", colorScheme === "dark" ? "#141414" : "#ffffff"),
      "--pigu-surface": pick("--v2-background-bg-layer-01", colorScheme === "dark" ? "#1b1b1d" : "#f7f7f8"),
      "--pigu-surface-2": pick("--v2-background-bg-layer-02", colorScheme === "dark" ? "#242428" : "#ededf0"),
      "--pigu-text": pick("--v2-text-text-base", colorScheme === "dark" ? "#ededef" : "#18181b"),
      "--pigu-muted": pick("--v2-text-text-muted", colorScheme === "dark" ? "#9b9ba3" : "#52525b"),
      "--pigu-border": pick("--v2-border-border-base", colorScheme === "dark" ? "#2f2f35" : "#e4e4e7"),
      "--pigu-accent": pick("--v2-text-text-accent", "#3b82f6"),
      "--pigu-font-sans": pick("--font-family-sans", "system-ui, -apple-system, sans-serif"),
      "--pigu-font-mono": pick("--font-family-mono", "ui-monospace, SFMono-Regular, monospace"),
    },
  }
}
