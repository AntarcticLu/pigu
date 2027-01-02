import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { createHash } from "node:crypto"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import os from "node:os"
import path from "node:path"

import { attachmentFromFile, ensurePiguBinary, isJsonObject, Pigu } from "../src/index.js"

const repoRoot = path.resolve(import.meta.dir, "../../..")
const piguBin = process.env.PIGU_BIN ?? path.join(repoRoot, "target", "debug", process.platform === "win32" ? "pigu.exe" : "pigu")

interface CapturedChatRequest {
  readonly messages: ReadonlyArray<{ readonly role: string; readonly content?: unknown }>
  readonly tools?: ReadonlyArray<{ readonly function?: { readonly name?: string } }>
  readonly response_format?: Record<string, unknown>
  readonly reasoning_effort?: string
}

function startMockOpenAiServer() {
  const captured: CapturedChatRequest[] = []

  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url)
      if (url.pathname !== "/v1/chat/completions") {
        return new Response("Not Found", { status: 404 })
      }
      const body = (await req.json()) as CapturedChatRequest
      captured.push(body)

      const toolMsg = body.messages.find((m) => m.role === "tool")
      const hasLookupTool = body.tools?.some((t) => t.function?.name === "lookup_order") ?? false

      if (!toolMsg && hasLookupTool) {
        const sse = [
          `data: ${JSON.stringify({
            id: "cmpl-tool-1",
            object: "chat.completion.chunk",
            choices: [
              {
                index: 0,
                delta: {
                  role: "assistant",
                  tool_calls: [
                    {
                      index: 0,
                      id: "call_mock_1",
                      type: "function",
                      function: {
                        name: "lookup_order",
                        arguments: JSON.stringify({ orderId: "ORD-777" }),
                      },
                    },
                  ],
                },
                finish_reason: null,
              },
            ],
          })}`,
          `data: ${JSON.stringify({
            id: "cmpl-tool-1",
            object: "chat.completion.chunk",
            choices: [{ index: 0, delta: {}, finish_reason: "tool_calls" }],
          })}`,
          "data: [DONE]",
          "",
        ].join("\n\n")
        return new Response(sse, { headers: { "Content-Type": "text/event-stream" } })
      }

      const systemText = body.messages
        .filter((m) => m.role === "system")
        .map((m) => (typeof m.content === "string" ? m.content : JSON.stringify(m.content)))
        .join("\n")
      const toolOutput = toolMsg ? String(toolMsg.content ?? "") : "no-tool"
      const hasJsonFormat = body.response_format?.type === "json_schema" || body.response_format?.type === "json_object"
      const toolNames = (body.tools ?? []).map((t) => t.function?.name ?? "").filter(Boolean)
      const userHasImage = body.messages.some(
        (m) =>
          m.role === "user" &&
          Array.isArray(m.content) &&
          m.content.some((part) => typeof part === "object" && part !== null && (part as Record<string, unknown>).type === "image_url"),
      )
      const replyText = hasJsonFormat
        ? JSON.stringify({
            ok: true,
            hasBash: toolNames.includes("bash"),
            hasCustomTool: toolNames.includes("lookup_order"),
            hasImage: userHasImage,
            hasAliceMem: systemText.includes("ALICE-SECRET-PREF"),
            hasBobMem: systemText.includes("BOB-SECRET-PREF"),
          })
        : toolMsg
          ? `TS-KERNEL-OK | tool=${toolOutput} | hasPersona=${String(systemText.includes("Order SRE"))}`
          : `DIRECT-OK | hasSystem=${String(systemText.includes("Always greet politely"))}`

      const sse = [
        `data: ${JSON.stringify({
          id: "cmpl-final",
          object: "chat.completion.chunk",
          choices: [{ index: 0, delta: { role: "assistant", content: replyText }, finish_reason: null }],
        })}`,
        `data: ${JSON.stringify({
          id: "cmpl-final",
          object: "chat.completion.chunk",
          choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
          usage: { prompt_tokens: 120, completion_tokens: 30, total_tokens: 150 },
        })}`,
        "data: [DONE]",
        "",
      ].join("\n\n")
      return new Response(sse, { headers: { "Content-Type": "text/event-stream" } })
    },
  })

  return {
    baseUrl: `http://127.0.0.1:${server.port}/v1`,
    captured,
    stop: () => server.stop(true),
  }
}

