import fs from "node:fs"
import http from "node:http"
import os from "node:os"
import path from "node:path"
import { afterEach, describe, expect, test } from "bun:test"
import { Option, Schema } from "effect"
import { createBridgeHub } from "./bridge-hub"

const BoundAddress = Schema.Struct({ port: Schema.Number })

const decodeBoundAddress = Schema.decodeUnknownOption(BoundAddress)

type TestServer = {
  readonly origin: string
  readonly token: string
  readonly hub: ReturnType<typeof createBridgeHub>
  readonly close: () => Promise<void>
}

const servers: TestServer[] = []

function httpRequest(
  urlStr: string,
  options?: {
    readonly method?: "GET" | "POST"
    readonly headers?: Record<string, string>
    readonly body?: string
  },
): Promise<{ readonly status: number; readonly body: string }> {
  return new Promise((resolve, reject) => {
    const req = http.request(
      urlStr,
      {
        method: options?.method ?? "GET",
        headers: options?.headers,
      },
      (res) => {
        const chunks: Buffer[] = []
        res.on("data", (chunk: Buffer) => chunks.push(chunk))
        res.on("end", () => {
          resolve({
            status: res.statusCode ?? 0,
            body: Buffer.concat(chunks).toString("utf8"),
          })
        })
      },
    )

    req.on("error", reject)

    if (options?.body) req.write(options.body)
    req.end()
  })
}

async function startTestHub(options?: {
  readonly onActivate?: (dir: string, serverID?: string) => void
  readonly isFolderOpen?: (folderKey: string) => boolean
  readonly pollTimeoutMs?: number
}): Promise<TestServer> {
  const token = "test-secret-token"

  const hub = createBridgeHub({
    token,
    onActivate: options?.onActivate,
    isFolderOpen: options?.isFolderOpen,
    pollTimeoutMs: options?.pollTimeoutMs ?? 5_000,
  })

  const server = http.createServer((req, res) => {
    if (!hub.handleHttp(req, res)) {
      res.writeHead(404)
      res.end()
    }
  })

  await new Promise<void>((resolve) => {
    server.listen(0, "127.0.0.1", () => resolve())
  })

  const addr = decodeBoundAddress(server.address())
  const port = Option.isSome(addr) ? addr.value.port : 0
  const origin = `http://127.0.0.1:${port}`

  const entry: TestServer = {
    origin,
    token,
    hub,
    close: () =>
      new Promise<void>((resolve) => {
        hub.dispose()
        server.close(() => resolve())
      }),
  }

  servers.push(entry)

  return entry
}

afterEach(async () => {
  while (servers.length > 0) {
    const next = servers.pop()

    if (next) await next.close()
  }
})

