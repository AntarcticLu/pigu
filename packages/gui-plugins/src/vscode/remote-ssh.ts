import { spawn, type ChildProcess } from "node:child_process"
import http from "node:http"
import { connect, type Socket } from "node:net"
import { Option, Schema } from "effect"
import type { SshLiveConnection } from "../ssh/contract"
import { EXTENSION_DIR_NAME, EXTENSION_ID, EXTENSION_JS, EXTENSION_PACKAGE_JSON, EXTENSION_VERSION } from "./bridge"

function shellQuote(value: string): string {
  return `'${value.replaceAll("'", "'\\''")}'`
}

const REMOTE_PROXY_PORT_BASE = 48732

const REMOTE_PROXY_PORT_SPAN = 100

const REMOTE_SETUP_TIMEOUT_MS = 120_000

const REMOTE_SERVE_WEB_TIMEOUT_MS = 120_000

const RemoteSetupResultSchema = Schema.fromJsonString(
  Schema.Struct({
    codeBin: Schema.String,
    remoteWebPort: Schema.Number,
    remoteBridgePort: Schema.Number,
    home: Schema.String,
  }),
)

const decodeRemoteSetupResult = Schema.decodeUnknownOption(RemoteSetupResultSchema)

const BoundAddress = Schema.Struct({ port: Schema.Number })

const decodeBoundAddress = Schema.decodeUnknownOption(BoundAddress)

export type RemoteSetupResult = typeof RemoteSetupResultSchema.Type

export interface RemoteVsCodeServer {
  readonly serverKey: string
  readonly origin: string
  readonly token: string
  readonly home: string
  readonly controlPath?: string
  readonly child: ChildProcess
  readonly proxy: http.Server
  readonly dispose: () => void
}

export function preferredRemoteProxyPort(serverKey: string): number {
  let hash = 0

  for (let i = 0; i < serverKey.length; i++) {
    hash = (hash * 31 + serverKey.charCodeAt(i)) >>> 0
  }

  return REMOTE_PROXY_PORT_BASE + (hash % REMOTE_PROXY_PORT_SPAN)
}

export function resolveRemoteDirectory(directory: string, home: string): string {
  const trimmed = directory.trim()

  if (!trimmed || trimmed === "~") return home

  if (trimmed.startsWith("~/")) {
    return `${home.replace(/\/+$/, "")}/${trimmed.slice(2)}`
  }

  return trimmed
}

export interface SshExecSpec {
  readonly binary: string
  readonly host: string
  readonly args: readonly string[]
}

export function buildSshExecArgs(connection: SshLiveConnection): SshExecSpec {
  const muxArgs = connection.controlPath
    ? ["-o", "ControlMaster=no", "-o", "ControlPersist=no", "-o", `ControlPath=${connection.controlPath}`]
    : ["-o", "ControlMaster=no", "-o", "ControlPersist=no", "-o", "BatchMode=yes"]

  const baseArgs = connection.sshArgs.filter((arg, index, list) => {
    if (arg.startsWith("ControlMaster=") || arg.startsWith("ControlPersist=") || arg.startsWith("ControlPath=")) {
      return false
    }

    if (arg === "-o") {
      const next = list[index + 1] ?? ""

      if (next.startsWith("ControlMaster=") || next.startsWith("ControlPersist=") || next.startsWith("ControlPath=")) {
        return false
      }
    }

    return true
  })

  return {
    binary: connection.sshBinary,
    host: connection.host,
    args: [...muxArgs, ...baseArgs],
  }
}

