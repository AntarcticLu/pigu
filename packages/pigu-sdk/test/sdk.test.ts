import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync, writeFileSync } from "node:fs"
import os from "node:os"
import path from "node:path"

import { isJsonObject, Pigu } from "../src/index.js"

const repoRoot = path.resolve(import.meta.dir, "../../..")
const piguBin = process.env.PIGU_BIN ?? path.join(repoRoot, "target", "debug", process.platform === "win32" ? "pigu.exe" : "pigu")

interface CapturedChatRequest {
  readonly messages: ReadonlyArray<{ readonly role: string; readonly content?: unknown }>
  readonly tools?: ReadonlyArray<{ readonly function?: { readonly name?: string } }>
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
      const replyText = toolMsg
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
})
