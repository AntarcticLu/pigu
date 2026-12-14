import { spawn, type ChildProcess } from "node:child_process"
import { randomUUID } from "node:crypto"
import fs from "node:fs"
import http from "node:http"
import { connect, type Socket } from "node:net"
import os from "node:os"
import path from "node:path"
import { BrowserWindow, shell, WebContentsView } from "electron"
import { Option, Schema } from "effect"
import type { Embed, Plugin } from "@opencode/plugin/gui/main"
import { SshRuntime } from "../ssh/contract"
import {
  ensureBridgeExtension,
  writeBridgeConfig,
  type OpenFileBridgeCommand,
} from "./bridge"
import { createBridgeHub, normalizeBridgeScope } from "./bridge-hub"
import { VsCodePane, type VsCodeAction, type VsCodePaneEvent } from "./ipc"
import { resolveRemoteDirectory, startRemoteVsCodeServer, type RemoteVsCodeServer } from "./remote-ssh"

type ProxyServer = {
  readonly server: http.Server
  readonly origin: string
  readonly port: number
  readonly closeAll: () => void
  upstream?: { readonly host: string; readonly port: number }
}

type ProxyState = {
  promise?: Promise<ProxyServer>
  current?: ProxyServer
}

type ServeWebProcess = {
  readonly child: ChildProcess
  readonly origin: string
  readonly token: string
}

type ServerState = {
  promise?: Promise<ServeWebProcess>
  current?: ServeWebProcess
}

type ThemeState = {
  current?: "dark" | "light"
}

type BindingEntry = {
  readonly windowID: number
  readonly window: BrowserWindow
  readonly binding: string
  readonly view: WebContentsView
  embed: Embed
  popoutWindow?: BrowserWindow
  directory: string
  serverID?: string
  serverName?: string
  loadedState: "idle" | "loading" | "ready" | "failed"
  loadedOrigin?: string
  openSeq: number
  sidebarCollapsedOnce: boolean
  docking: boolean
  disposed: boolean
}

type RemoteServerSlot = {
  promise?: Promise<RemoteVsCodeServer>
  current?: RemoteVsCodeServer
}

const MAC_BINARY_CANDIDATES = [
  "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code",
  path.join(os.homedir(), "Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"),
  "/usr/local/bin/code",
  "/opt/homebrew/bin/code",
]

const LINUX_BINARY_CANDIDATES = ["/usr/bin/code", "/usr/share/code/bin/code", "/snap/bin/code"]

const PREFERRED_SERVE_WEB_PORT = 48731

const MINIMAL_EDITOR_CSS = `
  html, body {
    overflow: hidden !important;
  }
  .part.activitybar {
    display: none !important;
  }
  .split-view-view:has(> .part.titlebar) {
    display: none !important;
  }
  .split-view-view:has(> .part.titlebar) + .split-view-view {
    top: 0 !important;
    height: calc(100% - 22px) !important;
  }
  .split-view-view:has(> .part.titlebar) + .split-view-view .monaco-grid-view,
  .split-view-view:has(> .part.titlebar) + .split-view-view .monaco-split-view2,
  .split-view-view:has(> .part.titlebar) + .split-view-view .part.editor,
  .split-view-view:has(> .part.titlebar) + .split-view-view .part.editor > .content {
    height: 100% !important;
  }
  #status\\.workbench\\.keyboardLayout,
  #status\\.notifications,
  .notifications-toasts {
    display: none !important;
  }
`

const SettingsObject = Schema.Record(Schema.String, Schema.Json)

const SettingsFile = Schema.fromJsonString(SettingsObject)

const decodeSettingsFile = Schema.decodeUnknownOption(SettingsFile)

const decodeSettingsObject = Schema.decodeUnknownOption(SettingsObject)

const BoundAddress = Schema.Struct({ port: Schema.Number })

const decodeBoundAddress = Schema.decodeUnknownOption(BoundAddress)

const DockedLayout = Schema.Struct({
  sidebarOpen: Schema.Boolean,
  panelOpen: Schema.Boolean,
})

const decodeDockedLayout = Schema.decodeUnknownOption(DockedLayout)

function findBinaryOnPath(name: string): string | undefined {
  const pathEnv = process.env.PATH ?? ""
  const entries = pathEnv.split(path.delimiter).filter(Boolean)

  for (const dir of entries) {
    const full = path.join(dir, name)

    if (fs.existsSync(full)) return full
  }

  return undefined
}

function findVsCodeBinary(): string | undefined {
  if (process.platform === "darwin") {
    for (const candidate of MAC_BINARY_CANDIDATES) {
      if (fs.existsSync(candidate)) return candidate
    }

    return findBinaryOnPath("code")
  }

  if (process.platform === "win32") {
    const localAppData = process.env.LOCALAPPDATA ?? ""
    const programFiles = process.env.ProgramFiles ?? "C:\\Program Files"

    const candidates = [
      localAppData ? path.join(localAppData, "Programs", "Microsoft VS Code", "bin", "code-tunnel.exe") : "",
      path.join(programFiles, "Microsoft VS Code", "bin", "code-tunnel.exe"),
      localAppData ? path.join(localAppData, "Programs", "Microsoft VS Code", "bin", "code.cmd") : "",
      path.join(programFiles, "Microsoft VS Code", "bin", "code.cmd"),
    ].filter(Boolean)

    for (const candidate of candidates) {
      if (fs.existsSync(candidate)) return candidate
    }

    return findBinaryOnPath("code-tunnel.exe") ?? findBinaryOnPath("code.cmd")
  }

  for (const candidate of LINUX_BINARY_CANDIDATES) {
    if (fs.existsSync(candidate)) return candidate
  }

  return findBinaryOnPath("code")
}

function serverDataDir(): string {
  return path.join(os.homedir(), ".pigu", "vscode-web-server")
}