export function buildRemoteSetupScript(input: {
  readonly serverKey: string
  readonly bridgeToken: string
  readonly settingsJson: string
}): string {
  const pkgB64 = Buffer.from(`${JSON.stringify(EXTENSION_PACKAGE_JSON, null, 2)}\n`, "utf8").toString("base64")
  const extB64 = Buffer.from(EXTENSION_JS, "utf8").toString("base64")
  const settingsB64 = Buffer.from(input.settingsJson, "utf8").toString("base64")

  return [
    "set -eu",
    "b64dec() {",
    "  if printf 'QQ==' | base64 -d >/dev/null 2>&1; then base64 -d; else base64 -D; fi",
    "}",
    "has_serve_web() {",
    '  [ -n "${1:-}" ] && [ -x "$1" ] && "$1" serve-web --help >/dev/null 2>&1',
    "}",
    'CODE_BIN=""',
    'if command -v code >/dev/null 2>&1; then CANDIDATE=$(command -v code); if has_serve_web "$CANDIDATE"; then CODE_BIN="$CANDIDATE"; fi; fi',
    'if [ -z "$CODE_BIN" ] && has_serve_web "$HOME/.pigu/bin/code"; then CODE_BIN="$HOME/.pigu/bin/code"; fi',
    'if [ -z "$CODE_BIN" ] && has_serve_web "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"; then CODE_BIN="/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"; fi',
    'if [ -z "$CODE_BIN" ]; then',
    '  echo "PIGU_PHASE=downloading"',
    '  OS=$(uname -s)',
    '  ARCH=$(uname -m)',
    '  mkdir -p "$HOME/.pigu/bin"',
    '  TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/pigu-code-cli.XXXXXX")',
    '  cleanup_tmp() { rm -rf "$TMP_DIR"; }',
    "  trap cleanup_tmp EXIT",
    '  if [ "$OS" = "Linux" ]; then',
    '    case "$ARCH" in',
    '      x86_64|amd64) CLI_OS="cli-alpine-x64" ;;',
    '      aarch64|arm64) CLI_OS="cli-alpine-arm64" ;;',
    '      *) echo "Unsupported Linux architecture: $ARCH" >&2; exit 1 ;;',
    "    esac",
    '    URL="https://code.visualstudio.com/sha/download?build=stable&os=$CLI_OS"',
    '    if command -v curl >/dev/null 2>&1; then curl -fsSL "$URL" -o "$TMP_DIR/cli.tar.gz"; elif command -v wget >/dev/null 2>&1; then wget -qO "$TMP_DIR/cli.tar.gz" "$URL"; else echo "Neither curl nor wget is installed on the remote server" >&2; exit 1; fi',
    '    tar -xzf "$TMP_DIR/cli.tar.gz" -C "$TMP_DIR"',
    '    mv "$TMP_DIR/code" "$HOME/.pigu/bin/code"',
    '    chmod +x "$HOME/.pigu/bin/code"',
    '    CODE_BIN="$HOME/.pigu/bin/code"',
    '  elif [ "$OS" = "Darwin" ]; then',
    '    case "$ARCH" in',
    '      arm64) CLI_OS="cli-darwin-arm64" ;;',
    '      x86_64) CLI_OS="cli-darwin-x64" ;;',
    '      *) echo "Unsupported macOS architecture: $ARCH" >&2; exit 1 ;;',
    "    esac",
    '    URL="https://code.visualstudio.com/sha/download?build=stable&os=$CLI_OS"',
    '    if command -v curl >/dev/null 2>&1; then curl -fsSL "$URL" -o "$TMP_DIR/cli.zip"; elif command -v wget >/dev/null 2>&1; then wget -qO "$TMP_DIR/cli.zip" "$URL"; else echo "Neither curl nor wget is installed on the remote server" >&2; exit 1; fi',
    '    unzip -oq "$TMP_DIR/cli.zip" -d "$TMP_DIR"',
    '    mv "$TMP_DIR/code" "$HOME/.pigu/bin/code"',
    '    chmod +x "$HOME/.pigu/bin/code"',
    '    CODE_BIN="$HOME/.pigu/bin/code"',
    "  else",
    '    echo "Unsupported remote OS for embedded VS Code: $OS" >&2',
    "    exit 1",
    "  fi",
    "fi",
    'DATA_DIR="$HOME/.pigu/vscode-web-server"',
    `EXT_DIR="$DATA_DIR/extensions/${EXTENSION_DIR_NAME}"`,
    'mkdir -p "$DATA_DIR/data/Machine" "$EXT_DIR"',
    'chmod 700 "$DATA_DIR"',
    'SETTINGS_FILE="$DATA_DIR/data/Machine/settings.json"',
    `NEW_SETTINGS=$(printf '%s' ${shellQuote(settingsB64)} | b64dec)`,
    'if [ -f "$SETTINGS_FILE" ] && command -v python3 >/dev/null 2>&1; then',
    `  python3 -c 'import json,sys; p=sys.argv[1]; n=json.loads(sys.argv[2]); prev=json.load(open(p)) if True else {}; prev=prev if isinstance(prev,dict) else {}; prev.update(n); json.dump(prev,open(p,"w"),indent=2)' "$SETTINGS_FILE" "$NEW_SETTINGS" 2>/dev/null || printf '%s' "$NEW_SETTINGS" > "$SETTINGS_FILE"`,
    'elif [ -f "$SETTINGS_FILE" ] && command -v node >/dev/null 2>&1; then',
    `  node -e 'const fs=require("fs"); const p=process.argv[1]; const n=JSON.parse(process.argv[2]); let prev={}; try{const d=JSON.parse(fs.readFileSync(p,"utf8")); if(d&&typeof d==="object"&&!Array.isArray(d)) prev=d;}catch{} fs.writeFileSync(p,JSON.stringify({...prev,...n},null,2)+"\\n");' "$SETTINGS_FILE" "$NEW_SETTINGS" 2>/dev/null || printf '%s' "$NEW_SETTINGS" > "$SETTINGS_FILE"`,
    "else",
    '  printf \'%s\' "$NEW_SETTINGS" > "$SETTINGS_FILE"',
    "fi",
    `printf '%s' ${shellQuote(pkgB64)} | b64dec > "$EXT_DIR/package.json"`,
    `printf '%s' ${shellQuote(extB64)} | b64dec > "$EXT_DIR/extension.js"`,
    'PORTS=""',
    'if command -v python3 >/dev/null 2>&1; then',
    `  PORTS=$(python3 -c 'import socket; s1=socket.socket(); s1.bind(("127.0.0.1",0)); p1=s1.getsockname()[1]; s2=socket.socket(); s2.bind(("127.0.0.1",0)); p2=s2.getsockname()[1]; s1.close(); s2.close(); print(f"{p1} {p2}")')`,
    'elif command -v node >/dev/null 2>&1; then',
    `  PORTS=$(node -e 'const net=require("net"); const a=net.createServer(), b=net.createServer(); a.listen(0,"127.0.0.1",()=>b.listen(0,"127.0.0.1",()=>{console.log(a.address().port+" "+b.address().port);a.close();b.close();}));')`,
    'elif command -v python >/dev/null 2>&1; then',
    `  PORTS=$(python -c 'import socket; s1=socket.socket(); s1.bind(("127.0.0.1",0)); p1=s1.getsockname()[1]; s2=socket.socket(); s2.bind(("127.0.0.1",0)); p2=s2.getsockname()[1]; s1.close(); s2.close(); print("%d %d" % (p1, p2))')`,
    "else",
    '  PORTS="48851 48852"',
    "fi",
    'REMOTE_WEB_PORT=$(printf "%s" "$PORTS" | awk \'{print $1}\')',
    'REMOTE_BRIDGE_PORT=$(printf "%s" "$PORTS" | awk \'{print $2}\')',
    `(umask 077; cat > "$DATA_DIR/bridge.json" <<EOF`,
    "{",
    '  "origin": "http://127.0.0.1:${REMOTE_BRIDGE_PORT}",',
    `  "token": "${input.bridgeToken}",`,
    `  "serverID": "${input.serverKey}"`,
    "}",
    "EOF",
    ")",
    'chmod 600 "$DATA_DIR/bridge.json"',
    'EXT_REG="$DATA_DIR/extensions/extensions.json"',
    `NEW_EXT_ENTRY=$(cat <<EOF`,
    "  {",
    `    "identifier": { "id": "${EXTENSION_ID}" },`,
    `    "version": "${EXTENSION_VERSION}",`,
    `    "location": { "\\$mid": 1, "path": "$EXT_DIR", "scheme": "file" },`,
    `    "relativeLocation": "${EXTENSION_DIR_NAME}",`,
    '    "metadata": { "installedTimestamp": 1700000000000, "pinned": false, "source": "vsix" }',
    "  }",
    "EOF",
    ")",
    'if [ -f "$EXT_REG" ] && command -v python3 >/dev/null 2>&1; then',
    `  python3 -c 'import json,sys; p=sys.argv[1]; e=json.loads(sys.argv[2]); eid=sys.argv[3]; cur=json.load(open(p)); cur=[x for x in cur if not (isinstance(x,dict) and isinstance(x.get("identifier"),dict) and x["identifier"].get("id")==eid)] if isinstance(cur,list) else []; cur.append(e); json.dump(cur,open(p,"w"),indent=2)' "$EXT_REG" "$NEW_EXT_ENTRY" ${shellQuote(EXTENSION_ID)} 2>/dev/null || printf '[\\n%s\\n]\\n' "$NEW_EXT_ENTRY" > "$EXT_REG"`,
    'elif [ -f "$EXT_REG" ] && command -v node >/dev/null 2>&1; then',
    `  node -e 'const fs=require("fs"); const p=process.argv[1]; const e=JSON.parse(process.argv[2]); const eid=process.argv[3]; let cur=[]; try{const d=JSON.parse(fs.readFileSync(p,"utf8")); if(Array.isArray(d)) cur=d.filter(x=>!x||!x.identifier||x.identifier.id!==eid);}catch{} cur.push(e); fs.writeFileSync(p,JSON.stringify(cur,null,2)+"\\n");' "$EXT_REG" "$NEW_EXT_ENTRY" ${shellQuote(EXTENSION_ID)} 2>/dev/null || printf '[\\n%s\\n]\\n' "$NEW_EXT_ENTRY" > "$EXT_REG"`,
    "else",
    '  printf \'[\\n%s\\n]\\n\' "$NEW_EXT_ENTRY" > "$EXT_REG"',
    "fi",
    'esc_json() { printf "%s" "$1" | sed \'s/\\\\/\\\\\\\\/g; s/"/\\\\"/g\'; }',
    'printf \'PIGU_VSCODE_READY={"codeBin":"%s","remoteWebPort":%s,"remoteBridgePort":%s,"home":"%s"}\\n\' "$(esc_json "$CODE_BIN")" "$REMOTE_WEB_PORT" "$REMOTE_BRIDGE_PORT" "$(esc_json "$HOME")"',
  ].join("\n")
}

