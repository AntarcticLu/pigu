import fs from "node:fs"
import http from "node:http"
import os from "node:os"
import path from "node:path"
import { afterEach, beforeEach, describe, expect, test } from "bun:test"
import { SystemPart } from "@opencode/ai/effect"
import { Agent } from "@opencode/core/agent"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { VsCodePlugin } from "@opencode/core/plugin/vscode"
import { VsCodeBridgeClient } from "@opencode/core/plugin/vscode-bridge-client"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { ShellSelect } from "@opencode/core/shell/select"
import { Tool } from "@opencode/core/tool"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import { Model } from "@opencode/schema/model"
import { Swarm } from "@opencode/schema/swarm"
import { Effect, Exit, Layer } from "effect"
import { testEffect } from "../lib/effect"
import { makePluginTestLayer } from "./fixture"

const assertedPermissions: Permission.AssertInput[] = []
let blockNextShell = false
let blockNextRead = false

const testPermissionLayer = Layer.succeed(
  Permission.Service,
  Permission.Service.of({
    close: Effect.void,
    ask: (input) => Effect.succeed({ id: input.id ?? Permission.ID.create(), effect: "ask" }),
    assert: (input) => {
      assertedPermissions.push(input)

      if (blockNextShell && input.action === "shell") {
        blockNextShell = false

        return Effect.fail(
          new Permission.BlockedError({ rules: [], permission: "shell", resources: input.resources }),
        )
      }

      if (blockNextRead && input.action === "read") {
        blockNextRead = false

        return Effect.fail(
          new Permission.BlockedError({ rules: [], permission: "read", resources: input.resources }),
        )
      }

      return Effect.void
    },
    assertNotDenied: () => Effect.void,
    allows: () => Effect.succeed(false),
    reply: () => Effect.void,
    get: () => Effect.succeed(undefined),
    forSession: () => Effect.succeed([]),
    list: () => Effect.succeed([]),
  }),
)

const testShellSelectLayer = Layer.succeed(
  ShellSelect.Service,
  ShellSelect.Service.of({
    transform: () => Effect.succeed({ dispose: Effect.void }),
    reload: () => Effect.void,
    resolve: () => Effect.succeed("/bin/sh"),
    list: () => Effect.succeed([]),
  }),
)

const it = testEffect(Layer.merge(makePluginTestLayer(testPermissionLayer), testShellSelectLayer))

type MockBridge = {
  readonly origin: string
  readonly token: string
  readonly configPath: string
  readonly stateQueries: Array<{ readonly folder: string; readonly serverID: string | null }>
  readonly rpcLog: Array<{
    readonly directory: string
    readonly serverID?: string
    readonly command: Record<string, unknown>
    readonly autoOpen?: boolean
  }>
  setState: (state: VsCodeBridgeClient.StateResponse) => void
  close: () => Promise<void>
}

const bridges: MockBridge[] = []
let previousTestHome: string | undefined
let isolatedTestHome: string | undefined

beforeEach(() => {
  previousTestHome = process.env.OPENCODE_TEST_HOME
  isolatedTestHome = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-vscode-test-home-"))
  process.env.OPENCODE_TEST_HOME = isolatedTestHome
})

afterEach(async () => {
  while (bridges.length > 0) {
    const next = bridges.pop()

    if (next) await next.close()
  }

  if (previousTestHome === undefined) {
    delete process.env.OPENCODE_TEST_HOME
  }

  if (previousTestHome !== undefined) {
    process.env.OPENCODE_TEST_HOME = previousTestHome
  }

  if (isolatedTestHome && fs.existsSync(isolatedTestHome)) {
    fs.rmSync(isolatedTestHome, { recursive: true, force: true })
  }

  isolatedTestHome = undefined
})