function writeMockConfig(configDir: string, baseUrl: string) {
  writeFileSync(
    path.join(configDir, "pigu.json"),
    JSON.stringify({
      model: "mockllm/mock-chat",
      provider: {
        mockllm: {
          options: {
            baseURL: baseUrl,
            apiKey: "test-key",
          },
          models: {
            "mock-chat": { name: "Mock Chat" },
          },
        },
      },
    }),
    "utf8",
  )
}

describe("@pigu/sdk end-to-end against pure-Rust pigu kernel", () => {
  let mock: ReturnType<typeof startMockOpenAiServer>
  let tmpRoot: string
  let configDir: string

  beforeAll(() => {
    mock = startMockOpenAiServer()
    tmpRoot = mkdtempSync(path.join(os.tmpdir(), "pigu-sdk-ts-"))
    configDir = path.join(tmpRoot, "config")
    Bun.spawnSync(["mkdir", "-p", configDir])
    writeMockConfig(configDir, mock.baseUrl)
  })

  afterAll(() => {
    mock.stop()
    rmSync(tmpRoot, { recursive: true, force: true })
  })

  test("HTTP/SSE Pigu.spawn: OpenAPI, custom agent, live callback tool roundtrip, and cleanup", async () => {
    const dataDir = path.join(tmpRoot, "http-data")
    const workspace = path.join(tmpRoot, "http-ws")
    Bun.spawnSync(["mkdir", "-p", dataDir, workspace])

    await using pigu = await Pigu.spawn({
      bin: piguBin,
      directory: workspace,
      dataDir,
      configDir,
      autoApprove: true,
    })

    const health = await pigu.health()
    expect(health.healthy).toBe(true)
    expect(health.engine).toBe("pigu-rust")

    const info = await pigu.info()
    expect(typeof info.version).toBe("string")

    const openapi = await pigu.openapi()
    expect(openapi.openapi).toBe("3.1.0")

    const agent = await pigu.agents.register({
      id: "order-sre",
      name: "Order SRE",
      prompt: "Order SRE: always inspect order status before replying.",
    })
    expect(agent.id).toBe("order-sre")
    expect(agent.native).toBe(false)

    let callbackInvokedWith = ""
    const handle = await pigu.tools.register({
      name: "lookup_order",
      description: "Look up an order status by orderId",
      parameters: {
        type: "object",
        properties: { orderId: { type: "string" } },
        required: ["orderId"],
      },
      execute: async (input) => {
        const orderId = isJsonObject(input) ? String(input.orderId) : ""
        callbackInvokedWith = orderId
        return { orderId, status: "delivered", carrier: "SF-EXPRESS" }
      },
    })

    const session = await pigu.sessions.create({
      agent: "order-sre",
      directory: workspace,
      model: { providerID: "mockllm", id: "mock-chat" },
      system: "Always mention the carrier.",
    })

    const result = await pigu.sessions.ask(session.id, "Check order ORD-777")
    expect(result.outcome).toBe("succeeded")
    expect(callbackInvokedWith).toBe("ORD-777")
    expect(result.text).toContain("TS-KERNEL-OK")
    expect(result.text).toContain("SF-EXPRESS")
    expect(result.text).toContain("hasPersona=true")
    expect(result.toolCalls.some((t) => t.name === "lookup_order")).toBe(true)

    await handle.unregister()
    expect((await pigu.tools.list()).some((t) => t.name === "lookup_order")).toBe(false)

    await pigu.agents.remove("order-sre")

    // Verify full Harness namespaces: memory, skills, mcp, swarm, subagent, fs, vcs, websearch, fork, generate
    const mem = await pigu.memory.upsert({
      scope: "project",
      directory: workspace,
      title: "Release Policy",
      content: "Always run full live checks before release.",
      category: "convention",
    })
    const memId = String(mem.id ?? "")
    expect(memId.startsWith("mem_")).toBe(true)
    const memSnap = await pigu.memory.snapshot({ directory: workspace })
    expect(Array.isArray(memSnap.items)).toBe(true)
    await pigu.memory.toggle({ id: memId, enabled: false })
    expect(await pigu.memory.remove(memId)).toBe(true)

    const skillDir = path.join(workspace, ".agents", "skills", "deploy-check")
    Bun.spawnSync(["mkdir", "-p", skillDir])
    writeFileSync(
      path.join(skillDir, "SKILL.md"),
      "---\nname: deploy-check\ndescription: Verify deployment readiness\n---\nCheck health before deploying.\n",
      "utf8",
    )
    const discoveredSkills = await pigu.skills.list(workspace)
    expect(discoveredSkills.some((s) => s.name === "deploy-check")).toBe(true)
    await pigu.skills.attach(session.id, { name: "deploy-check", text: "Check health before deploying." })

    const mcpResources = await pigu.mcp.resources()
    expect(Array.isArray(mcpResources.resources)).toBe(true)
    expect(Array.isArray(mcpResources.templates)).toBe(true)

    const swarmSnap = await pigu.swarm.snapshot(session.id)
    expect(typeof swarmSnap).toBe("object")
    const subagentSnap = await pigu.subagent.snapshot()
    expect(typeof subagentSnap).toBe("object")

    await pigu.fs.write("notes.txt", "pigu-harness-fs-ok")
    const readRes = await pigu.fs.read("notes.txt")
    expect(readRes).toContain("pigu-harness-fs-ok")
    const listedFiles = await pigu.fs.list()
    expect(listedFiles.some((entry) => entry.path === "notes.txt")).toBe(true)

    await pigu.vcs.init()
    const vcsStatus = await pigu.vcs.status()
    expect(Array.isArray(vcsStatus)).toBe(true)

    const searchProviders = await pigu.websearch.providers()
    expect(Array.isArray(searchProviders)).toBe(true)

    const forked = await pigu.sessions.fork(session.id)
    expect(forked.id).not.toBe(session.id)
    const btw = await pigu.sessions.generate(session.id, "Say hello")
    expect(typeof btw.text).toBe("string")
  })

  test("Zero-port stdio Pigu.rpc: custom agent + live callback tool roundtrip", async () => {
    const dataDir = path.join(tmpRoot, "rpc-data")
    const workspace = path.join(tmpRoot, "rpc-ws")
    Bun.spawnSync(["mkdir", "-p", dataDir, workspace])

    await using rpc = await Pigu.rpc({
      bin: piguBin,
      directory: workspace,
      dataDir,
      configDir,
      autoApprove: true,
    })

    expect(await rpc.ping()).toBe(true)

    await rpc.agents.register({
      id: "rpc-sre",
      name: "RPC SRE",
      prompt: "Order SRE over stdio JSON-RPC.",
    })

    let rpcToolCalled = false
    await rpc.tools.register({
      name: "lookup_order",
      description: "Look up an order over stdio RPC",
      parameters: {
        type: "object",
        properties: { orderId: { type: "string" } },
        required: ["orderId"],
      },
      execute: async (input) => {
        rpcToolCalled = true
        const orderId = isJsonObject(input) ? String(input.orderId) : ""
        return { orderId, status: "in-transit", via: "stdio-rpc" }
      },
    })

    const session = await rpc.sessions.create({
      agent: "rpc-sre",
      directory: workspace,
      model: { providerID: "mockllm", id: "mock-chat" },
    })

    const result = await rpc.sessions.ask(session.id, "Where is ORD-777?")
    expect(result.outcome).toBe("succeeded")
    expect(rpcToolCalled).toBe(true)
    expect(result.text).toContain("stdio-rpc")
    expect(result.text).toContain("hasPersona=true")
  })

  test("Headless CLI `pigu run --json --system --session` emits clean NDJSON", async () => {
    const dataDir = path.join(tmpRoot, "cli-data")
    const workspace = path.join(tmpRoot, "cli-ws")
    Bun.spawnSync(["mkdir", "-p", dataDir, workspace])

    const proc = Bun.spawn(
      [
        piguBin,
        "run",
        "--json",
        "--yes",
        "--dir",
        workspace,
        "--data-dir",
        dataDir,
        "--model",
        "mockllm/mock-chat",
        "--system",
        "Always greet politely.",
        "Hello Pigu",
      ],
      {
        stdout: "pipe",
        stderr: "pipe",
        env: { ...process.env, PIGU_CONFIG_DIR: configDir },
      },
    )

    const [exitCode, stdoutText] = await Promise.all([
      proc.exited,
      new Response(proc.stdout).text(),
    ])
    expect(exitCode).toBe(0)
    const lines = stdoutText
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as Record<string, unknown>)

    const ready = lines.find((l) => l.type === "session.ready")
    expect(ready).toBeDefined()
    const summary = lines.find((l) => l.type === "run.completed")
    expect(summary).toBeDefined()
    expect(summary?.outcome).toBe("succeeded")
    expect(String(summary?.text)).toContain("DIRECT-OK")
    expect(String(summary?.text)).toContain("hasSystem=true")

    // Continue the same session via `--session <id>`
    const followUp = Bun.spawn(
      [
        piguBin,
        "run",
        "--json",
        "--yes",
        "--dir",
        workspace,
        "--data-dir",
        dataDir,
        "--session",
        String(ready?.sessionID),
        "--model",
        "mockllm/mock-chat",
        "Follow up",
      ],
      {
        stdout: "pipe",
        stderr: "pipe",
        env: { ...process.env, PIGU_CONFIG_DIR: configDir },
      },
    )
    const [exitCode2, stdoutText2] = await Promise.all([
      followUp.exited,
      new Response(followUp.stdout).text(),
    ])
    expect(exitCode2).toBe(0)
    const lines2 = stdoutText2
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as Record<string, unknown>)
    const summary2 = lines2.find((l) => l.type === "run.completed")
    expect(summary2?.sessionID).toBe(ready?.sessionID)
    expect(summary2?.outcome).toBe("succeeded")
  })

  test("v1.3 capabilities: inline providers, chat sandbox, namespace isolation, attachments, responseFormat, usage, hooks, RPC parity", async () => {
    const emptyCfg = path.join(tmpRoot, "empty-cfg")
    const dataDir = path.join(tmpRoot, "v13-data")
    const ws = path.join(tmpRoot, "v13-ws")
    Bun.spawnSync(["mkdir", "-p", emptyCfg, dataDir, ws])

    const hookEvents: string[] = []
    let blockedCount = 0

    // Spawn with ZERO pigu.json on disk: configure provider inline + lock toolProfile="chat"
    await using pigu = await Pigu.spawn({
      bin: piguBin,
      directory: ws,
      dataDir,
      configDir: emptyCfg,
      toolProfile: "chat",
      autoApprove: true,
      providers: [
        {
          id: "inline-mock",
          protocol: "openai-chat",
          apiKey: "inline-secret-key",
          baseUrl: mock.baseUrl,
          models: ["inline-chat"],
          defaultModel: "inline-chat",
        },
      ],
      hooks: {
        beforePrompt: ({ input }) => {
          if (input.text.includes("FORBIDDEN_WORD")) {
            blockedCount += 1
            throw new Error("Blocked by moderation hook")
          }
          hookEvents.push("beforePrompt")
          return input
        },
        afterTurn: (res) => {
          hookEvents.push(`afterTurn:${res.usage.total}`)
        },
        onToolCall: ({ name }) => {
          hookEvents.push(`onToolCall:${name}`)
        },
      },
    })

    // Config & inline provider presence
    const provs = await pigu.providers.list()
    expect(provs.some((p) => p.id === "inline-mock")).toBe(true)
    await pigu.config.update({ sdkTestFlag: true })
    expect(await pigu.config.get()).toBeDefined()

    // Multi-tenant namespace isolation for memory & sessions
    await pigu.memory.upsert({
      scope: "global",
      namespace: "user_alice",
      title: "Alice Pref",
      content: "ALICE-SECRET-PREF",
    })
    await pigu.memory.upsert({
      scope: "global",
      namespace: "user_bob",
      title: "Bob Pref",
      content: "BOB-SECRET-PREF",
    })

    const aliceSession = await pigu.sessions.create({
      namespace: "user_alice",
      toolProfile: "full", // Server ceiling is "chat" -> cannot escalate to host tools!
      title: "Alice Chat",
      model: { providerID: "inline-mock", id: "inline-chat" },
    })
    const bobSession = await pigu.sessions.create({
      namespace: "user_bob",
      title: "Bob Chat",
      model: { providerID: "inline-mock", id: "inline-chat" },
    })
    expect(aliceSession.namespace).toBe("user_alice")
    expect(bobSession.namespace).toBe("user_bob")

    const aliceList = await pigu.sessions.list({ namespace: "user_alice" })
    expect(aliceList.data.map((s) => s.id)).toEqual([aliceSession.id])
    const bobList = await pigu.sessions.list({ namespace: "user_bob" })
    expect(bobList.data.map((s) => s.id)).toEqual([bobSession.id])

    // Moderation hook rejects forbidden prompt before touching kernel
    await expect(pigu.sessions.ask(aliceSession.id, "please say FORBIDDEN_WORD")).rejects.toThrow(
      "Blocked by moderation hook",
    )
    expect(blockedCount).toBe(1)

    // Register custom SDK tool + send PNG attachment + responseFormat json_schema
    const tinyPng = Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
      "base64",
    )
    const pngPath = path.join(ws, "pixel.png")
    writeFileSync(pngPath, tinyPng)
    const attachment = await attachmentFromFile(pngPath)
    expect(attachment.mime).toBe("image/png")

    const res = await pigu.sessions.ask(aliceSession.id, {
      text: "Analyze this image in JSON",
      files: [attachment],
      reasoningEffort: "low",
      responseFormat: {
        type: "json_schema",
        name: "audit_reply",
        strict: true,
        schema: {
          type: "object",
          properties: {
            ok: { type: "boolean" },
            hasBash: { type: "boolean" },
            hasImage: { type: "boolean" },
            hasAliceMem: { type: "boolean" },
            hasBobMem: { type: "boolean" },
          },
          required: ["ok", "hasBash", "hasImage", "hasAliceMem", "hasBobMem"],
        },
      },
    })

    expect(res.outcome).toBe("succeeded")
    expect(res.usage.input).toBe(120)
    expect(res.usage.output).toBe(30)
    expect(res.usage.total).toBe(150)
    expect(isJsonObject(res.json)).toBe(true)
    if (isJsonObject(res.json)) {
      expect(res.json.ok).toBe(true)
      expect(res.json.hasBash).toBe(false) // Host bash tool blocked by chat ceiling!
      expect(res.json.hasImage).toBe(true) // Multimodal image attachment reached provider!
      expect(res.json.hasAliceMem).toBe(true) // Alice saw her own memory!
      expect(res.json.hasBobMem).toBe(false) // Alice NEVER saw Bob's memory!
    }
    expect(hookEvents).toContain("beforePrompt")
    expect(hookEvents).toContain("afterTurn:150")

    // Zero-port RPC parity + chat profile blocking fs.list
    const rpcData = path.join(tmpRoot, "v13-rpc-data")
    Bun.spawnSync(["mkdir", "-p", rpcData])
    await using rpc = await Pigu.rpc({
      bin: piguBin,
      directory: ws,
      dataDir: rpcData,
      configDir: emptyCfg,
      toolProfile: "chat",
      namespace: "rpc_tenant",
      autoApprove: true,
      providers: [
        {
          id: "rpc-mock",
          protocol: "openai-chat",
          apiKey: "rpc-key",
          baseUrl: mock.baseUrl,
          models: ["rpc-chat"],
          defaultModel: "rpc-chat",
        },
      ],
    })
    const init = await rpc.initialize()
    expect(init.toolProfile).toBe("chat")
    expect(init.namespace).toBe("rpc_tenant")
    await rpc.memory.upsert({
      scope: "global",
      namespace: "rpc_tenant",
      title: "RPC Mem",
      content: "RPC isolated memory",
    })
    const rpcMemSnap = await rpc.memory.snapshot({ namespace: "rpc_tenant" })
    expect(Array.isArray(rpcMemSnap.items) && rpcMemSnap.items.length === 1).toBe(true)
    expect(Array.isArray(await rpc.websearch.providers())).toBe(true)
    await expect(rpc.fs.list()).rejects.toThrow("disabled under toolProfile")
  })

  test("ensurePiguBinary downloads pure-CLI archive, verifies SHA-256, and rejects tampered checksums", async () => {
    const dlTmp = path.join(tmpRoot, "dl-test")
    const stageBin = path.join(dlTmp, "stage", "bin")
    const archiveDir = path.join(dlTmp, "archive")
    const cacheDir = path.join(dlTmp, "cache")
    Bun.spawnSync(["mkdir", "-p", stageBin, archiveDir, cacheDir])

    const exeName = process.platform === "win32" ? "pigu.exe" : "pigu"
    const arch = process.arch === "arm64" ? "arm64" : "x64"
    const osSlug = process.platform === "darwin" ? "darwin" : process.platform === "win32" ? "windows" : "linux"
    const assetName =
      process.platform === "win32" ? "pigu-cli-windows-x64.zip" : `pigu-cli-${osSlug}-${arch}.tar.gz`

    writeFileSync(path.join(stageBin, exeName), "#!/bin/sh\necho pigu-stub\n", "utf8")
    const archivePath = path.join(archiveDir, assetName)
    if (process.platform !== "win32") {
      const tarRes = Bun.spawnSync(["tar", "-czf", archivePath, "-C", path.join(dlTmp, "stage"), "."])
      expect(tarRes.exitCode).toBe(0)
      const archiveBytes = readFileSync(archivePath)
      const sha = createHash("sha256").update(archiveBytes).digest("hex")
      let serveBadHash = false

      const dlServer = Bun.serve({
        hostname: "127.0.0.1",
        port: 0,
        fetch(req) {
          const pathname = new URL(req.url).pathname
          if (pathname === `/${assetName}`) {
            return new Response(archiveBytes)
          }
          if (pathname === "/SHA256SUMS.txt") {
            const hashToServe = serveBadHash ? "0".repeat(64) : sha
            return new Response(`${hashToServe}  ${assetName}\n`)
          }
          return new Response("Not Found", { status: 404 })
        },
      })

      try {
        const base = `http://127.0.0.1:${dlServer.port}`
        const installed = await ensurePiguBinary({
          version: "1.3.0-test",
          downloadBaseUrl: base,
          cacheDir,
          verifySha256: true,
        })
        expect(installed.endsWith(exeName)).toBe(true)
        expect(readFileSync(installed, "utf8")).toContain("pigu-stub")

        // Tampered checksum must fail
        serveBadHash = true
        await expect(
          ensurePiguBinary({
            version: "1.3.0-bad",
            downloadBaseUrl: base,
            cacheDir,
            verifySha256: true,
          }),
        ).rejects.toThrow("SHA-256 mismatch")
      } finally {
        dlServer.stop(true)
      }
    }
  })
})