function allocateLoopbackPort(preferred = 0): Promise<number> {
  return new Promise((resolve, reject) => {
    const probe = http.createServer()
    probe.unref()
    probe.once("error", () => {
      if (preferred === 0) {
        reject(new Error("Could not allocate local loopback port"))

        return
      }

      void allocateLoopbackPort(0).then(resolve, reject)
    })
    probe.once("listening", () => {
      const addr = decodeBoundAddress(probe.address())
      const port = Option.isSome(addr) ? addr.value.port : 0
      probe.close(() => resolve(port))
    })
    probe.listen(preferred, "127.0.0.1")
  })
}

function runRemoteSetup(input: {
  readonly connection: SshLiveConnection
  readonly serverKey: string
  readonly bridgeToken: string
  readonly settingsJson: string
  readonly onPhase: (phase: "starting" | "downloading") => void
}): Promise<RemoteSetupResult> {
  const exec = buildSshExecArgs(input.connection)

  const script = buildRemoteSetupScript({
    serverKey: input.serverKey,
    bridgeToken: input.bridgeToken,
    settingsJson: input.settingsJson,
  })

  return new Promise((resolve, reject) => {
    const spawnEnv = input.connection.controlPath ? { ...process.env, ...input.connection.askpassEnv } : process.env

    const child = spawn(exec.binary, [...exec.args, exec.host, "sh -s"], {
      env: spawnEnv,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    })

    let stdout = ""
    let stderr = ""
    let settled = false

    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      child.kill("SIGTERM")
      const detail = [stderr.trim(), stdout.trim()].filter(Boolean).join("\n").slice(-500)
      reject(new Error(detail || "Timed out preparing VS Code CLI on the remote SSH server"))
    }, REMOTE_SETUP_TIMEOUT_MS)

    child.stdout?.on("data", (chunk: Buffer) => {
      const text = chunk.toString("utf8")
      stdout += text

      if (text.includes("PIGU_PHASE=downloading")) {
        input.onPhase("downloading")
      }
    })

    child.stderr?.on("data", (chunk: Buffer) => {
      stderr += chunk.toString("utf8")
    })

    child.once("error", (error) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      reject(error)
    })

    child.once("exit", (code) => {
      if (settled) return
      settled = true
      clearTimeout(timer)

      const markerLine = stdout
        .split(/\r?\n/)
        .map((line) => line.trim())
        .find((line) => line.startsWith("PIGU_VSCODE_READY="))

      if (code === 0 && markerLine) {
        const parsed = decodeRemoteSetupResult(markerLine.slice("PIGU_VSCODE_READY=".length))

        if (Option.isSome(parsed)) {
          resolve(parsed.value)

          return
        }
      }

      const detail = [stderr.trim(), stdout.trim()].filter(Boolean).join("\n").slice(-600)
      reject(new Error(detail || `Failed to prepare remote VS Code server (exit ${code ?? "unknown"})`))
    })

    child.stdin?.end(`${script}\n`)
  })
}

