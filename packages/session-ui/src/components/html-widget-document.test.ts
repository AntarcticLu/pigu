import { describe, expect, test } from "bun:test"
import {
  buildSandboxedHtmlDocument,
  buildWidgetCsp,
  detectWidgetFormat,
  looksRenderableHtml,
  MAX_INLINE_WIDGET_HEIGHT,
  MIN_WIDGET_HEIGHT,
  parseWidgetBridgeMessage,
} from "./html-widget-document"

const darkTheme = {
  colorScheme: "dark" as const,
  vars: {
    "--pigu-bg": "#141414",
    "--pigu-text": "#ededef",
    "--pigu-accent": "#3b82f6",
  },
}

describe("html-widget-document", () => {
  test("detects renderable HTML vs tiny syntax snippets", () => {
    expect(looksRenderableHtml('<div class="box">hello</div>')).toBe(false)
    expect(looksRenderableHtml("<span>ok</span>")).toBe(false)
    expect(looksRenderableHtml("<button onclick=\"alert(1)\">Go</button>")).toBe(true)
    expect(looksRenderableHtml("<!DOCTYPE html><html><body>Hi</body></html>")).toBe(true)
    expect(looksRenderableHtml('<div style="color:red">styled</div>')).toBe(true)
    expect(looksRenderableHtml("<canvas id=\"c\"></canvas><script>1+1</script>")).toBe(true)
    expect(looksRenderableHtml("<div>\n  <h1>A</h1>\n  <p>B</p>\n</div>")).toBe(true)
  })

  test("detects SVG vs HTML format", () => {
    expect(detectWidgetFormat("<svg viewBox=\"0 0 10 10\"></svg>")).toBe("svg")
    expect(detectWidgetFormat("<?xml version=\"1.0\"?><svg></svg>")).toBe("svg")
    expect(detectWidgetFormat("<div>hi</div>", "svg")).toBe("svg")
    expect(detectWidgetFormat("<div>hi</div>", "html")).toBe("html")
  })

  test("builds strict CSP offline and https-only when allowNetwork is enabled", () => {
    const offline = buildWidgetCsp(false)
    expect(offline).toContain("default-src 'none'")
    expect(offline).toContain("connect-src 'none'")
    expect(offline).toContain("frame-src 'none'")
    expect(offline).not.toContain("https:")
    expect(offline).not.toContain("127.0.0.1")

    const online = buildWidgetCsp(true)
    expect(online).toContain("script-src 'unsafe-inline' https:")
    expect(online).toContain("connect-src https:")
    expect(online).toContain("frame-src 'none'")
    expect(online).not.toContain("http://")
    expect(online).not.toContain("127.0.0.1")
  })

  test("strips attacker CSP/base/refresh tags and injects authoritative head into full documents", () => {
    const malicious = [
      "<!DOCTYPE html>",
      "<html>",
      "<head>",
      '<meta http-equiv="Content-Security-Policy" content="default-src *">',
      '<meta http-equiv="refresh" content="0;url=https://evil.example">',
      '<base href="http://127.0.0.1:4096/">',
      "<title>Demo</title>",
      "</head>",
      "<body><p>Safe</p></body>",
      "</html>",
    ].join("\n")

    const doc = buildSandboxedHtmlDocument({
      code: malicious,
      format: "html",
      widgetId: "w</script><script>evil()</script>",
      allowNetwork: false,
      theme: darkTheme,
    })

    expect(doc).not.toContain("default-src *")
    expect(doc).not.toContain("evil.example")
    expect(doc).not.toContain('<base href=')
    expect(doc).toContain("connect-src 'none'")
    expect(doc).toContain("--pigu-bg: #141414;")
    expect(doc).not.toContain("w</script>")
    expect(doc).toContain("\\u003c/script>")
  })

  test("wraps SVG cleanly with responsive centering styles", () => {
    const doc = buildSandboxedHtmlDocument({
      code: '<svg viewBox="0 0 100 100"><circle cx="50" cy="50" r="40"/></svg>',
      format: "svg",
      widgetId: "svg-1",
      theme: darkTheme,
    })

    expect(doc).toContain("<!DOCTYPE html>")
    expect(doc).toContain("svg { max-width: 100%; height: auto; display: block; }")
    expect(doc).toContain('<circle cx="50" cy="50" r="40"/>')
  })

  test("validates and clamps widget postMessage bridge payloads", () => {
    expect(parseWidgetBridgeMessage(null, "w1")).toBeUndefined()
    expect(parseWidgetBridgeMessage({ source: "other", widgetId: "w1", type: "resize", height: 200 }, "w1")).toBeUndefined()
    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w2", type: "resize", height: 200 }, "w1")).toBeUndefined()

    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w1", type: "resize", height: 10 }, "w1")).toEqual({
      type: "resize",
      height: MIN_WIDGET_HEIGHT,
    })
    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w1", type: "resize", height: 9999 }, "w1")).toEqual({
      type: "resize",
      height: MAX_INLINE_WIDGET_HEIGHT,
    })

    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w1", type: "send-prompt", text: "  next step  " }, "w1")).toEqual({
      type: "send-prompt",
      text: "next step",
    })
    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w1", type: "send-prompt", text: "   " }, "w1")).toBeUndefined()

    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w1", type: "open-link", href: "https://example.com/a" }, "w1")).toEqual({
      type: "open-link",
      href: "https://example.com/a",
    })
    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w1", type: "open-link", href: "javascript:alert(1)" }, "w1")).toBeUndefined()
    expect(parseWidgetBridgeMessage({ source: "pigu-widget", widgetId: "w1", type: "open-link", href: "file:///etc/passwd" }, "w1")).toBeUndefined()
  })
})