function readExistingJsonSafe(filePath: string): Record<string, Schema.Json> {
  if (!fs.existsSync(filePath)) return {}
  const raw = Option.getOrUndefined(Option.liftThrowable(() => fs.readFileSync(filePath, "utf8"))())

  if (!raw?.trim()) return {}
  const decoded = decodeSettingsFile(raw)

  return Option.isSome(decoded) ? decoded.value : {}
}

function buildMinimalSettingsObject(theme: "dark" | "light" | undefined) {
  const base = {
    "workbench.activityBar.location": "hidden",
    "workbench.sideBar.location": "right",
    "workbench.layoutControl.enabled": false,
    "window.commandCenter": false,
    "window.menuBarVisibility": "hidden",
    "workbench.startupEditor": "none",
    "workbench.secondarySideBar.defaultVisibility": "hidden",
    "editor.minimap.enabled": false,
    "security.workspace.trust.enabled": false,
    "window.confirmBeforeClose": "never",
    "chat.disableAIFeatures": true,
    "telemetry.telemetryLevel": "off",
  }

  return theme
    ? { ...base, "workbench.colorTheme": theme === "light" ? "Default Light Modern" : "Default Dark Modern" }
    : base
}

function writeSettingsFile(settingsPath: string, theme: "dark" | "light" | undefined): void {
  fs.mkdirSync(path.dirname(settingsPath), { recursive: true })
  const next = { ...readExistingJsonSafe(settingsPath), ...buildMinimalSettingsObject(theme) }
  fs.writeFileSync(settingsPath, `${JSON.stringify(next, null, 2)}\n`, "utf8")
}

function writeMinimalEditorSettings(dataDir: string, theme: "dark" | "light" | undefined): void {
  writeSettingsFile(path.join(dataDir, "data", "Machine", "settings.json"), theme)
  writeSettingsFile(path.join(dataDir, "data", "User", "settings.json"), theme)
}

class VsCodeNotFoundError extends Error {
  constructor() {
    super("Visual Studio Code CLI not found")
  }
}

function formatError(error: Error | string): string {
  return error instanceof Error ? error.message : String(error)
}

function killProcessTree(child: ChildProcess): void {
  const pid = child.pid

  if (!pid) return

  if (process.platform === "win32") {
    spawn("taskkill", ["/pid", String(pid), "/T", "/F"], { stdio: "ignore", windowsHide: true })

    return
  }

  try {
    process.kill(-pid, "SIGTERM")
  } catch {
    try {
      child.kill("SIGTERM")
    } catch {
      // Process already exited.
    }
  }
}

function decodeHtmlAttr(raw: string): string {
  return raw
    .replaceAll("&quot;", '"')
    .replaceAll("&#34;", '"')
    .replaceAll("&apos;", "'")
    .replaceAll("&#39;", "'")
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&amp;", "&")
}