describe("createBridgeHub", () => {
  test("rejects unauthorized requests on all bridge routes", async () => {
    const { origin } = await startTestHub()

    const pollRes = await httpRequest(`${origin}/__pigu_bridge/poll?token=wrong&folder=/tmp`)

    const stateRes = await httpRequest(`${origin}/__pigu_bridge/state?folder=/tmp`, {
      headers: { Authorization: "Bearer wrong" },
    })

    const rpcRes = await httpRequest(`${origin}/__pigu_bridge/rpc`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ directory: "/tmp", command: { type: "getState" } }),
    })

    expect(pollRes.status).toBe(403)
    expect(stateRes.status).toBe(403)
    expect(rpcRes.status).toBe(403)
  })

  test("executes bidirectional RPC round-trip between AI caller and polling extension", async () => {
    const { origin, token } = await startTestHub()
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-hub-"))

    try {
      const pollPromise = httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}`,
      )

      const deadline = Date.now() + 2_000

      while (Date.now() < deadline) {
        const probeRes = await httpRequest(`${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}`, {
          headers: { Authorization: `Bearer ${token}` },
        })

        if (JSON.parse(probeRes.body).connected) break
        await Bun.sleep(10)
      }

      const rpcPromise = httpRequest(`${origin}/__pigu_bridge/rpc`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/json",
        },
        body: JSON.stringify({
          directory: folder,
          command: { type: "openFile", path: path.join(folder, "hello.py"), line: 12 },
        }),
      })

      const polledRes = await pollPromise
      expect(polledRes.status).toBe(200)
      const polled = JSON.parse(polledRes.body)
      expect(polled.commands).toHaveLength(1)
      expect(polled.commands[0].type).toBe("openFile")
      expect(polled.commands[0].line).toBe(12)
      const id = String(polled.commands[0].id)

      const replyRes = await httpRequest(`${origin}/__pigu_bridge/reply?token=${token}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id, ok: true, result: { path: path.join(folder, "hello.py"), line: 12 } }),
      })

      expect(replyRes.status).toBe(200)

      const rpcRes = await rpcPromise
      expect(JSON.parse(rpcRes.body)).toEqual({
        ok: true,
        result: { path: path.join(folder, "hello.py"), line: 12 },
      })
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("auto-activates VS Code when disconnected and delivers queued RPC once extension connects", async () => {
    const activated: string[] = []
    const { origin, token } = await startTestHub({ onActivate: (dir) => activated.push(dir) })
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-auto-"))

    try {
      const fastFailRes = await httpRequest(`${origin}/__pigu_bridge/rpc`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({
          directory: folder,
          command: { type: "setSidebar", visible: true },
          autoOpen: false,
        }),
      })

      expect(JSON.parse(fastFailRes.body).ok).toBe(false)
      expect(activated).toHaveLength(0)

      const rpcPromise = httpRequest(`${origin}/__pigu_bridge/rpc`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({
          directory: folder,
          command: { type: "runInTerminal", command: "bun dev", name: "Dev" },
          autoOpen: true,
          timeoutMs: 5_000,
        }),
      })

      const deadline = Date.now() + 2_000

      while (activated.length === 0 && Date.now() < deadline) {
        await Bun.sleep(10)
      }

      expect(activated).toEqual([folder])

      const polledRes = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}`,
      )

      const polled = JSON.parse(polledRes.body)
      expect(polled.commands).toHaveLength(1)
      expect(polled.commands[0].type).toBe("runInTerminal")
      expect(polled.commands[0].command).toBe("bun dev")

      await httpRequest(`${origin}/__pigu_bridge/reply?token=${token}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id: polled.commands[0].id, ok: true, result: { terminal: "Dev", shown: true } }),
      })

      const rpcRes = await rpcPromise
      expect(JSON.parse(rpcRes.body)).toEqual({ ok: true, result: { terminal: "Dev", shown: true } })
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("stores pushed IDE state snapshots and clears them on markFolderClosed", async () => {
    const { origin, token, hub } = await startTestHub()
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-state-"))

    try {
      const snapshot = {
        folder,
        activeFile: {
          path: path.join(folder, "server.ts"),
          languageId: "typescript",
          line: 14,
          column: 5,
          selection: { startLine: 12, endLine: 15, text: "const x = 1" },
        },
        openTabs: [path.join(folder, "server.ts"), path.join(folder, "hello.py")],
        diagnostics: [
          {
            path: path.join(folder, "server.ts"),
            line: 14,
            column: 7,
            severity: "error" as const,
            message: "Cannot find name 'foo'",
            source: "ts",
          },
        ],
        terminals: [{ name: "zsh", active: true }],
        updatedAt: Date.now(),
      }

      const postRes = await httpRequest(`${origin}/__pigu_bridge/state?token=${token}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(snapshot),
      })

      expect(postRes.status).toBe(200)

      const fetchedRes = await httpRequest(`${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}`, {
        headers: { Authorization: `Bearer ${token}` },
      })

      const fetched = JSON.parse(fetchedRes.body)
      expect(fetched.active).toBe(true)
      expect(fetched.connected).toBe(true)
      expect(fetched.state.activeFile.line).toBe(14)
      expect(fetched.state.diagnostics).toHaveLength(1)

      hub.markFolderClosed(folder)

      const afterCloseRes = await httpRequest(`${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}`, {
        headers: { Authorization: `Bearer ${token}` },
      })

      expect(JSON.parse(afterCloseRes.body)).toEqual({ active: false, connected: false, state: null })
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("returns clean timeout error when extension does not reply in time", async () => {
    const { origin, token, hub } = await startTestHub()
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-timeout-"))

    try {
      await httpRequest(`${origin}/__pigu_bridge/state?token=${token}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          folder,
          openTabs: [],
          diagnostics: [],
          terminals: [],
          updatedAt: Date.now(),
        }),
      })

      const result = await hub.execute(folder, { type: "getState" }, { timeoutMs: 80 })
      expect(result.ok).toBe(false)

      if (!result.ok) {
        expect(result.error).toContain("Timed out")
      }
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("ignores orphaned grace-period pollers when no VS Code tab is open and triggers autoOpen cleanly", async () => {
    let viewOpen = false
    const activated: string[] = []

    const { origin, token } = await startTestHub({
      onActivate: (dir) => {
        activated.push(dir)
        viewOpen = true
      },
      isFolderOpen: () => viewOpen,
    })

    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-grace-"))

    try {
      // Orphaned extension host polls while tab is closed -> gets 204 and does NOT mark connected
      const orphanPoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}`,
      )

      expect(orphanPoll.status).toBe(204)

      const stateClosed = await httpRequest(`${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}`, {
        headers: { Authorization: `Bearer ${token}` },
      })

      expect(JSON.parse(stateClosed.body)).toEqual({ active: false, connected: false, state: null })

      // AI RPC with autoOpen=true triggers activation even after orphaned poll
      const rpcPromise = httpRequest(`${origin}/__pigu_bridge/rpc`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({
          directory: folder,
          command: { type: "openFile", path: path.join(folder, "a.py") },
          autoOpen: true,
          timeoutMs: 4_000,
        }),
      })

      const deadline = Date.now() + 2_000

      while (activated.length === 0 && Date.now() < deadline) {
        await Bun.sleep(10)
      }

      expect(activated).toEqual([folder])

      // Now that viewOpen=true, extension receives queued command and replies
      const livePoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}`,
      )

      expect(livePoll.status).toBe(200)
      const polled = JSON.parse(livePoll.body)

      await httpRequest(`${origin}/__pigu_bridge/reply?token=${token}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id: polled.commands[0].id, ok: true, result: { opened: true } }),
      })

      const rpcRes = await rpcPromise
      expect(JSON.parse(rpcRes.body)).toEqual({ ok: true, result: { opened: true } })
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("revokes zombie extension host with 410 on close/reopen so it cannot steal autoOpen RPC", async () => {
    let viewOpen = true
    const activated: string[] = []
    let hubRef: ReturnType<typeof createBridgeHub> | undefined

    const { origin, token, hub } = await startTestHub({
      onActivate: (dir) => {
        activated.push(dir)
        hubRef?.markFolderOpening(dir)
        viewOpen = true
      },
      isFolderOpen: () => viewOpen,
    })

    hubRef = hub

    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-zombie-"))

    try {
      const oldActivatedAt = Date.now() - 5_000
      const oldClient = "ext-host-old"

      // 1. Old extension host connects while tab #1 is open
      const oldLongPoll = httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}&clientId=${oldClient}&activatedAt=${oldActivatedAt}`,
      )

      const connectDeadline = Date.now() + 2_000

      while (Date.now() < connectDeadline) {
        const probe = await httpRequest(`${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}`, {
          headers: { Authorization: `Bearer ${token}` },
        })

        if (JSON.parse(probe.body).connected) break
        await Bun.sleep(10)
      }

      // 2. Tab #1 closes -> active long-poll immediately receives 410 Gone
      viewOpen = false
      hub.markFolderClosed(folder)

      const kickedRes = await oldLongPoll
      expect(kickedRes.status).toBe(410)

      // 3. AI sends autoOpen RPC -> renderer reopens tab #2 (markFolderOpening + viewOpen=true)
      const rpcPromise = httpRequest(`${origin}/__pigu_bridge/rpc`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({
          directory: folder,
          command: { type: "openFile", path: path.join(folder, "hello.py"), line: 5 },
          autoOpen: true,
          timeoutMs: 4_000,
        }),
      })

      const actDeadline = Date.now() + 2_000

      while (activated.length === 0 && Date.now() < actDeadline) {
        await Bun.sleep(10)
      }

      expect(activated).toEqual([folder])

      // 4. Even after viewOpen=true, zombie extension host polling or pushing state STILL gets 410 and CANNOT steal the queued RPC
      const zombiePoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}&clientId=${oldClient}&activatedAt=${oldActivatedAt}`,
      )

      expect(zombiePoll.status).toBe(410)

      const unstartedZombiePoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}&clientId=ext-host-stale&activatedAt=${oldActivatedAt}`,
      )

      expect(unstartedZombiePoll.status).toBe(410)

      const zombieState = await httpRequest(
        `${origin}/__pigu_bridge/state?token=${token}&clientId=${oldClient}&activatedAt=${oldActivatedAt}`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            folder,
            openTabs: [],
            diagnostics: [],
            terminals: [],
            updatedAt: Date.now(),
          }),
        },
      )

      expect(zombieState.status).toBe(410)

      // 5. New extension host for tab #2 activates and polls -> receives the intact queued RPC and replies cleanly
      const newActivatedAt = Date.now() + 10

      const freshPoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}&clientId=ext-host-new&activatedAt=${newActivatedAt}`,
      )

      expect(freshPoll.status).toBe(200)
      const polled = JSON.parse(freshPoll.body)
      expect(polled.commands).toHaveLength(1)
      expect(polled.commands[0].type).toBe("openFile")
      expect(polled.commands[0].line).toBe(5)

      await httpRequest(`${origin}/__pigu_bridge/reply?token=${token}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          id: polled.commands[0].id,
          ok: true,
          result: { path: path.join(folder, "hello.py"), line: 5 },
        }),
      })

      const rpcRes = await rpcPromise
      expect(JSON.parse(rpcRes.body)).toEqual({
        ok: true,
        result: { path: path.join(folder, "hello.py"), line: 5 },
      })
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("isolates identical workspace paths across local and remote SSH servers simultaneously", async () => {
    const activated: Array<{ readonly directory: string; readonly serverID?: string }> = []
    const openScopes = new Set<string>()
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-multi-"))
    const remoteServerID = "ssh:gpu-box"

    const { origin, token, hub } = await startTestHub({
      onActivate: (dir, serverID) => {
        activated.push(serverID ? { directory: dir, serverID } : { directory: dir })
        openScopes.add(serverID ?? "local")
      },
      isFolderOpen: (scopeKey) => {
        if (scopeKey.startsWith(`${remoteServerID}\u0000`)) return openScopes.has(remoteServerID)

        return openScopes.has("local")
      },
    })

    try {
      openScopes.add("local")
      openScopes.add(remoteServerID)

      // 1. Both local and remote push state for the EXACT same path string
      const localStatePost = await httpRequest(
        `${origin}/__pigu_bridge/state?token=${token}&clientId=local-ext&activatedAt=${Date.now()}`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            folder,
            activeFile: { path: path.join(folder, "local.ts"), line: 2, column: 1 },
            openTabs: [path.join(folder, "local.ts")],
            diagnostics: [],
            terminals: [{ name: "local-zsh", active: true }],
            updatedAt: Date.now(),
          }),
        },
      )

      const remoteStatePost = await httpRequest(
        `${origin}/__pigu_bridge/state?token=${token}&serverID=${encodeURIComponent(remoteServerID)}&clientId=remote-ext&activatedAt=${Date.now()}`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            folder,
            activeFile: { path: `${folder}/remote.py`, line: 9, column: 1 },
            openTabs: [`${folder}/remote.py`],
            diagnostics: [],
            terminals: [{ name: "gpu-bash", active: true }],
            updatedAt: Date.now(),
          }),
        },
      )

      expect(localStatePost.status).toBe(200)
      expect(remoteStatePost.status).toBe(200)

      // 2. Queries return completely isolated snapshots
      const localFetched = JSON.parse(
        (
          await httpRequest(`${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}`, {
            headers: { Authorization: `Bearer ${token}` },
          })
        ).body,
      )

      const remoteFetched = JSON.parse(
        (
          await httpRequest(
            `${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}&serverID=${encodeURIComponent(remoteServerID)}`,
            { headers: { Authorization: `Bearer ${token}` } },
          )
        ).body,
      )

      expect(localFetched.state.activeFile.path).toContain("local.ts")
      expect(remoteFetched.state.activeFile.path).toContain("remote.py")

      // 3. Closing remote tab revokes remote client with 410 without disturbing local state
      openScopes.delete(remoteServerID)
      hub.markFolderClosed(folder, remoteServerID)

      const remoteAfterClose = JSON.parse(
        (
          await httpRequest(
            `${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}&serverID=${encodeURIComponent(remoteServerID)}`,
            { headers: { Authorization: `Bearer ${token}` } },
          )
        ).body,
      )

      const localStillAlive = JSON.parse(
        (
          await httpRequest(`${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}`, {
            headers: { Authorization: `Bearer ${token}` },
          })
        ).body,
      )

      expect(remoteAfterClose).toEqual({ active: false, connected: false, state: null })
      expect(localStillAlive.active).toBe(true)
      expect(localStillAlive.state.activeFile.path).toContain("local.ts")

      // 4. Remote autoOpen RPC carries serverID cleanly into onActivate
      const remoteRpc = httpRequest(`${origin}/__pigu_bridge/rpc`, {
        method: "POST",
        headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
        body: JSON.stringify({
          directory: folder,
          serverID: remoteServerID,
          command: { type: "openFile", path: `${folder}/remote.py`, line: 4 },
          autoOpen: true,
          timeoutMs: 4_000,
        }),
      })

      const deadline = Date.now() + 2_000

      while (activated.length === 0 && Date.now() < deadline) {
        await Bun.sleep(10)
      }

      expect(activated).toEqual([{ directory: folder, serverID: remoteServerID }])

      const remotePoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}&serverID=${encodeURIComponent(remoteServerID)}&clientId=remote-ext-2&activatedAt=${Date.now() + 10}`,
      )

      expect(remotePoll.status).toBe(200)
      const polled = JSON.parse(remotePoll.body)

      await httpRequest(`${origin}/__pigu_bridge/reply?token=${token}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id: polled.commands[0].id, ok: true, result: { opened: "remote" } }),
      })

      expect(JSON.parse((await remoteRpc).body)).toEqual({ ok: true, result: { opened: "remote" } })
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("enforces per-server scoped bridge tokens so remote SSH tokens cannot access local or other servers", async () => {
    const { origin, token, hub } = await startTestHub()
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-scope-"))
    const tokenA = "scoped-token-gpu-a"
    const tokenB = "scoped-token-cpu-b"
    hub.registerServerToken("ssh:gpu-a", tokenA)
    hub.registerServerToken("ssh:cpu-b", tokenB)

    try {
      // Remote token A cannot access local (no serverID) or ssh:cpu-b
      const localRpc = await httpRequest(`${origin}/__pigu_bridge/rpc`, {
        method: "POST",
        headers: { Authorization: `Bearer ${tokenA}`, "Content-Type": "application/json" },
        body: JSON.stringify({ directory: folder, command: { type: "getState" } }),
      })
      expect(localRpc.status).toBe(403)

      const crossServerState = await httpRequest(
        `${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}&serverID=${encodeURIComponent("ssh:cpu-b")}`,
        { headers: { Authorization: `Bearer ${tokenA}` } },
      )
      expect(crossServerState.status).toBe(403)

      const crossServerPoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${tokenA}&folder=${encodeURIComponent(folder)}&serverID=${encodeURIComponent("ssh:cpu-b")}`,
      )
      expect(crossServerPoll.status).toBe(403)

      // Remote token A succeeds on its own serverID (ssh:gpu-a)
      const ownState = await httpRequest(
        `${origin}/__pigu_bridge/state?token=${tokenA}&serverID=${encodeURIComponent("ssh:gpu-a")}`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            folder,
            openTabs: [`${folder}/train.py`],
            diagnostics: [],
            terminals: [],
            updatedAt: Date.now(),
          }),
        },
      )
      expect(ownState.status).toBe(200)

      // Local master token can still query ssh:gpu-a state
      const masterQuery = await httpRequest(
        `${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}&serverID=${encodeURIComponent("ssh:gpu-a")}`,
        { headers: { Authorization: `Bearer ${token}` } },
      )
      expect(masterQuery.status).toBe(200)
      expect(JSON.parse(masterQuery.body).state.openTabs).toEqual([`${folder}/train.py`])

      // After revoking token A, even its own serverID returns 403
      hub.revokeServerToken("ssh:gpu-a")
      const revokedState = await httpRequest(
        `${origin}/__pigu_bridge/state?folder=${encodeURIComponent(folder)}&serverID=${encodeURIComponent("ssh:gpu-a")}`,
        { headers: { Authorization: `Bearer ${tokenA}` } },
      )
      expect(revokedState.status).toBe(403)
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("handles remote clock skew via ageMs and does not revoke clientId on early empty folder polls", async () => {
    const { origin, token, hub } = await startTestHub({ pollTimeoutMs: 1_500 })
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-skew-"))

    try {
      hub.markFolderOpening(folder)

      // Early poll before workspaceFolders populates sends folder="" -> 204 without revoking clientId
      const emptyPoll = await httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=&clientId=skew-client&ageMs=10&activatedAt=${Date.now() - 600_000}`,
      )
      expect(emptyPoll.status).toBe(204)

      // Remote clock is 10 minutes behind (activatedAt is way earlier), but ageMs=15 proves it activated AFTER markFolderOpening
      const statePost = await httpRequest(
        `${origin}/__pigu_bridge/state?token=${token}&clientId=skew-client&ageMs=15&activatedAt=${Date.now() - 600_000}`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            folder,
            openTabs: [],
            diagnostics: [],
            terminals: [],
            updatedAt: Date.now() - 600_000,
          }),
        },
      )
      expect(statePost.status).toBe(200)
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })

  test("supports concurrent pollers on the same folder without thrashing and prunes timed-out RPC commands", async () => {
    const { origin, token, hub } = await startTestHub({ pollTimeoutMs: 300 })
    const folder = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-bridge-multi-waiter-"))

    try {
      // 1. Timed-out RPC command is pruned from the queue so a later poller does not receive stale commands
      const timedOut = await hub.execute(
        folder,
        { type: "openFile", path: path.join(folder, "stale.ts") },
        { autoOpen: true, timeoutMs: 50 },
      )
      expect(timedOut.ok).toBe(false)

      // 2. Two tabs sharing the same folder long-poll concurrently; neither is kicked out with immediate 204
      const started = Date.now()
      const poll1 = httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}&clientId=tab-1&ageMs=5`,
      )
      const poll2 = httpRequest(
        `${origin}/__pigu_bridge/poll?token=${token}&folder=${encodeURIComponent(folder)}&clientId=tab-2&ageMs=5`,
      )

      // Wait briefly to verify both remain parked (no stale command delivered and no immediate kick)
      await Bun.sleep(100)

      // Deliver one fresh command: one waiter receives it, the other stays parked until pollTimeoutMs
      const delivered = hub.tryDeliverNow(folder, [{ type: "setTheme", theme: "dark" }])
      expect(delivered).toBe(true)

      const [res1, res2] = await Promise.all([poll1, poll2])
      const statuses = [res1.status, res2.status].sort()
      expect(statuses).toEqual([200, 204])
      const winner = res1.status === 200 ? res1 : res2
      const polled = JSON.parse(winner.body)
      expect(polled.commands).toHaveLength(1)
      expect(polled.commands[0].type).toBe("setTheme")
      // Loser waited until pollTimeoutMs (~300ms) rather than thrashing at 0ms
      expect(Date.now() - started).toBeGreaterThanOrEqual(220)
    } finally {
      fs.rmSync(folder, { recursive: true, force: true })
    }
  })
})
