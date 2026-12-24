---
name: p3-plugin-dev
description: Official guide for building, bundling, and packaging Pigu Plugin Protocol (P3) desktop GUI plugins (@pigu/plugin/gui) with full-screen Workspaces, InlineCards, native OS capabilities, companion AI context bridging, and optional bundled skills. Use whenever the user asks to create, develop, debug, or package a Pigu P3 plugin.
---

# Pigu Plugin Protocol (P3) Development Guide

P3 is Pigu Desktop's standalone desktop application plugin protocol. A P3 plugin runs inside Pigu Desktop with a full-screen `Workspace`, optional custom sidebar, chat `InlineCard` renderers, bidirectional AI companion context (`ctx.workspace`), and cross-platform native desktop APIs (`ctx.desktop`).

## 1. Plugin Package Layout (Folder or `.zip` / `.p3`)

A distributable P3 plugin package contains at minimum `plugin.json` and a single-file CommonJS bundle `gui.js`. Optionally, include a `skills/` directory to bundle companion AI `SKILL.md` files that Pigu discovers automatically upon install:

```text
my-plugin/
├── plugin.json             # Required manifest
├── gui.js                  # Required single-file CJS bundle (<= 16 MiB)
└── skills/                 # Optional AI skills bundled with the plugin
    └── my-helper/
        └── SKILL.md
```

Users can install the plugin by dragging either the folder or a `.zip` / `.p3` archive (flat or with a single top-level folder) directly into **Settings -> Extensions -> Plugins**, or by copying it to `~/.config/pigu/plugins/<id>/`.

## 2. Manifest (`plugin.json`)

```json
{
  "id": "acme.notes",
  "name": "Acme Notes",
  "version": "1.0.0",
  "description": "Standalone notes workspace with AI companion context",
  "author": "Acme",
  "entry": "gui.js",
  "options": {
    "apiBase": "https://example.com/api"
  }
}
```

Rules:
- `id`: lowercase letters, digits, `.`, `-`, `_` (do not collide with built-in IDs such as `pigu`, `opencode`, `terminal`, `file`, `review`, `browser`, `vscode`, `ssh`, `wsl`, `subagent`, `swarm`).
- `entry`: relative path to the compiled CJS bundle (defaults to `"gui.js"`).
- Optional fields: `os` (`["macos", "windows", "linux"]`), `manifestUrl`, `bundleUrl`, `sha256`.

## 3. Host Shared Modules & Vite Build Config

P3 plugins share the host's SolidJS & Effect runtime instances. Always externalize the host shared modules and inline all third-party plugin dependencies into a single `gui.js` CJS file:

```ts
// vite.config.ts
import { defineConfig } from "vite"
import solid from "vite-plugin-solid"

const HOST_SHARED_MODULES = new Set([
  "effect",
  "solid-js",
  "solid-js/web",
  "solid-js/store",
  "@pigu/plugin/gui",
  "@pigu/plugin/gui/main",
  "@opencode/plugin/gui",
  "@opencode/plugin/gui/main",
])

export default defineConfig({
  plugins: [
    solid(),
    {
      name: "pigu-plugin-externals",
      enforce: "pre",
      resolveId(source) {
        if (HOST_SHARED_MODULES.has(source)) return { id: source, external: true }
      },
    },
  ],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    minify: "esbuild",
    target: "es2022",
    lib: {
      entry: "src/gui.tsx",
      formats: ["cjs"],
      fileName: () => "gui.js",
    },
    rollupOptions: {
      output: {
        exports: "named",
        inlineDynamicImports: true,
      },
    },
  },
})
```

## 4. Core Extension Slots (`@pigu/plugin/gui`)