function encodeHtmlAttr(raw: string): string {
  return raw
    .replaceAll("&", "&amp;")
    .replaceAll('"', "&quot;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
}

function patchWorkbenchHtml(html: string, theme: "dark" | "light" | undefined): string {
  const regex = /(<meta\s+id="vscode-workbench-web-configuration"\s+data-settings=")([^"]*)(")/i
  const match = regex.exec(html)

  if (!match) return html
  const decoded = decodeSettingsFile(decodeHtmlAttr(match[2] ?? ""))

  if (Option.isNone(decoded)) return html

  const baseConfig = decoded.value
  const decodedDefaults = decodeSettingsObject(baseConfig.configurationDefaults)
  const existingDefaults = Option.isSome(decodedDefaults) ? decodedDefaults.value : {}

  const baseDefaults = {
    ...existingDefaults,
    "workbench.activityBar.location": "hidden",
    "workbench.sideBar.location": "right",
    "workbench.layoutControl.enabled": false,
    "window.commandCenter": false,
    "window.menuBarVisibility": "hidden",
    "workbench.startupEditor": "none",
    "workbench.secondarySideBar.defaultVisibility": "hidden",
    "editor.minimap.enabled": false,
    "security.workspace.trust.enabled": false,
    "window.confirmBeforeClose": "never",
    "chat.disableAIFeatures": true,
    "telemetry.telemetryLevel": "off",
  }

  const mergedDefaults = theme
    ? { ...baseDefaults, "workbench.colorTheme": theme === "light" ? "Default Light Modern" : "Default Dark Modern" }
    : baseDefaults

  const patchedConfig = {
    ...baseConfig,
    enableWorkspaceTrust: false,
    configurationDefaults: mergedDefaults,
  }

  return html.replace(regex, `$1${encodeHtmlAttr(JSON.stringify(patchedConfig))}$3`)
}

function encodeUriPath(posixPath: string): string {
  const normalized = posixPath.startsWith("/") ? posixPath : `/${posixPath}`

  return normalized
    .split("/")
    .map((segment) => encodeURIComponent(segment))
    .join("/")
}

function normalizeServerID(serverID: string | undefined): string | undefined {
  const trimmed = serverID?.trim()

  if (!trimmed || trimmed === "local") return undefined

  return trimmed
}

function resolveWorkspaceFile(directory: string, file: string, serverID?: string): string {
  if (serverID) {
    const cleanFile = file.replaceAll("\\", "/")

    return path.posix.isAbsolute(cleanFile) ? cleanFile : path.posix.join(directory.replaceAll("\\", "/"), cleanFile)
  }

  return path.isAbsolute(file) ? file : path.join(directory, file)
}

function buildWorkspaceUrl(input: {
  readonly origin: string
  readonly token: string
  readonly directory: string
  readonly serverID?: string
  readonly file?: string
}): string {
  const url = new URL(input.origin)
  url.searchParams.set("tkn", input.token)
  url.searchParams.set("folder", input.directory)

  if (input.file) {
    const abs = resolveWorkspaceFile(input.directory, input.file, input.serverID)
    const posixPath = abs.replaceAll("\\", "/")
    url.searchParams.set("payload", JSON.stringify([["openFile", `vscode-remote://${url.host}${encodeUriPath(posixPath)}`]]))
  }

  return url.toString()
}

function sendChord(
  contents: Electron.WebContents,
  keyCode: string,
  modifiers: Array<"meta" | "control" | "shift" | "alt">,
): void {
  if (contents.isDestroyed()) return
  contents.focus()

  setTimeout(() => {
    if (contents.isDestroyed()) return
    contents.sendInputEvent({ type: "keyDown", keyCode, modifiers })
    contents.sendInputEvent({ type: "keyUp", keyCode, modifiers })
  }, 30)
}

const setup: Plugin.MainSetup = (ctx) => {
  const bindings = new Map<string, BindingEntry>()
  const proxyState: ProxyState = {}
  const serverState: ServerState = {}
  const remoteServers = new Map<string, RemoteServerSlot>()
  const configuredSessions = new WeakSet<Electron.Session>()
  const themeState: ThemeState = {}
  const localBridgeToken = randomUUID().replaceAll("-", "")
  const localWebToken = randomUUID().replaceAll("-", "")
  let pluginDisposed = false

  const bindingKey = (windowID: number, binding: string) => `${windowID}\u0000${binding}`

  const emitToBinding = (windowID: number, binding: string, event: VsCodePaneEvent) => {
    provider.emit("event", { binding, event }, windowID)
  }

  const emitToMatchingServer = (serverID: string | undefined, event: VsCodePaneEvent) => {
    for (const entry of bindings.values()) {
      if (!entry.disposed && entry.serverID === serverID) {
        emitToBinding(entry.windowID, entry.binding, event)
      }
    }
  }

  const requestActivateInRenderer = (directory: string, serverID?: string) => {
    const normalizedServer = normalizeServerID(serverID)
    const targetScope = normalizeBridgeScope(directory, normalizedServer)

    const event: VsCodePaneEvent = normalizedServer
      ? { type: "activate", directory, serverID: normalizedServer }
      : { type: "activate", directory }

    const matchingBinding = Array.from(bindings.values()).find(
      (entry) => !entry.disposed && normalizeBridgeScope(entry.directory, entry.serverID) === targetScope,
    )

    if (matchingBinding) {
      provider.emit("event", { binding: "*", event }, matchingBinding.windowID)

      return
    }

    const focused = BrowserWindow.getFocusedWindow()

    if (focused && !focused.isDestroyed() && ctx.windows.get(focused.id)) {
      provider.emit("event", { binding: "*", event }, focused.id)

      return
    }

    const fallbackWin = ctx.windows.list().find((win) => !win.isDestroyed())

    if (fallbackWin) {
      provider.emit("event", { binding: "*", event }, fallbackWin.id)
    }
  }

  const hasOtherActiveBinding = (directory: string, serverID?: string, excludeKey?: string): boolean => {
    const target = normalizeBridgeScope(directory, serverID)

    return Array.from(bindings.entries()).some(
      ([entryKey, entry]) =>
        entryKey !== excludeKey && !entry.disposed && normalizeBridgeScope(entry.directory, entry.serverID) === target,
    )
  }

  const bridgeHub = createBridgeHub({
    token: localBridgeToken,
    onActivate: requestActivateInRenderer,
    isFolderOpen: (scopeKey) =>
      Array.from(bindings.values()).some(
        (entry) =>
          !entry.disposed &&
          entry.loadedState !== "failed" &&
          normalizeBridgeScope(entry.directory, entry.serverID) === scopeKey,
      ),
  })

  const ensureProxy = (): Promise<ProxyServer> => {
    if (proxyState.current) return Promise.resolve(proxyState.current)

    if (proxyState.promise) return proxyState.promise

    const starting = new Promise<ProxyServer>((resolve, reject) => {
      const activeSockets = new Set<Socket>()
      let boundPort = PREFERRED_SERVE_WEB_PORT

      const proxyRecord: ProxyServer = {
        server: http.createServer((req, res) => {
          if (bridgeHub.handleHttp(req, res)) return

          const upstream = proxyRecord.upstream

          if (!upstream) {
            res.writeHead(503)
            res.end("VS Code serve-web is not running")

            return
          }

          const reqUrlStr = req.url ?? "/"
          const isRootHtml = req.method === "GET" && (reqUrlStr === "/" || reqUrlStr.startsWith("/?"))

          const forwardHeaders: http.OutgoingHttpHeaders = {
            ...req.headers,
            host: req.headers.host ?? `127.0.0.1:${boundPort}`,
          }

          if (isRootHtml) {
            forwardHeaders["accept-encoding"] = "identity"
          }

          const upstreamReq = http.request(
            {
              hostname: upstream.host,
              port: upstream.port,
              path: reqUrlStr,
              method: req.method,
              headers: forwardHeaders,
            },
            (upstreamRes) => {
              const contentType = String(upstreamRes.headers["content-type"] ?? "")

              upstreamRes.on("error", () => {
                if (!res.headersSent) res.writeHead(502)
                res.end()
              })

              if (!isRootHtml || upstreamRes.statusCode !== 200 || !contentType.includes("text/html")) {
                res.writeHead(upstreamRes.statusCode ?? 502, upstreamRes.headers)
                upstreamRes.pipe(res)

                return
              }

              const chunks: Buffer[] = []
              upstreamRes.on("data", (chunk: Buffer) => chunks.push(chunk))
              upstreamRes.on("end", () => {
                if (res.writableEnded) return
                const html = Buffer.concat(chunks).toString("utf8")
                const patched = patchWorkbenchHtml(html, themeState.current)
                const headers = { ...upstreamRes.headers }
                delete headers["content-length"]
                delete headers["content-encoding"]
                res.writeHead(200, headers)
                res.end(patched)
              })
            },
          )

          upstreamReq.on("error", () => {
            if (!res.headersSent) res.writeHead(502)
            res.end()
          })
          res.on("close", () => {
            if (!res.writableEnded) upstreamReq.destroy()
          })
          req.pipe(upstreamReq)
        }),
        origin: "",
        port: 0,
        closeAll: () => {
          for (const sock of activeSockets) {
            if (!sock.destroyed) sock.destroy()
          }

          activeSockets.clear()
          proxyRecord.server.closeAllConnections()
          proxyRecord.server.close()
        },
      }

      proxyRecord.server.on("upgrade", (req, socket, head) => {
        const upstream = proxyRecord.upstream

        if (!upstream) {
          socket.destroy()

          return
        }

        const clientSocket = socket as Socket
        activeSockets.add(clientSocket)

        const upstreamSocket = connect(upstream.port, upstream.host, () => {
          if (clientSocket.destroyed) {
            upstreamSocket.destroy()

            return
          }

          const headerLines = [
            `${req.method ?? "GET"} ${req.url ?? "/"} HTTP/1.1`,
            ...Object.entries(req.headers).flatMap(([key, value]) => {
              if (value === undefined) return []

              return Array.isArray(value) ? value.map((v) => `${key}: ${v}`) : [`${key}: ${value}`]
            }),
            "",
            "",
          ].join("\r\n")

          upstreamSocket.write(headerLines)

          if (head.length > 0) upstreamSocket.write(head)
          upstreamSocket.pipe(clientSocket)
          clientSocket.pipe(upstreamSocket)
        })

        activeSockets.add(upstreamSocket)

        const cleanupPair = () => {
          activeSockets.delete(clientSocket)
          activeSockets.delete(upstreamSocket)
          if (!clientSocket.destroyed) clientSocket.destroy()
          if (!upstreamSocket.destroyed) upstreamSocket.destroy()
        }

        upstreamSocket.on("error", cleanupPair)
        upstreamSocket.on("close", cleanupPair)
        clientSocket.on("error", cleanupPair)
        clientSocket.on("close", cleanupPair)
      })

      let retriedEphemeral = false

      const onListenError = (err: NodeJS.ErrnoException) => {
        if (err.code === "EADDRINUSE" && !retriedEphemeral) {
          retriedEphemeral = true
          proxyRecord.server.listen(0, "127.0.0.1")

          return
        }

        proxyState.promise = undefined
        reject(err)
      }

      proxyRecord.server.on("error", onListenError)

      proxyRecord.server.once("listening", () => {
        proxyRecord.server.off("error", onListenError)
        const addr = decodeBoundAddress(proxyRecord.server.address())
        boundPort = Option.isSome(addr) ? addr.value.port : PREFERRED_SERVE_WEB_PORT
        const origin = `http://127.0.0.1:${boundPort}`

        if (pluginDisposed) {
          proxyRecord.closeAll()
          reject(new Error("VS Code plugin disposed"))

          return
        }

        const ready: ProxyServer = {
          server: proxyRecord.server,
          origin,
          port: boundPort,
          closeAll: proxyRecord.closeAll,
          get upstream() {
            return proxyRecord.upstream
          },
          set upstream(value) {
            proxyRecord.upstream = value
          },
        }

        proxyState.current = ready
        writeBridgeConfig(serverDataDir(), { origin, token: localBridgeToken })
        resolve(ready)
      })

      proxyRecord.server.listen(PREFERRED_SERVE_WEB_PORT, "127.0.0.1")
    })

    proxyState.promise = starting

    return starting
  }

  const ensureServer = async (theme: "dark" | "light" | undefined): Promise<ServeWebProcess> => {
    const proxy = await ensureProxy()

    if (serverState.current && serverState.current.child.exitCode === null && !serverState.current.child.killed) {
      writeMinimalEditorSettings(serverDataDir(), theme)

      return serverState.current
    }

    if (serverState.promise) return serverState.promise

    const binary = findVsCodeBinary()

    if (!binary) {
      throw new VsCodeNotFoundError()
    }

    const dataDir = serverDataDir()
    writeMinimalEditorSettings(dataDir, theme)
    ensureBridgeExtension(dataDir)

    const serveWebArgs = [
      "serve-web",
      "--host",
      "127.0.0.1",
      "--port",
      "0",
      "--connection-token",
      localWebToken,
      "--accept-server-license-terms",
      "--disable-telemetry",
      "--server-data-dir",
      dataDir,
    ]

    const spawnCmd = process.platform === "win32" && /\.(?:cmd|bat)$/i.test(binary) ? "cmd.exe" : binary
    const spawnArgs = spawnCmd === "cmd.exe" ? ["/d", "/s", "/c", binary, ...serveWebArgs] : serveWebArgs

    const starting = new Promise<ServeWebProcess>((resolve, reject) => {
      const child = spawn(spawnCmd, spawnArgs, {
        detached: process.platform !== "win32",
        stdio: ["ignore", "pipe", "pipe"],
        windowsHide: true,
      })

      let settled = false
      let output = ""

      const timeout = setTimeout(() => {
        if (settled) return
        settled = true
        killProcessTree(child)
        serverState.promise = undefined
        const detail = output.trim().slice(-500)
        reject(new Error(detail || "Timed out waiting for VS Code serve-web to start"))
      }, 30_000)

      const onChunk = (chunk: Buffer) => {
        const text = chunk.toString("utf8")
        output += text

        if (text.includes("Downloading server")) {
          emitToMatchingServer(undefined, { type: "status", phase: "downloading" })
        }

        if (settled) return
        const match = output.match(/http:\/\/127\.0\.0\.1:\d+/)

        if (!match) return
        settled = true
        clearTimeout(timeout)

        if (pluginDisposed) {
          killProcessTree(child)
          serverState.promise = undefined
          reject(new Error("VS Code plugin disposed"))

          return
        }

        const upstreamUrl = new URL(match[0])
        proxy.upstream = { host: upstreamUrl.hostname, port: Number(upstreamUrl.port) }
        const proc: ServeWebProcess = { child, origin: proxy.origin, token: localWebToken }
        serverState.current = proc
        resolve(proc)
      }

      child.stdout?.on("data", onChunk)
      child.stderr?.on("data", onChunk)

      child.once("error", (error) => {
        clearTimeout(timeout)
        serverState.promise = undefined

        if (!settled) {
          settled = true
          reject(error)
        }
      })

      child.once("exit", (code) => {
        clearTimeout(timeout)

        if (serverState.current?.child === child) {
          proxy.upstream = undefined
          serverState.current = undefined
        }

        serverState.promise = undefined

        if (!settled) {
          settled = true
          const detail = output.trim().slice(-500)
          reject(new Error(detail || `VS Code serve-web exited unexpectedly (code ${code ?? "unknown"})`))
        }
      })
    })

    serverState.promise = starting

    return starting
  }

  const ensureRemoteServer = async (
    serverKey: string,
    theme: "dark" | "light" | undefined,
  ): Promise<RemoteVsCodeServer> => {
    if (!serverKey.startsWith("ssh:")) {
      throw new Error("Embedded VS Code only supports local and SSH workspaces.")
    }

    const proxy = await ensureProxy()
    const sshID = serverKey.slice("ssh:".length)
    const runtime = ctx.list(SshRuntime)[0]
    const connection = runtime?.resolveConnection(sshID)

    if (!connection) {
      throw new Error("SSH connection is not ready. Connect to the remote server first and retry.")
    }

    const slot = remoteServers.get(serverKey) ?? {}
    remoteServers.set(serverKey, slot)

    if (slot.current && slot.current.child.exitCode === null && !slot.current.child.killed) {
      if (slot.current.controlPath === connection.controlPath) {
        return slot.current
      }

      // SSH reconnected with a new ControlPath: tear down the stale tunnel immediately.
      slot.current.dispose()
      slot.current = undefined
      slot.promise = undefined
    }

    if (slot.promise) return slot.promise

    const remoteWebToken = randomUUID().replaceAll("-", "")
    const remoteBridgeToken = randomUUID().replaceAll("-", "")
    bridgeHub.registerServerToken(serverKey, remoteBridgeToken)

    const settingsJson = `${JSON.stringify(buildMinimalSettingsObject(theme), null, 2)}\n`

    let startedInstance: RemoteVsCodeServer | undefined

    const starting = startRemoteVsCodeServer({
      serverKey,
      connection,
      localBridgePort: proxy.port,
      webToken: remoteWebToken,
      bridgeToken: remoteBridgeToken,
      settingsJson,
      onPhase: (phase) => emitToMatchingServer(serverKey, { type: "status", phase }),
      onExit: () => {
        if (!startedInstance || slot.current === startedInstance) {
          slot.current = undefined
          slot.promise = undefined
          bridgeHub.revokeServerToken(serverKey)
        }
      },
      patchHtml: (html) => patchWorkbenchHtml(html, themeState.current),
    })
      .then((ready) => {
        if (pluginDisposed) {
          ready.dispose()
          bridgeHub.revokeServerToken(serverKey)
          throw new Error("VS Code plugin disposed")
        }

        startedInstance = ready
        slot.current = ready

        return ready
      })
      .catch((error) => {
        if (slot.promise === starting) {
          slot.promise = undefined
        }

        if (!slot.current) {
          bridgeHub.revokeServerToken(serverKey)
        }

        throw error
      })

    slot.promise = starting

    return starting
  }

  const dockBack = (entry: BindingEntry) => {
    const popout = entry.popoutWindow

    if (!popout || popout.isDestroyed()) {
      entry.popoutWindow = undefined

      return { embed: entry.embed.id, poppedOut: false as const }
    }

    entry.docking = true

    if (!entry.view.webContents.isDestroyed()) {
      popout.contentView.removeChildView(entry.view)
    }

    entry.popoutWindow = undefined
    popout.destroy()
    entry.docking = false

    const mainWin = ctx.windows.get(entry.windowID)

    if (!mainWin || mainWin.isDestroyed() || entry.disposed || entry.view.webContents.isDestroyed()) {
      disposeBinding(bindingKey(entry.windowID, entry.binding))

      return { embed: "", poppedOut: false as const }
    }

    const nextEmbed = ctx.embeds.create(entry.view, mainWin)
    entry.embed = nextEmbed
    nextEmbed.show(true)
    bridgeHub.enqueue(
      entry.directory,
      [
        { type: "setSidebar", visible: false },
        { type: "setTerminal", visible: false },
      ],
      entry.serverID,
    )
    emitToBinding(entry.windowID, entry.binding, {
      type: "popout",
      poppedOut: false,
      embed: nextEmbed.id,
    })

    setTimeout(() => {
      if (!entry.disposed && !entry.popoutWindow && !entry.view.webContents.isDestroyed()) {
        void entry.view.webContents.executeJavaScript(`window.dispatchEvent(new Event("resize"))`).catch(() => undefined)
      }
    }, 80)

    return { embed: nextEmbed.id, poppedOut: false as const }
  }

  const popoutEntry = (entry: BindingEntry, coords?: { readonly x?: number; readonly y?: number }): boolean => {
    if (entry.disposed || entry.view.webContents.isDestroyed()) return false

    if (entry.popoutWindow && !entry.popoutWindow.isDestroyed()) {
      entry.popoutWindow.show()
      entry.popoutWindow.focus()

      return true
    }

    const dirLabel = entry.serverID
      ? path.posix.basename(entry.directory) || entry.directory
      : path.basename(entry.directory) || entry.directory

    const hostSuffix = entry.serverID ? ` (${entry.serverName || entry.serverID})` : ""
    const title = `${dirLabel}${hostSuffix} — VS Code`

    const windowOptions: Electron.BrowserWindowConstructorOptions = {
      width: 1080,
      height: 760,
      minWidth: 520,
      minHeight: 400,
      title,
      backgroundColor: themeState.current === "light" ? "#ffffff" : "#1f1f1f",
      autoHideMenuBar: true,
    }

    if (coords?.x !== undefined && coords?.y !== undefined) {
      windowOptions.x = Math.round(coords.x - 180)
      windowOptions.y = Math.round(coords.y - 24)
    }

    const popout = new BrowserWindow(windowOptions)

    // Detach from Pigu's main window without destroying WebContents so live editor/Jupyter/terminal state stays intact.
    entry.embed.dispose()
    entry.popoutWindow = popout
    popout.contentView.addChildView(entry.view)

    const syncBounds = () => {
      if (popout.isDestroyed() || entry.view.webContents.isDestroyed()) return
      const [width = 0, height = 0] = popout.getContentSize()
      entry.view.setBounds({ x: 0, y: 0, width, height })
    }

    entry.view.setVisible(true)
    syncBounds()
    popout.on("resize", syncBounds)
    popout.on("close", (event) => {
      if (entry.disposed || entry.docking) return
      event.preventDefault()
      dockBack(entry)
    })

    // Adaptive layout: in a spacious separate window, expand Explorer sidebar and bottom integrated terminal.
    bridgeHub.enqueue(
      entry.directory,
      [
        { type: "setSidebar", visible: true },
        { type: "setTerminal", visible: true },
      ],
      entry.serverID,
    )
    emitToBinding(entry.windowID, entry.binding, { type: "popout", poppedOut: true })
    popout.show()
    popout.focus()
    entry.view.webContents.focus()

    setTimeout(() => {
      if (!entry.disposed && entry.popoutWindow && !entry.view.webContents.isDestroyed()) {
        void entry.view.webContents.executeJavaScript(`window.dispatchEvent(new Event("resize"))`).catch(() => undefined)
      }
    }, 120)

    return true
  }

  const disposeBinding = (key: string) => {
    const entry = bindings.get(key)

    if (!entry) return
    bindings.delete(key)
    entry.disposed = true

    if (!hasOtherActiveBinding(entry.directory, entry.serverID, key)) {
      bridgeHub.markFolderClosed(entry.directory, entry.serverID)
    }

    if (entry.popoutWindow && !entry.popoutWindow.isDestroyed()) {
      if (!entry.view.webContents.isDestroyed()) {
        entry.popoutWindow.contentView.removeChildView(entry.view)
      }

      entry.popoutWindow.destroy()
      entry.popoutWindow = undefined
    }

    entry.embed.dispose()

    if (!entry.view.webContents.isDestroyed()) {
      entry.view.webContents.close()
    }
  }

  const collapseSidebarOnceWhenReady = (entry: BindingEntry) => {
    if (entry.sidebarCollapsedOnce || entry.disposed || entry.popoutWindow || entry.view.webContents.isDestroyed())
      return

    void entry.view.webContents
      .executeJavaScript(
        `new Promise((resolve) => {
          const deadline = Date.now() + 15000;
          const tick = () => {
            const wb = document.querySelector(".monaco-workbench");
            const sb = document.querySelector(".part.sidebar");
            if (wb && sb) {
              window.dispatchEvent(new Event("resize"));
              const panel = document.querySelector(".part.panel");
              resolve({
                sidebarOpen: sb.getBoundingClientRect().width > 10,
                panelOpen: panel ? panel.getBoundingClientRect().height > 10 : false,
              });
              return;
            }
            if (Date.now() > deadline) {
              resolve({ sidebarOpen: false, panelOpen: false });
              return;
            }
            setTimeout(tick, 250);
          };
          tick();
        })`,
      )
      .then((result) => {
        if (entry.disposed || entry.sidebarCollapsedOnce || entry.popoutWindow || entry.view.webContents.isDestroyed())
          return
        entry.sidebarCollapsedOnce = true
        const layout = decodeDockedLayout(result)

        if (Option.isNone(layout)) return

        if (layout.value.sidebarOpen) {
          bridgeHub.enqueue(entry.directory, [{ type: "setSidebar", visible: false }], entry.serverID)
        }

        if (layout.value.panelOpen) {
          bridgeHub.enqueue(entry.directory, [{ type: "setTerminal", visible: false }], entry.serverID)
        }
      })
      .catch(() => undefined)
  }

  const createBinding = (
    windowID: number,
    binding: string,
    directory: string,
    serverID?: string,
    serverName?: string,
  ): BindingEntry => {
    const win = ctx.windows.get(windowID)

    if (!win || win.isDestroyed()) {
      throw new Error("Target window is not available")
    }

    const view = new WebContentsView({
      webPreferences: {
        partition: "persist:pigu-vscode",
        nodeIntegration: false,
        contextIsolation: true,
        sandbox: true,
        webSecurity: true,
        webviewTag: false,
        devTools: false,
        backgroundThrottling: false,
      },
    })

    view.setBounds({ x: 0, y: 0, width: 800, height: 600 })

    const embed = ctx.embeds.create(view, win)

    const entry: BindingEntry = {
      windowID,
      window: win,
      binding,
      view,
      embed,
      directory,
      loadedState: "idle",
      openSeq: 0,
      sidebarCollapsedOnce: false,
      docking: false,
      disposed: false,
    }

    if (serverID) entry.serverID = serverID

    if (serverName) entry.serverName = serverName

    const contents = view.webContents
    const isMac = process.platform === "darwin"

    if (!configuredSessions.has(contents.session)) {
      configuredSessions.add(contents.session)

      contents.session.webRequest.onBeforeRequest({ urls: ["https://www.vscode-unpkg.net/nls/*"] }, (_details, cb) => {
        cb({ cancel: true })
      })
    }

    contents.setWindowOpenHandler(({ url }) => {
      if (/^https?:\/\//i.test(url)) {
        void shell.openExternal(url).catch(() => undefined)
      }

      return { action: "deny" }
    })

    contents.on("will-navigate", (event, navUrl) => {
      if (navUrl === "about:blank") return

      const parsed = Option.getOrUndefined(Option.liftThrowable(() => new URL(navUrl))())

      if (parsed && entry.loadedOrigin && parsed.origin === entry.loadedOrigin) return

      event.preventDefault()

      if (parsed && (parsed.protocol === "http:" || parsed.protocol === "https:")) {
        void shell.openExternal(navUrl).catch(() => undefined)
      }
    })

    contents.on("will-prevent-unload", (event) => {
      event.preventDefault()
    })

    contents.on("before-input-event", (event, input) => {
      if (input.type !== "keyDown") return
      const mod = isMac ? input.meta && !input.control : input.control && !input.meta
      const lower = input.key.toLowerCase()

      if (input.key === "F5" || (mod && !input.shift && !input.alt && lower === "r")) {
        event.preventDefault()

        if (!hasOtherActiveBinding(entry.directory, entry.serverID, bindingKey(entry.windowID, entry.binding))) {
          bridgeHub.markFolderOpening(entry.directory, entry.serverID)
        }

        entry.loadedState = "loading"
        contents.reload()

        return
      }

      if (mod && !input.shift && !input.alt && lower === "w") {
        event.preventDefault()
        const delivered = bridgeHub.tryDeliverNow(entry.directory, [{ type: "closeActiveEditor" }], entry.serverID)

        if (!delivered) {
          void contents
            .executeJavaScript(
              `document.querySelector(".editor-group-container.active .tab.active .action-label.codicon-close, .tab.active .action-label.codicon-close")?.click()`,
            )
            .catch(() => undefined)
        }
      }
    })

    contents.on("did-finish-load", () => {
      if (entry.disposed || contents.isDestroyed()) return
      entry.loadedState = "ready"
      void contents
        .insertCSS(MINIMAL_EDITOR_CSS)
        .then(() => contents.executeJavaScript(`window.dispatchEvent(new Event("resize"))`))
        .catch(() => undefined)

      if (!entry.popoutWindow) {
        entry.embed.show(true)
      }

      emitToBinding(windowID, binding, { type: "status", phase: "ready" })
      collapseSidebarOnceWhenReady(entry)
    })

    contents.on("did-fail-load", (_event, errorCode, errorDescription, _url, isMainFrame) => {
      if (!isMainFrame || errorCode === -3 || entry.disposed) return
      entry.loadedState = "failed"
      emitToBinding(windowID, binding, {
        type: "error",
        code: "failed",
        message: errorDescription || `Load failed (${errorCode})`,
      })
    })

    bindings.set(bindingKey(windowID, binding), entry)

    return entry
  }

  const runAction = (entry: BindingEntry, action: VsCodeAction) => {
    const contents = entry.view.webContents

    if (entry.disposed || contents.isDestroyed()) return
    const mod: "meta" | "control" = process.platform === "darwin" ? "meta" : "control"

    if (action === "reload") {
      entry.sidebarCollapsedOnce = false

      if (!hasOtherActiveBinding(entry.directory, entry.serverID, bindingKey(entry.windowID, entry.binding))) {
        bridgeHub.markFolderOpening(entry.directory, entry.serverID)
      }

      contents.reload()

      return
    }

    if (action === "focus") {
      contents.focus()

      return
    }

    if (action === "quickOpen") {
      sendChord(contents, "p", [mod])

      return
    }

    if (action === "toggleSidebar") {
      sendChord(contents, "b", [mod])

      return
    }

    if (action === "save") {
      sendChord(contents, "s", [mod])
    }
  }

  const provider = ctx.provide(VsCodePane, {
    open: async (input, caller) => {
      const key = bindingKey(caller.window, input.binding)
      const existing = bindings.get(key)
      const serverID = normalizeServerID(input.serverID)
      const previousDirectory = existing?.directory
      const previousServerID = existing?.serverID
      const previousOrigin = existing?.loadedOrigin

      const entry = existing ?? createBinding(caller.window, input.binding, input.directory, serverID, input.serverName)
      const reqSeq = entry.openSeq + 1
      entry.openSeq = reqSeq
      entry.serverID = serverID
      entry.serverName = input.serverName
      themeState.current = input.theme

      if (!existing || existing.loadedState !== "ready" || existing.serverID !== serverID) {
        emitToBinding(caller.window, input.binding, { type: "status", phase: "starting" })
      }

      const endpoint = await (serverID
        ? ensureRemoteServer(serverID, input.theme).then((srv) => ({
            origin: srv.origin,
            token: srv.token,
            directory: resolveRemoteDirectory(input.directory, srv.home),
          }))
        : ensureServer(input.theme).then((srv) => ({
            origin: srv.origin,
            token: srv.token,
            directory: input.directory,
          }))
      ).catch((error: Error | string) => {
        if (entry.openSeq === reqSeq) {
          if (!existing) disposeBinding(key)
          if (existing) entry.loadedState = "failed"
        }

        const isNotFound = error instanceof VsCodeNotFoundError
        const message = formatError(error)
        emitToBinding(caller.window, input.binding, {
          type: "error",
          code: isNotFound ? "not_found" : "failed",
          message,
        })
        throw error
      })

      if (entry.disposed || entry.openSeq !== reqSeq) {
        return { embed: entry.embed.id, phase: "loading" as const, poppedOut: Boolean(entry.popoutWindow) }
      }

      const targetChanged =
        existing !== undefined &&
        (previousDirectory !== endpoint.directory ||
          previousServerID !== serverID ||
          previousOrigin !== endpoint.origin)

      const shouldLoad = !existing || targetChanged || entry.loadedState !== "ready"

      if (
        shouldLoad &&
        previousDirectory &&
        targetChanged &&
        !hasOtherActiveBinding(previousDirectory, previousServerID, key)
      ) {
        bridgeHub.markFolderClosed(previousDirectory, previousServerID)
      }

      entry.directory = endpoint.directory
      entry.loadedOrigin = endpoint.origin

      if (shouldLoad && !hasOtherActiveBinding(endpoint.directory, serverID, key)) {
        bridgeHub.markFolderOpening(endpoint.directory, serverID)
      }

      if (input.file) {
        const absFile = resolveWorkspaceFile(endpoint.directory, input.file, serverID)

        const command: OpenFileBridgeCommand = {
          type: "openFile",
          path: absFile,
        }

        if (input.line !== undefined) command.line = input.line

        if (input.endLine !== undefined) command.endLine = input.endLine

        bridgeHub.enqueue(endpoint.directory, [command], serverID)
      }

      if (shouldLoad) {
        if (targetChanged) {
          entry.sidebarCollapsedOnce = false
        }

        entry.loadedState = "loading"

        const targetUrl = buildWorkspaceUrl({
          origin: endpoint.origin,
          token: endpoint.token,
          directory: endpoint.directory,
          serverID,
          file: input.file,
        })

        emitToBinding(caller.window, input.binding, { type: "status", phase: "loading" })
        void entry.view.webContents.loadURL(targetUrl).catch((error: Error | string) => {
          if (entry.disposed || entry.openSeq !== reqSeq) return
          const message = formatError(error)

          if (message.includes("ERR_ABORTED")) return
          entry.loadedState = "failed"
          emitToBinding(caller.window, input.binding, { type: "error", code: "failed", message })
        })

        return { embed: entry.embed.id, phase: "loading" as const, poppedOut: Boolean(entry.popoutWindow) }
      }

      if (!entry.popoutWindow) {
        entry.embed.show(true)
      }

      emitToBinding(caller.window, input.binding, { type: "status", phase: "ready" })

      return { embed: entry.embed.id, phase: "ready" as const, poppedOut: Boolean(entry.popoutWindow) }
    },
    openFile: async (input, caller) => {
      const entry = bindings.get(bindingKey(caller.window, input.binding))
      const serverID = normalizeServerID(input.serverID ?? entry?.serverID)
      const remoteHome = serverID ? remoteServers.get(serverID)?.current?.home : undefined
      const effectiveDir =
        entry?.directory ?? (remoteHome ? resolveRemoteDirectory(input.directory, remoteHome) : input.directory)
      const absFile = resolveWorkspaceFile(effectiveDir, input.path, serverID)

      const command: OpenFileBridgeCommand = {
        type: "openFile",
        path: absFile,
      }

      if (input.line !== undefined) command.line = input.line

      if (input.endLine !== undefined) command.endLine = input.endLine

      if (input.preserveFocus !== undefined) command.preserveFocus = input.preserveFocus

      if (input.reveal !== undefined) command.reveal = input.reveal

      bridgeHub.enqueue(effectiveDir, [command], serverID)

      if (!input.preserveFocus && entry?.popoutWindow && !entry.popoutWindow.isDestroyed()) {
        entry.popoutWindow.show()
        entry.popoutWindow.focus()
        entry.view.webContents.focus()
      }
    },
    popout: async (input, caller) => {
      const entry = bindings.get(bindingKey(caller.window, input.binding))

      if (!entry) return { poppedOut: false }

      return { poppedOut: popoutEntry(entry, { x: input.x, y: input.y }) }
    },
    dock: async (input, caller) => {
      const entry = bindings.get(bindingKey(caller.window, input.binding))

      if (!entry) return { embed: "", poppedOut: false }

      return dockBack(entry)
    },
    focusPopout: async (input, caller) => {
      const entry = bindings.get(bindingKey(caller.window, input.binding))

      if (entry?.popoutWindow && !entry.popoutWindow.isDestroyed()) {
        entry.popoutWindow.show()
        entry.popoutWindow.focus()
        entry.view.webContents.focus()
      }
    },
    action: async (input, caller) => {
      const entry = bindings.get(bindingKey(caller.window, input.binding))

      if (!entry) return
      runAction(entry, input.action)
    },
    setTheme: async (input) => {
      if (themeState.current === input.theme) return
      themeState.current = input.theme

      if (serverState.current) {
        writeMinimalEditorSettings(serverDataDir(), input.theme)
      }

      const bg = input.theme === "light" ? "#ffffff" : "#1f1f1f"

      for (const entry of bindings.values()) {
        if (!entry.disposed && entry.popoutWindow && !entry.popoutWindow.isDestroyed()) {
          entry.popoutWindow.setBackgroundColor(bg)
        }
      }

      bridgeHub.broadcastTheme(input.theme)
    },
    close: async (input, caller) => {
      disposeBinding(bindingKey(caller.window, input.binding))
    },
  })

  // Start lightweight loopback bridge endpoint right away so AI tools can query state or activate VS Code on demand
  // without spawning `code serve-web` until VS Code is actually opened.
  void ensureProxy().catch(() => undefined)

  ctx.windows.on("close", (win) => {
    for (const [key, entry] of Array.from(bindings.entries())) {
      if (entry.window === win) disposeBinding(key)
    }
  })

  ctx.onCleanup(() => {
    pluginDisposed = true
    bridgeHub.dispose()

    for (const key of Array.from(bindings.keys())) {
      disposeBinding(key)
    }

    if (serverState.current) {
      killProcessTree(serverState.current.child)
      serverState.current = undefined
    }

    for (const slot of remoteServers.values()) {
      slot.current?.dispose()
      slot.current = undefined
      slot.promise = undefined
    }

    remoteServers.clear()

    if (proxyState.current) {
      proxyState.current.closeAll()
      proxyState.current = undefined
    }

    serverState.promise = undefined
    proxyState.promise = undefined
  })
}

export default setup