function createForwardingProxy(input: {
  readonly preferredPort: number
  readonly upstreamPort: number
  readonly patchHtml: (html: string) => string
}): Promise<{ readonly server: http.Server; readonly origin: string; readonly closeAll: () => void }> {
  return new Promise((resolve, reject) => {
    const activeSockets = new Set<Socket>()

    const server = http.createServer((req, res) => {
      const reqUrlStr = req.url ?? "/"
      const isRootHtml = req.method === "GET" && (reqUrlStr === "/" || reqUrlStr.startsWith("/?"))

      const forwardHeaders: http.OutgoingHttpHeaders = {
        ...req.headers,
        host: req.headers.host ?? `127.0.0.1:${input.preferredPort}`,
      }

      if (isRootHtml) {
        forwardHeaders["accept-encoding"] = "identity"
      }

      const upstreamReq = http.request(
        {
          hostname: "127.0.0.1",
          port: input.upstreamPort,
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
            const patched = input.patchHtml(html)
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
    })

    server.on("upgrade", (req, socket, head) => {
      const clientSocket = socket as Socket
      activeSockets.add(clientSocket)

      const upstreamSocket = connect(input.upstreamPort, "127.0.0.1", () => {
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

    const closeAll = () => {
      for (const sock of activeSockets) {
        if (!sock.destroyed) sock.destroy()
      }

      activeSockets.clear()
      server.closeAllConnections()
      server.close()
    }

    let retriedEphemeral = false

    const onListenError = (err: NodeJS.ErrnoException) => {
      if (err.code === "EADDRINUSE" && input.preferredPort !== 0 && !retriedEphemeral) {
        retriedEphemeral = true
        server.listen(0, "127.0.0.1")

        return
      }

      reject(err)
    }

    server.on("error", onListenError)
    server.once("listening", () => {
      server.off("error", onListenError)
      const addr = decodeBoundAddress(server.address())
      const boundPort = Option.isSome(addr) ? addr.value.port : input.preferredPort
      resolve({ server, origin: `http://127.0.0.1:${boundPort}`, closeAll })
    })
    server.listen(input.preferredPort, "127.0.0.1")
  })
}

function waitForPortOpen(port: number, isAborted: () => boolean, timeoutMs = 8_000): Promise<boolean> {
  return new Promise((resolve) => {
    const deadline = Date.now() + timeoutMs

    const probe = () => {
      if (isAborted()) {
        resolve(false)

        return
      }

      const socket = connect(port, "127.0.0.1", () => {
        socket.destroy()
        resolve(true)
      })

      socket.once("error", () => {
        socket.destroy()

        if (isAborted() || Date.now() >= deadline) {
          resolve(false)

          return
        }

        setTimeout(probe, 120)
      })
    }

    probe()
  })
}

export function buildRemoteServeCommand(input: {
  readonly codeBin: string
  readonly remoteWebPort: number
  readonly webToken: string
  readonly bridgeToken: string
  readonly remoteDataDir: string
}): string {
  return [
    `BRIDGE_FILE=${shellQuote(`${input.remoteDataDir}/bridge.json`)};`,
    `BRIDGE_TOKEN=${shellQuote(input.bridgeToken)};`,
    "exec 3<&0;",
    `${shellQuote(input.codeBin)} serve-web`,
    "--host 127.0.0.1",
    `--port ${input.remoteWebPort}`,
    `--connection-token ${shellQuote(input.webToken)}`,
    "--accept-server-license-terms",
    "--disable-telemetry",
    `--server-data-dir ${shellQuote(input.remoteDataDir)}`,
    "</dev/null 3<&- &",
    "PID=$!;",
    `trap 'kill $PID $WATCH 2>/dev/null || true; if [ -f "$BRIDGE_FILE" ] && grep -Fq "$BRIDGE_TOKEN" "$BRIDGE_FILE" 2>/dev/null; then rm -f "$BRIDGE_FILE"; fi' EXIT INT TERM HUP;`,
    "(cat <&3 >/dev/null 2>&1; kill $PID 2>/dev/null || true) & WATCH=$!;",
    "exec 3<&-;",
    "wait $PID; CODE=$?;",
    "kill $WATCH 2>/dev/null || true;",
    "exit $CODE",
  ].join(" ")
}

export async function startRemoteVsCodeServer(input: {
  readonly serverKey: string
  readonly connection: SshLiveConnection
  readonly localBridgePort: number
  readonly webToken: string
  readonly bridgeToken: string
  readonly settingsJson: string
  readonly onPhase: (phase: "starting" | "downloading") => void
  readonly onExit: () => void
  readonly patchHtml: (html: string) => string
}): Promise<RemoteVsCodeServer> {
  const setup = await runRemoteSetup({
    connection: input.connection,
    serverKey: input.serverKey,
    bridgeToken: input.bridgeToken,
    settingsJson: input.settingsJson,
    onPhase: input.onPhase,
  })

  const localUpstreamPort = await allocateLoopbackPort(0)

  const proxy = await createForwardingProxy({
    preferredPort: preferredRemoteProxyPort(input.serverKey),
    upstreamPort: localUpstreamPort,
    patchHtml: input.patchHtml,
  })

  const exec = buildSshExecArgs(input.connection)
  const remoteDataDir = `${setup.home.replace(/\/+$/, "")}/.pigu/vscode-web-server`

  const remoteCmd = buildRemoteServeCommand({
    codeBin: setup.codeBin,
    remoteWebPort: setup.remoteWebPort,
    webToken: input.webToken,
    bridgeToken: input.bridgeToken,
    remoteDataDir,
  })

  const sshProcessArgs = [
    ...exec.args,
    "-o",
    "ExitOnForwardFailure=yes",
    "-L",
    `127.0.0.1:${localUpstreamPort}:127.0.0.1:${setup.remoteWebPort}`,
    "-R",
    `127.0.0.1:${setup.remoteBridgePort}:127.0.0.1:${input.localBridgePort}`,
    exec.host,
    `sh -c ${shellQuote(remoteCmd)}`,
  ]

  return new Promise<RemoteVsCodeServer>((resolve, reject) => {
    const spawnEnv = input.connection.controlPath ? { ...process.env, ...input.connection.askpassEnv } : process.env

    const child = spawn(exec.binary, sshProcessArgs, {
      env: spawnEnv,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    })

    let settled = false
    let exited = false
    let readyTriggered = false
    let output = ""

    const cleanup = () => {
      if (child.exitCode === null && !child.killed) {
        child.stdin?.end()
        child.kill("SIGTERM")
      }

      proxy.closeAll()
    }

    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      cleanup()
      const detail = output.trim().slice(-500)
      reject(new Error(detail || "Timed out waiting for remote VS Code serve-web to start"))
    }, REMOTE_SERVE_WEB_TIMEOUT_MS)

    const onChunk = (chunk: Buffer) => {
      const text = chunk.toString("utf8")
      output += text

      if (text.includes("Downloading server")) {
        input.onPhase("downloading")
      }

      if (settled || readyTriggered) return
      const match = output.match(/http:\/\/127\.0\.0\.1:\d+/)

      if (!match) return
      readyTriggered = true

      void waitForPortOpen(localUpstreamPort, () => exited || settled).then((opened) => {
        if (settled || exited) return

        if (!opened) {
          settled = true
          clearTimeout(timer)
          cleanup()
          reject(new Error("Remote VS Code tunnel port did not become reachable"))

          return
        }

        settled = true
        clearTimeout(timer)
        const server: RemoteVsCodeServer = input.connection.controlPath
          ? {
              serverKey: input.serverKey,
              origin: proxy.origin,
              token: input.webToken,
              home: setup.home,
              controlPath: input.connection.controlPath,
              child,
              proxy: proxy.server,
              dispose: cleanup,
            }
          : {
              serverKey: input.serverKey,
              origin: proxy.origin,
              token: input.webToken,
              home: setup.home,
              child,
              proxy: proxy.server,
              dispose: cleanup,
            }
        resolve(server)
      })
    }

    child.stdout?.on("data", onChunk)
    child.stderr?.on("data", onChunk)

    child.once("error", (error) => {
      exited = true
      clearTimeout(timer)

      if (!settled) {
        settled = true
        cleanup()
        reject(error)
      }
    })

    child.once("exit", (code) => {
      exited = true
      clearTimeout(timer)
      proxy.closeAll()
      input.onExit()

      if (!settled) {
        settled = true
        const detail = output.trim().slice(-500)
        reject(new Error(detail || `Remote VS Code SSH tunnel exited unexpectedly (code ${code ?? "unknown"})`))
      }
    })
  })
}
