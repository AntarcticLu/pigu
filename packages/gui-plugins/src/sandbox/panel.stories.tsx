import { createSignal, type JSX } from "solid-js"
import { usePlugin, type MountedSession, type SessionScreen } from "@opencode/plugin/gui"
import { PluginContext } from "@opencode/plugin/gui/host"
import type { Sandbox } from "@opencode/schema/sandbox"
import SandboxPanelView from "./panel"

const TALL_HTML = `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Tall HTML Sandbox</title>
  <style>
    html, body { margin: 0; padding: 0; font-family: system-ui, sans-serif; background: #f8fafc; color: #0f172a; }
    .hero { height: 220px; padding: 24px; background: #e2e8f0; }
    .spacer { height: 1800px; padding: 24px; background: linear-gradient(180deg, #f8fafc 0%, #cbd5e1 100%); }
    .footer { height: 160px; padding: 24px; background: #0f172a; color: #f8fafc; }
  </style>
</head>
<body>
  <section class="hero"><h1>Top Banner</h1></section>
  <section class="spacer"><p>Scrollable middle content</p></section>
  <footer id="bottom-marker" class="footer">Bottom Reached</footer>
</body>
</html>`

const TALL_TSX = `export default function TallDashboard() {
  return (
    <div style={{ margin: 0, fontFamily: "system-ui, sans-serif" }}>
      <header style={{ height: 220, padding: 24, background: "#dbeafe" }}>
        <h1>React TSX Top</h1>
      </header>
      <main style={{ height: 1800, padding: 24, background: "#eff6ff" }}>
        <p>Interactive TSX body</p>
      </main>
      <footer id="tsx-bottom-marker" style={{ height: 160, padding: 24, background: "#1e3a8a", color: "#ffffff" }}>
        TSX Bottom Reached
      </footer>
    </div>
  )
}`

function SandboxHost(props: { item: Sandbox.Item; children?: JSX.Element }) {
  const base = usePlugin()
  const [current, setCurrent] = createSignal<Sandbox.Item | undefined>(props.item)
  const context = Object.create(base, {
    system: {
      value: {
        copy: async () => undefined,
        save: async () => undefined,
      },
    },
  })

  const session = { id: "ses_story", key: "local:ses_story", directory: "/workspace" } as unknown as MountedSession
  const screen = {
    composer: {
      attach: () => undefined,
      focus: () => undefined,
    },
  } as unknown as SessionScreen

  return (
    <PluginContext.Provider value={context}>
      <div id="review-panel" class="flex h-screen w-full flex-col overflow-hidden bg-background-stronger">
        <div
          data-component="tabs"
          data-variant="normal"
          data-orientation="horizontal"
          class="flex h-full min-h-0 flex-col"
        >
          <div class="flex h-10 shrink-0 items-center border-b border-border-weak-base px-3 text-12-medium text-text-strong">
            Sandbox Preview
          </div>
          <div class="contents">
            <div role="tabpanel" data-slot="tabs-content" class="h-full min-h-0 overflow-hidden">
              <SandboxPanelView
                session={session}
                screen={screen}
                item={current}
                onDelete={() => setCurrent(undefined)}
              />
            </div>
          </div>
        </div>
      </div>
    </PluginContext.Provider>
  )
}

export default {
  title: "Plugins/Sandbox",
  id: "plugins-sandbox",
  parameters: {
    layout: "fullscreen",
  },
}

export const HtmlTall = {
  render: () => (
    <SandboxHost
      item={{
        id: "sbx_html",
        sessionID: "ses_story",
        title: "Tall HTML Sandbox",
        language: "html",
        code: TALL_HTML,
        hash: "h_html",
        createdAt: 1,
        updatedAt: 1,
      }}
    />
  ),
}

export const TsxTall = {
  render: () => (
    <SandboxHost
      item={{
        id: "sbx_tsx",
        sessionID: "ses_story",
        title: "TallDashboard",
        language: "tsx",
        code: TALL_TSX,
        hash: "h_tsx",
        createdAt: 1,
        updatedAt: 1,
      }}
    />
  ),
}
