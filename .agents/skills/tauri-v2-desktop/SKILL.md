---
name: tauri-v2-desktop
description: >-
  Architecture, security, IPC, sidecar, and cross-platform WebView guidelines
  for prototyping or migrating Pigu's desktop shell (packages/desktop) from
  Electron to Rust + Tauri v2 while reusing the SolidJS frontend.
  Use when scaffolding Tauri v2, mapping Electron IPC/main plugins, testing
  embedded VS Code/Sandbox in WKWebView/WebView2, or packaging Tauri builds.
---

# Tauri v2 Desktop Shell Migration (Pigu)

Always read `.agents/skills/rust-engineering/SKILL.md` alongside this skill when writing Rust code for the Tauri shell.

## Core Architecture Principle

Keep the Tauri Rust shell **thin**:
- **Owns**: OS windows, menus, tray, deep links, native file dialogs, credential-protected proxy/injection to the `pigu` server sidecar, updater, and window popout lifecycle.
- **Does NOT own**: AI provider logic, session core, SubAgent/Team orchestration, or SSH agent logic (all stay in the backend server).
- **Frontend reuse**: Reuse `packages/app` and renderer portions of `packages/gui-plugins` directly via Vite output.

## Tauri v2 Rules (Avoid v1 Habits)

- Use **Tauri v2** APIs only:
  - Frontend imports: `@tauri-apps/api/core` (`invoke`), `@tauri-apps/api/event`, `@tauri-apps/api/window`, `@tauri-apps/api/webviewWindow`.
  - Official plugins: `tauri-plugin-shell`, `tauri-plugin-dialog`, `tauri-plugin-fs`, `tauri-plugin-opener`, `tauri-plugin-updater`, `tauri-plugin-single-instance`, `tauri-plugin-deep-link`, `tauri-plugin-window-state`.
- **Capabilities ACL**: Configure permissions explicitly under `src-tauri/capabilities/*.json`. Never attempt Tauri v1 `allowlist` blocks in `tauri.conf.json`.
- **Keep credentials out of renderer**: Mirror `packages/desktop/src/shared/ipc-contract.ts` — the sidecar password must never cross into the webview renderer; inject auth headers or mediate privileged requests from Rust or a local authenticated proxy.

## Pigu Electron Surface Inventory

When replacing `packages/desktop`, map these exact boundaries:

1. **Typed IPC contract**: `packages/desktop/src/shared/ipc-contract.ts` and `packages/desktop/src/shared/ipc-rpc/*.ts` → typed `#[tauri::command]` handlers + `AppHandle::emit` events, keeping request/response JSON shapes identical so `packages/app` needs minimal adapter code.
2. **Sidecar lifecycle**: Replace `packages/desktop/src/main/service/` with a Rust-managed child process for the `pigu` server (`pigu serve`), with deterministic startup readiness probing, password injection, and guaranteed termination on `RunEvent::ExitRequested` / `RunEvent::Exit` (and OS job object / `PR_SET_PDEATHSIG` cleanup so crashes do not orphan the server).
3. **Electron-coupled GUI plugins (14 files in `packages/gui-plugins/src`)**:
   - `vscode/main.ts` (1,509 LOC): local & SSH `code-server` lifecycle, bridge hub, and popout `WebviewWindow` management — **highest risk; validate in PoC first**.
   - `browser/` (7 files): embedded browser pane / CDP / profiling — evaluate native child webview vs optional external browser.
   - `updater/` (2 files): replace `electron-updater` with `tauri-plugin-updater` + GitHub Releases manifest.
   - `debug/` (3 files) & `pairing/main.ts` (1 file): port lightweight memory/debug hooks and pairing handlers.
   - `ssh/main.ts` & `wsl/main.ts` (Node main-process helpers without direct Electron UI imports): move to backend server HTTP endpoints or Rust Tauri commands.

## Mandatory PoC Go/No-Go Checklist

Before committing to a full desktop migration, build an isolated prototype and verify **all 5 gates** on macOS (WKWebView) and Windows (WebView2):

1. **Embedded local & SSH VS Code**: `code-server` loads inside the right panel, clipboard copy/paste works, keybindings (`Cmd/Ctrl+S`, `Cmd/Ctrl+P`, `` Ctrl+` ``) are not swallowed by the host window, and popout (`WebviewWindow`) + dock-back work cleanly.
2. **Interactive HTML Sandbox**: Preview renders cleanly under strict CSP / isolated origin without leaking Tauri IPC globals (`__TAURI_INTERNALS__`) into untrusted preview frames.
3. **Real size & memory delta**: Measure packaged `.dmg`/`.exe` size and idle + active RAM compared directly against current Electron Pigu (`v1.1.0`).
4. **Sidecar reliability**: Cold start, restart, and forced-kill leave zero orphaned `pigu` or `code-server` processes.
5. **Updater & signing**: Signed macOS and Windows builds complete cleanly in CI and pass self-update verification.

If gate #1 (VS Code) or #2 (Sandbox) hits an unfixable OS WebView limitation on either macOS or Windows, stop and re-evaluate before migrating further.