async function startMockBridge(configPath: string, serverID?: string): Promise<MockBridge> {
  const token = "core-vscode-test-token"
  const stateQueries: MockBridge["stateQueries"] = []
  const rpcLog: MockBridge["rpcLog"] = []
  let currentState: VsCodeBridgeClient.StateResponse = { active: false, connected: false, state: null }

  const server = http.createServer((req, res) => {
    if (req.headers.authorization !== `Bearer ${token}`) {
      res.writeHead(403)
      res.end()

      return
    }

    const reqUrl = new URL(req.url ?? "/", "http://127.0.0.1")

    if (req.method === "GET" && reqUrl.pathname === "/__pigu_bridge/state") {
      stateQueries.push({
        folder: reqUrl.searchParams.get("folder") ?? "",
        serverID: reqUrl.searchParams.get("serverID"),
      })
      res.writeHead(200, { "Content-Type": "application/json" })
      res.end(JSON.stringify(currentState))

      return
    }

    if (req.method === "POST" && reqUrl.pathname === "/__pigu_bridge/rpc") {
      const chunks: Buffer[] = []
      req.on("data", (chunk: Buffer) => chunks.push(chunk))
      req.on("end", () => {
        const body = JSON.parse(Buffer.concat(chunks).toString("utf8")) as {
          directory: string
          serverID?: string
          command: Record<string, unknown>
          autoOpen?: boolean
        }
        rpcLog.push(body)

        if (body.command.type === "getState") {
          res.writeHead(200, { "Content-Type": "application/json" })
          res.end(
            JSON.stringify(
              currentState.active
                ? { ok: true, result: currentState.state }
                : { ok: false, error: "VS Code is not connected" },
            ),
          )

          return
        }

        res.writeHead(200, { "Content-Type": "application/json" })
        res.end(JSON.stringify({ ok: true, result: { echoed: body.command } }))
      })

      return
    }

    res.writeHead(404)
    res.end()
  })

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", () => resolve()))
  const addr = server.address()
  const port = addr && typeof addr === "object" ? addr.port : 0
  const origin = `http://127.0.0.1:${port}`

  fs.mkdirSync(path.dirname(configPath), { recursive: true })
  fs.writeFileSync(configPath, JSON.stringify({ origin, token, ...(serverID ? { serverID } : {}) }), "utf8")

  const bridge: MockBridge = {
    origin,
    token,
    configPath,
    stateQueries,
    rpcLog,
    setState: (next) => {
      currentState = next
    },
    close: () =>
      new Promise<void>((resolve) => {
        if (fs.existsSync(configPath)) fs.rmSync(configPath, { force: true })
        server.close(() => resolve())
      }),
  }

  bridges.push(bridge)

  return bridge
}

function makeContext(
  tools: Record<string, unknown> = {},
  sessionID: Session.ID = Session.ID.make("ses_vscode_test"),
): SessionHooks["context"] {
  return {
    sessionID,
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("test-model") }),
    system: [SystemPart.make("Agent prompt")],
    messages: [],
    tools: tools as SessionHooks["context"]["tools"],
    options: {},
  }
}