```tsx
import { createSignal } from "solid-js"
import { Command, InlineCard, Plugin, Style, Workspace } from "@pigu/plugin/gui"

const CSS = `
.my-root { display: flex; flex-direction: column; height: 100%; padding: 24px; color: var(--v2-text-text-base); }
`

export default Plugin.define({
  setup(ctx) {
    const [tabLabel, setTabLabel] = createSignal("Acme Notes")
    const [doc, setDoc] = createSignal("# Hello P3")

    ctx.add(Style, CSS)

    // 1. Full-screen Workspace mounted at /workspace/<plugin-id>/*
    ctx.add(Workspace, {
      id: "main",
      // Supports static string OR reactive getter () => string (and ctx.workspace.setTitle)
      title: () => tabLabel(),
      icon: "workspace",
      description: "Notes workspace with companion AI",
      order: 10,
      showTitle: false,
      floatingAiBar: false,
      renderSidebar: (props) => (
        <div style={{ padding: "8px", display: "flex", "flex-direction": "column", gap: "4px" }}>
          <button type="button" onClick={() => props.navigate("inbox")}>Inbox</button>
          <button type="button" onClick={() => props.navigate("settings")}>Settings</button>
        </div>
      ),
      renderMain: (props) => (
        <div class="my-root">
          <h2>{props.subpath || "inbox"}</h2>
          <textarea
            value={doc()}
            onInput={(e) => {
              const next = e.currentTarget.value
              setDoc(next)
              // Push live context chips to the Companion AI pane
              ctx.workspace.setContext({
                id: "active-note",
                label: "Current Note",
                kind: "document",
                subpath: props.subpath || "inbox",
                promptContext: next,
              })
            }}
          />
          <button
            type="button"
            onClick={() => void ctx.workspace.sendToChat("Summarize the current note", { openCompanion: true })}
          >
            Ask AI Companion
          </button>
        </div>
      ),
    })

    // 2. Interactive InlineCard inside AI chat messages for ```acme-note blocks
    ctx.add(InlineCard, {
      id: "note-card",
      kinds: ["acme-note"],
      render: (props) => (
        <div style={{ padding: "12px", border: "1px solid var(--v2-border-border-base)", "border-radius": "10px" }}>
          <div>{props.raw}</div>
          <button type="button" onClick={() => ctx.workspace.open("acme.notes", "inbox")}>
            Open in Acme Notes
          </button>
        </div>
      ),
    })

    // 3. Command Palette action
    ctx.add(Command, {
      id: "open",
      title: "Open Acme Notes",
      run: () => ctx.workspace.open("acme.notes", "inbox"),
    })

    return () => {
      // Clean up timers, listeners, or streams on plugin unload/reload
    }
  },
})
```

## 5. Available Host APIs (`ctx`)

- **Workspace & AI Bridge (`ctx.workspace`)**:
  - `open(id, subpath?)` / `openChat()`
  - `setContext(items | null)` / `removeContext(id)` — attaches live structured context chips to the Companion AI chat
  - `sendToChat(prompt, { openCompanion?: boolean, newSession?: boolean })`
  - `toggleCompanion(open?)` / `companionOpen()`
  - `setBadge(number | string | null)` — updates sidebar unread badge & OS Dock/Taskbar count
  - `setTitle(string | null, workspaceId?)` — dynamically updates the sidebar workspace label
- **Headless Cross-Plugin Auth (`ctx.actor` & `AuthProvider`)**:
  - Register `AuthProvider` for silent cross-plugin SSO/token sharing (`ctx.actor.getToken(providerId)`); keep login/account UI inside your plugin's own Settings or dedicated sidebar tab.
- **Native Desktop Capabilities (`ctx.desktop`)**:
  - `secrets`: OS Keychain (macOS) / DPAPI (Windows) / Secret Service (Linux) encrypted token storage (`get`, `set`, `delete`)
  - `auth.startOAuthLoopback({ timeoutMs })`: local PKCE loopback OAuth receiver
  - `capture`: native screen & window listing + live WebSocket/MediaStream capture
  - `overlay`: transparent click-through always-on-top desktop annotation windows
  - `media`: secure-origin child WebView media surfaces (`http://127.0.0.1`)
  - `recording`: local sandboxed media recording bundles (`startSession`, `listBundles`)
  - `badge`: OS Dock / Taskbar badge count
  - `reveal(path)`: reveal local file/folder in Finder / Explorer
- **Utilities**: `ctx.toast.show(...)`, `ctx.system.copy(text)`, `ctx.system.openExternal(url)`, `ctx.options` (from `plugin.json`).

## 6. Styling & Narrow Window Guidelines

- Use Pigu CSS theme tokens (`var(--v2-background-bg-base)`, `var(--v2-background-bg-layer-01)`, `var(--v2-text-text-base)`, `var(--v2-text-text-muted)`, `var(--v2-border-border-muted)`) so your plugin adapts automatically to Light and Dark modes.
- Keep layouts responsive down to `420px` width so your plugin works smoothly in Pigu's narrow phone layout.
- Prefix all custom CSS classes with a unique namespace (e.g. `.acme-`).

## 7. Packaging for Distribution

After `vite build`:

```bash
mkdir -p release && cp plugin.json dist/gui.js release/
# Optional: cp -r skills release/
cd release && zip -r ../acme-notes.zip .
```

The user can drag `acme-notes.zip` (or the `release/` folder) directly onto Pigu Desktop **Settings -> Extensions -> Plugins** to install and hot-load immediately.