describe("VsCodeBridgeClient", () => {
  test("formats rich IDE context with relative paths, selection, diagnostics, and terminals", () => {
    const text = VsCodeBridgeClient.formatVsCodeContext(
      {
        folder: "/private/tmp/demo",
        activeFile: {
          path: "/private/tmp/demo/src/server.ts",
          languageId: "typescript",
          line: 12,
          column: 4,
          selection: { startLine: 10, endLine: 12, text: "export const ok = true" },
        },
        openTabs: ["/private/tmp/demo/src/server.ts", "/private/tmp/demo/hello.py"],
        diagnostics: [
          {
            path: "/private/tmp/demo/src/server.ts",
            line: 12,
            column: 14,
            severity: "error",
            message: "Type 'string' is not assignable to type 'number'",
            source: "ts",
          },
          {
            path: "/private/tmp/demo/hello.py",
            line: 3,
            column: 1,
            severity: "warning",
            message: "Unused import",
          },
        ],
        terminals: [{ name: "zsh", active: true }],
        updatedAt: 1,
      },
      "/tmp/demo",
    )

    expect(text).toContain("# Active VS Code Editor Context")
    expect(text).toContain("Active file: `src/server.ts` (line 12, col 4, typescript)")
    expect(text).toContain("Selected code (lines 10-12):")
    expect(text).toContain("export const ok = true")
    expect(text).toContain("Open tabs: `src/server.ts`, `hello.py`")
    expect(text).toContain("Diagnostics (1 errors, 1 warnings):")
    expect(text).toContain("`src/server.ts:12` [error] (ts): Type 'string' is not assignable to type 'number'")
    expect(text).toContain("`hello.py:3` [warning]: Unused import")
    expect(text).toContain("Open terminals: `zsh` (active)")
  })

  test("returns undefined gracefully when bridge config is absent or malformed", async () => {
    const missing = path.join(os.tmpdir(), `nonexistent-${crypto.randomUUID()}`, "bridge.json")
    expect(VsCodeBridgeClient.readBridgeConfig(missing)).toBeUndefined()
    expect(await VsCodeBridgeClient.fetchVsCodeState("/tmp", { configPath: missing })).toBeUndefined()
    const rpc = await VsCodeBridgeClient.callVsCodeRpc("/tmp", { type: "getState" }, { configPath: missing })
    expect(rpc.ok).toBe(false)

    const badDir = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bad-bridge-"))
    const badPath = path.join(badDir, "bridge.json")

    try {
      fs.writeFileSync(badPath, JSON.stringify({ origin: "not a url", token: "abc" }), "utf8")
      expect(VsCodeBridgeClient.readBridgeConfig(badPath)).toBeUndefined()

      fs.writeFileSync(badPath, JSON.stringify({ origin: "https://evil.example.com", token: "abc" }), "utf8")
      expect(VsCodeBridgeClient.readBridgeConfig(badPath)).toBeUndefined()
    } finally {
      fs.rmSync(badDir, { recursive: true, force: true })
    }
  })

  test("forwards remote serverID from bridge.json on both state queries and RPC calls", async () => {
    const cfgPath = path.join(os.tmpdir(), `pigu-remote-bridge-${crypto.randomUUID()}`, "bridge.json")
    const bridge = await startMockBridge(cfgPath, "ssh:gpu-node")

    try {
      await VsCodeBridgeClient.fetchVsCodeState("/home/al/app", { configPath: cfgPath })
      await VsCodeBridgeClient.callVsCodeRpc("/home/al/app", { type: "setTerminal", visible: true }, { configPath: cfgPath })

      expect(bridge.stateQueries).toEqual([{ folder: "/home/al/app", serverID: "ssh:gpu-node" }])
      expect(bridge.rpcLog.at(-1)?.serverID).toBe("ssh:gpu-node")
      expect(bridge.rpcLog.at(-1)?.directory).toBe("/home/al/app")
    } finally {
      fs.rmSync(path.dirname(cfgPath), { recursive: true, force: true })
    }
  })
})

describe("VsCodePlugin", () => {
  it.live("strips vscode tools when bridge.json is absent, and injects live IDE context when active", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const plugins = yield* Plugin.Service
      const pluginHost = yield* PluginHost.make(plugins, "test")
      yield* VsCodePlugin.Plugin.effect(pluginHost)

      const cfgPath = VsCodeBridgeClient.defaultBridgeConfigPath()
      if (fs.existsSync(cfgPath)) fs.rmSync(cfgPath, { force: true })

      // 1) Without bridge.json: vscode tools are stripped and no IDE context is injected
      const headlessCtx = makeContext({ vscode: {}, vscode_open_file: {}, read: {} })
      yield* hooks.trigger("session", "context", headlessCtx)
      expect(Object.keys(headlessCtx.tools)).toEqual(["read"])
      expect(headlessCtx.system).toHaveLength(1)

      // 2) With bridge.json but VS Code closed (active: false): tools stay available, no IDE context bloat
      const bridge = yield* Effect.promise(() => startMockBridge(cfgPath))
      const idleCtx = makeContext({ vscode: {}, read: {} })
      yield* hooks.trigger("session", "context", idleCtx)
      expect(Object.keys(idleCtx.tools)).toEqual(["vscode", "read"])
      expect(idleCtx.system).toHaveLength(1)

      // 3) With VS Code active: live IDE context is injected into system prompt
      bridge.setState({
        active: true,
        connected: true,
        state: {
          folder: pluginHost.location.directory,
          activeFile: {
            path: path.join(pluginHost.location.directory, "demo.py"),
            languageId: "python",
            line: 7,
            column: 1,
          },
          openTabs: [path.join(pluginHost.location.directory, "demo.py")],
          diagnostics: [
            {
              path: path.join(pluginHost.location.directory, "demo.py"),
              line: 7,
              column: 5,
              severity: "error",
              message: "Undefined variable 'x'",
            },
          ],
          terminals: [{ name: "Pigu", active: true }],
          updatedAt: Date.now(),
        },
      })

      const activeCtx = makeContext({ vscode: {}, read: {} })
      yield* hooks.trigger("session", "context", activeCtx)
      expect(activeCtx.system).toHaveLength(2)
      expect(activeCtx.system[1]?.text).toContain("Active file: `demo.py` (line 7, col 1, python)")
      expect(activeCtx.system[1]?.text).toContain("Undefined variable 'x'")
    }),
  )

  it.live("strips vscode tools and skips IDE context injection in SubAgent and Team Worker child sessions", () =>
    Effect.gen(function* () {
      const hooks = yield* PluginHooks.Service
      const plugins = yield* Plugin.Service
      const sessions = yield* Session.Service
      const pluginHost = yield* PluginHost.make(plugins, "test")
      yield* VsCodePlugin.Plugin.effect(pluginHost)

      const cfgPath = VsCodeBridgeClient.defaultBridgeConfigPath()
      const bridge = yield* Effect.promise(() => startMockBridge(cfgPath))

      bridge.setState({
        active: true,
        connected: true,
        state: {
          folder: pluginHost.location.directory,
          activeFile: {
            path: path.join(pluginHost.location.directory, "main.ts"),
            languageId: "typescript",
            line: 3,
            column: 1,
          },
          openTabs: [path.join(pluginHost.location.directory, "main.ts")],
          diagnostics: [],
          terminals: [],
          updatedAt: Date.now(),
        },
      })

      const root = yield* sessions.create({ location: pluginHost.location, title: "Supervisor / Leader" })
      const localChild = yield* sessions.create({ parentID: root.id, title: "SubAgent / Worker" })
      const remoteSubagent = yield* sessions.create({
        location: pluginHost.location,
        title: "Remote SubAgent",
        metadata: { piguRemoteSubagent: true },
      })
      const remoteWorker = yield* sessions.create({
        location: pluginHost.location,
        title: "Remote Team Worker",
        metadata: { [Swarm.SWARM_ROLE_METADATA_KEY]: "worker" },
      })

      // Top-level root session keeps vscode tools and gets live IDE context
      const rootCtx = makeContext({ vscode: {}, vscode_open_file: {}, read: {} }, root.id)
      yield* hooks.trigger("session", "context", rootCtx)
      expect(Object.keys(rootCtx.tools)).toEqual(["vscode", "vscode_open_file", "read"])
      expect(rootCtx.system).toHaveLength(2)

      // Local child (SubAgent or local Team Worker) has vscode tools stripped and receives no IDE context
      const childCtx = makeContext({ vscode: {}, vscode_open_file: {}, read: {} }, localChild.id)
      yield* hooks.trigger("session", "context", childCtx)
      expect(Object.keys(childCtx.tools)).toEqual(["read"])
      expect(childCtx.system).toHaveLength(1)

      // Remote SSH SubAgent has vscode tools stripped and receives no IDE context
      const remoteSubCtx = makeContext({ vscode: {}, vscode_open_file: {}, read: {} }, remoteSubagent.id)
      yield* hooks.trigger("session", "context", remoteSubCtx)
      expect(Object.keys(remoteSubCtx.tools)).toEqual(["read"])
      expect(remoteSubCtx.system).toHaveLength(1)

      // Remote SSH Team Worker has vscode tools stripped and receives no IDE context
      const remoteWorkerCtx = makeContext({ vscode: {}, vscode_open_file: {}, read: {} }, remoteWorker.id)
      yield* hooks.trigger("session", "context", remoteWorkerCtx)
      expect(Object.keys(remoteWorkerCtx.tools)).toEqual(["read"])
      expect(remoteWorkerCtx.system).toHaveLength(1)
    }),
  )

  it.live("registers and executes vscode.* tools over the bridge", () =>
    Effect.gen(function* () {
      const plugins = yield* Plugin.Service
      const toolService = yield* Tool.Service
      const pluginHost = yield* PluginHost.make(plugins, "test")
      yield* VsCodePlugin.Plugin.effect(pluginHost)

      const cfgPath = VsCodeBridgeClient.defaultBridgeConfigPath()
      const bridge = yield* Effect.promise(() => startMockBridge(cfgPath))
      const registered = yield* toolService.list()
      const vscodeTools = registered.filter((item) => item.options?.namespace === "vscode")
      const names = vscodeTools.map((item) => item.name)

      expect(names).toEqual(["open_file", "open_diff", "set_sidebar", "set_terminal", "run_in_terminal", "get_state"])
      expect(vscodeTools.every((item) => item.options?.codemode === false)).toBe(true)

      const toolCtx = {
        sessionID: Session.ID.make("ses_vscode_exec"),
        messageID: "msg_1",
        callID: "call_1",
        agent: Agent.ID.make("build"),
        abort: new AbortController().signal,
      }

      const byName = (name: string) => vscodeTools.find((t) => t.name === name)!

      assertedPermissions.length = 0
      const openRes = yield* byName("open_file").execute({ path: "hello.py", line: 5, reveal: true }, toolCtx as never)
      expect(openRes.content).toContain("hello.py")
      expect(assertedPermissions.some((item) => item.action === "read")).toBe(true)
      expect(bridge.rpcLog.at(-1)?.command).toMatchObject({ type: "openFile", line: 5, reveal: true })
      expect(bridge.rpcLog.at(-1)?.autoOpen).toBe(true)

      // Verify read permission denial blocks open_file before reaching the bridge
      const beforeReadBlocked = bridge.rpcLog.length
      blockNextRead = true
      const readDenied = yield* byName("open_file").execute({ path: ".env" }, toolCtx as never).pipe(Effect.exit)
      expect(Exit.isFailure(readDenied)).toBe(true)
      expect(bridge.rpcLog.length).toBe(beforeReadBlocked)

      const diffRes = yield* byName("open_diff").execute({ path: "hello.py" }, toolCtx as never)
      expect(diffRes.content).toContain("Git diff")
      expect(bridge.rpcLog.at(-1)?.command).toMatchObject({ type: "openDiff" })

      yield* byName("set_sidebar").execute({ visible: true, revealPath: "hello.py" }, toolCtx as never)
      expect(bridge.rpcLog.at(-1)?.command).toMatchObject({ type: "setSidebar", visible: true })

      yield* byName("set_terminal").execute({ visible: true }, toolCtx as never)
      expect(bridge.rpcLog.at(-1)?.command).toEqual({ type: "setTerminal", visible: true })

      const stateRes = yield* byName("get_state").execute({}, toolCtx as never)
      expect(stateRes.output).toMatchObject({ active: false })

      assertedPermissions.length = 0
      yield* byName("run_in_terminal").execute({ command: "echo hello", name: "Pigu" }, toolCtx as never)
      expect(assertedPermissions.some((item) => item.action === "shell")).toBe(true)
      expect(bridge.rpcLog.at(-1)?.command).toMatchObject({
        type: "runInTerminal",
        command: "echo hello",
        name: "Pigu",
      })

      // Verify unsafe terminal control characters are rejected before reaching the bridge
      const beforeCtrlBlocked = bridge.rpcLog.length
      const ctrlDenied = yield* byName("run_in_terminal")
        .execute({ command: "echo hi\u0003rm -rf /" }, toolCtx as never)
        .pipe(Effect.exit)
      expect(Exit.isFailure(ctrlDenied)).toBe(true)
      expect(bridge.rpcLog.length).toBe(beforeCtrlBlocked)

      // Verify shell permission denial blocks execution before reaching the bridge
      const beforeBlockedCount = bridge.rpcLog.length
      blockNextShell = true
      const denied = yield* byName("run_in_terminal").execute({ command: "rm -rf /tmp/demo" }, toolCtx as never).pipe(Effect.exit)
      expect(Exit.isFailure(denied)).toBe(true)
      expect(bridge.rpcLog.length).toBe(beforeBlockedCount)

      // Verify delegated child sessions are blocked at execute time as defense-in-depth
      const sessions = yield* Session.Service
      const root = yield* sessions.create({ location: pluginHost.location, title: "Root" })
      const child = yield* sessions.create({ parentID: root.id, title: "Child" })
      const childBlocked = yield* byName("get_state")
        .execute({}, { ...toolCtx, sessionID: child.id } as never)
        .pipe(Effect.exit)
      expect(Exit.isFailure(childBlocked)).toBe(true)
    }),
  )
})
