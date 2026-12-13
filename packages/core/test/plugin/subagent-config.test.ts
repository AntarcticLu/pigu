import { afterEach, describe, expect, test } from "bun:test"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { ConfigAgent } from "@opencode/schema/config/agent"
import { Effect, Option, Schema } from "effect"
import { Agent } from "../../src/agent.js"
import { ConfigMarkdown } from "../../src/config/markdown.js"
import { Permission } from "../../src/permission.js"
import { createBridgeServer, shouldExposeCoreToolToMcp } from "../../src/plugin/provider/mcp-bridge.js"
import { RemoteServer } from "../../src/remote-server.js"
import { Tool } from "../../src/tool.js"
import { SubagentTool } from "../../src/tool/plugin/subagent.js"
import {
  formatModelRef,
  isReadOnlySubagentPermissions,
  isSubagentEnabledForProject,
  parseModelRefString,
  readSubagentModelStoreSync,
  resolveEffectiveSubagentModel,
  resolveEffectiveSubagentTarget,
  updateSubagentEnabledStore,
  updateSubagentModelStore,
  updateSubagentTargetStore,
  writeSubagentModelStoreSync,
} from "../../src/plugin/subagent-config.js"
import { SubagentRemote } from "../../src/plugin/subagent-remote.js"

const emptyStore = () => ({
  version: 1,
  global: {},
  projects: {},
  projectEnabledBuiltins: {},
  projectDisabledCustom: {},
  projectTargets: {},
})

describe("subagent-config", () => {
  test("parses cloud, nested local CLI, and variant model refs", () => {
    const cloud = parseModelRefString("openai/gpt-5-mini")
    expect(String(cloud?.providerID)).toBe("openai")
    expect(String(cloud?.id)).toBe("gpt-5-mini")
    expect(cloud?.variant).toBeUndefined()

    const localRoot = parseModelRefString("local/codex")
    expect(String(localRoot?.providerID)).toBe("local")
    expect(String(localRoot?.id)).toBe("codex")

    const localNested = parseModelRefString("local/claude/claude-haiku-4-5")
    expect(String(localNested?.providerID)).toBe("local")
    expect(String(localNested?.id)).toBe("claude/claude-haiku-4-5")
    expect(formatModelRef(localNested)).toBe("local/claude/claude-haiku-4-5")

    const withVariant = parseModelRefString("openai/gpt-5#low")
    expect(String(withVariant?.providerID)).toBe("openai")
    expect(String(withVariant?.id)).toBe("gpt-5")
    expect(String(withVariant?.variant)).toBe("low")
    expect(formatModelRef(withVariant)).toBe("openai/gpt-5#low")

    expect(parseModelRefString("")).toBeUndefined()
    expect(parseModelRefString("invalid-without-slash")).toBeUndefined()
    expect(parseModelRefString("/missing-provider")).toBeUndefined()
    expect(parseModelRefString("missing-model/")).toBeUndefined()
  })

  test("resolves project-scoped overrides independently per directory and clears cleanly", () => {
    const initial = emptyStore()
    const withProjectA = updateSubagentModelStore(initial, {
      scope: "project",
      directory: "/repo/a/",
      agentID: "explore",
      model: "local/codex#high",
    })
    expect(resolveEffectiveSubagentModel(withProjectA, "/repo/a", "explore")).toBe("local/codex#high")
    expect(resolveEffectiveSubagentModel(withProjectA, "/repo/b", "explore")).toBeUndefined()

    const withLegacyGlobal = updateSubagentModelStore(withProjectA, {
      scope: "global",
      agentID: "explore",
      model: "google/gemini-2.5-flash",
    })
    expect(resolveEffectiveSubagentModel(withLegacyGlobal, "/repo/a", "explore")).toBe("local/codex#high")
    expect(resolveEffectiveSubagentModel(withLegacyGlobal, "/repo/b", "explore")).toBeUndefined()

    const clearedProjectA = updateSubagentModelStore(withLegacyGlobal, {
      scope: "project",
      directory: "/repo/a",
      agentID: "explore",
      model: "",
    })
    expect(resolveEffectiveSubagentModel(clearedProjectA, "/repo/a", "explore")).toBeUndefined()
    expect(clearedProjectA.projects["/repo/a"]).toBeUndefined()
  })

  test("defaults builtins off per project while enabling custom project subagents automatically", () => {
    const initial = emptyStore()
    expect(isSubagentEnabledForProject(initial, "/repo/a", "explore")).toBe(false)
    expect(isSubagentEnabledForProject(initial, "/repo/a", "general")).toBe(false)
    expect(isSubagentEnabledForProject(initial, "/repo/a", "security-reviewer")).toBe(true)

    const withExplore = updateSubagentEnabledStore(initial, {
      directory: "/repo/a/",
      agentID: "explore",
      enabled: true,
    })
    expect(isSubagentEnabledForProject(withExplore, "/repo/a", "explore")).toBe(true)
    expect(isSubagentEnabledForProject(withExplore, "/repo/a", "general")).toBe(false)
    expect(isSubagentEnabledForProject(withExplore, "/repo/b", "explore")).toBe(false)

    const withoutExplore = updateSubagentEnabledStore(withExplore, {
      directory: "/repo/a",
      agentID: "explore",
      enabled: false,
    })
    expect(isSubagentEnabledForProject(withoutExplore, "/repo/a", "explore")).toBe(false)
    expect(withoutExplore.projectEnabledBuiltins["/repo/a"]).toBeUndefined()

    const disabledCustom = updateSubagentEnabledStore(initial, {
      directory: "/repo/a",
      agentID: "security-reviewer",
      enabled: false,
    })
    expect(isSubagentEnabledForProject(disabledCustom, "/repo/a", "security-reviewer")).toBe(false)
    expect(isSubagentEnabledForProject(disabledCustom, "/repo/b", "security-reviewer")).toBe(true)

    const reenabledCustom = updateSubagentEnabledStore(disabledCustom, {
      directory: "/repo/a",
      agentID: "security-reviewer",
      enabled: true,
    })
    expect(isSubagentEnabledForProject(reenabledCustom, "/repo/a", "security-reviewer")).toBe(true)
    expect(reenabledCustom.projectDisabledCustom["/repo/a"]).toBeUndefined()
  })

  test("persists and reloads store file atomically including enabled states", () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-subagent-config-"))

    try {
      const store = updateSubagentEnabledStore(
        updateSubagentEnabledStore(
          updateSubagentModelStore(emptyStore(), {
            scope: "project",
            directory: "/workspace/demo",
            agentID: "explore",
            model: "local/codex#low",
          }),
          { directory: "/workspace/demo", agentID: "explore", enabled: true },
        ),
        { directory: "/workspace/demo", agentID: "custom-qa", enabled: false },
      )
      writeSubagentModelStoreSync(dir, store)
      const loaded = readSubagentModelStoreSync(dir)
      expect(loaded.projects["/workspace/demo"]?.explore).toBe("local/codex#low")
      expect(loaded.projectEnabledBuiltins["/workspace/demo"]).toEqual(["explore"])
      expect(loaded.projectDisabledCustom["/workspace/demo"]).toEqual(["custom-qa"])
    } finally {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  })

  test("detects read-only subagent permissions accurately", () => {
    expect(
      isReadOnlySubagentPermissions([
        { action: "*", resource: "*", effect: "deny" },
        { action: "read", resource: "*", effect: "allow" },
        { action: "grep", resource: "*", effect: "allow" },
      ]),
    ).toBe(true)

    expect(
      isReadOnlySubagentPermissions([
        { action: "question", resource: "*", effect: "deny" },
        { action: "subagent", resource: "*", effect: "deny" },
      ]),
    ).toBe(false)
  })

  test("exposes subagent core tool via mcpBridge only when enableSubagent is true", () => {
    expect(shouldExposeCoreToolToMcp({ name: "subagent" })).toBe(false)
    expect(shouldExposeCoreToolToMcp({ name: "subagent" }, { enableSubagent: false })).toBe(false)
    expect(shouldExposeCoreToolToMcp({ name: "subagent" }, { enableSubagent: true })).toBe(true)
  })

  test("decodes V2 subagent markdown frontmatter with array permissions accurately", () => {
    const validMd = [
      "---",
      "description: Review pull requests for security issues",
      "mode: subagent",
      "steps: 20",
      "permissions:",
      "  - action: edit",
      '    resource: "*"',
      "    effect: deny",
      "  - action: write",
      '    resource: "*"',
      "    effect: deny",
      "---",
      "Inspect code carefully and report concrete bugs only.",
    ].join("\n")

    const parsed = ConfigMarkdown.parseOption(validMd)
    expect(parsed).toBeDefined()
    const decoded = Schema.decodeUnknownOption(ConfigAgent.Info)({
      ...parsed?.data,
      system: parsed?.content.trim(),
    })
    expect(Option.isSome(decoded)).toBe(true)
    if (Option.isSome(decoded)) {
      expect(decoded.value.mode).toBe("subagent")
      expect(decoded.value.steps).toBe(20)
      expect(decoded.value.permissions).toHaveLength(2)
      expect(isReadOnlySubagentPermissions(decoded.value.permissions ?? [])).toBe(true)
    }
  })

  test("mcpBridge hides subagent tool when zero subagents are enabled and lists actual enabled IDs dynamically", async () => {
    const tmpHome = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-mcp-subagent-"))
    let enabledAgents: Agent.Info[] = []

    const fakeTool = {
      name: SubagentTool.name,
      description: SubagentTool.description,
      input: SubagentTool.Input,
      output: SubagentTool.Output,
      options: { codemode: false },
      execute: () => Effect.succeed({ output: { sessionID: "ses_1", status: "completed", output: "ok" }, content: [] }),
    } as unknown as Effect.Success<ReturnType<Tool.Interface["list"]>>[number]

    const bridge = createBridgeServer({
      runEffect: (eff) => Effect.runPromise(eff),
      toolService: { list: () => Effect.succeed([fakeTool]) } as unknown as Tool.Interface,
      agentService: { list: () => Effect.succeed(enabledAgents) } as unknown as Agent.Interface,
      homeDir: tmpHome,
      dataDir: tmpHome,
    })

    try {
      const leaseEmpty = await bridge.acquireLease({
        sessionID: "ses_test_empty",
        cwd: tmpHome,
        home: tmpHome,
        enableSubagent: true,
      })
      expect(leaseEmpty.availableSubagents).toEqual([])

      const initEmpty = await fetch(leaseEmpty.mcpUrl, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }),
      }).then((r) => r.json() as Promise<{ result: { instructions: string } }>)
      expect(initEmpty.result.instructions).not.toContain("Subagent Mode")

      const listEmpty = await fetch(leaseEmpty.mcpUrl, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list", params: {} }),
      }).then((r) => r.json() as Promise<{ result: { tools: Array<{ name: string }> } }>)
      expect(listEmpty.result.tools.map((t) => t.name)).not.toContain("subagent")
      leaseEmpty.release()

      enabledAgents = [
        {
          ...Agent.Info.default(Agent.ID.make("reviewer")),
          mode: "subagent",
          description: "Code reviewer",
        },
      ]

      const leaseCustom = await bridge.acquireLease({
        sessionID: "ses_test_custom",
        cwd: tmpHome,
        home: tmpHome,
        enableSubagent: true,
      })
      expect(leaseCustom.availableSubagents).toEqual(["reviewer"])

      const initCustom = await fetch(leaseCustom.mcpUrl, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 3, method: "initialize", params: {} }),
      }).then((r) => r.json() as Promise<{ result: { instructions: string } }>)
      expect(initCustom.result.instructions).toContain('"reviewer"')
      expect(initCustom.result.instructions).not.toContain('"explore"')

      const listCustom = await fetch(leaseCustom.mcpUrl, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 4, method: "tools/list", params: {} }),
      }).then((r) => r.json() as Promise<{ result: { tools: Array<{ name: string; description: string }> } }>)
      const subTool = listCustom.result.tools.find((t) => t.name === "subagent")
      expect(subTool).toBeDefined()
      expect(subTool?.description).toContain("- reviewer: Code reviewer")
      leaseCustom.release()
    } finally {
      await bridge.close()
      fs.rmSync(tmpHome, { recursive: true, force: true })
    }
  })

  test("persists SSH target bindings per project and clears stale model on host switch", () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-subagent-target-"))

    try {
      const initial = updateSubagentModelStore(emptyStore(), {
        scope: "project",
        directory: "/workspace/local-app",
        agentID: "gpu-worker",
        model: "local/codex#low",
      })
      const boundToSsh = updateSubagentTargetStore(initial, {
        directory: "/workspace/local-app/",
        agentID: "gpu-worker",
        serverKey: "ssh:autodl-1",
        serverName: "AutoDL-GPU",
        targetDirectory: "~/ml-repo",
      })
      // Host changed from local -> ssh:autodl-1, so previous local model must be cleared.
      expect(resolveEffectiveSubagentModel(boundToSsh, "/workspace/local-app", "gpu-worker")).toBeUndefined()
      expect(resolveEffectiveSubagentTarget(boundToSsh, "/workspace/local-app", "gpu-worker")).toEqual({
        serverKey: "ssh:autodl-1",
        serverName: "AutoDL-GPU",
        directory: "~/ml-repo",
      })

      const withRemoteModel = updateSubagentModelStore(boundToSsh, {
        scope: "project",
        directory: "/workspace/local-app",
        agentID: "gpu-worker",
        model: "local/claude/claude-sonnet-5-5#high",
      })
      // Updating directory on the SAME host preserves the chosen remote model.
      const updatedDir = updateSubagentTargetStore(withRemoteModel, {
        directory: "/workspace/local-app",
        agentID: "gpu-worker",
        serverKey: "ssh:autodl-1",
        serverName: "AutoDL-GPU",
        targetDirectory: "/root/other-repo",
      })
      expect(resolveEffectiveSubagentModel(updatedDir, "/workspace/local-app", "gpu-worker")).toBe(
        "local/claude/claude-sonnet-5-5#high",
      )
      expect(resolveEffectiveSubagentTarget(updatedDir, "/workspace/local-app", "gpu-worker")?.directory).toBe(
        "/root/other-repo",
      )

      writeSubagentModelStoreSync(dir, updatedDir)
      const reloaded = readSubagentModelStoreSync(dir)
      expect(resolveEffectiveSubagentTarget(reloaded, "/workspace/local-app", "gpu-worker")).toEqual({
        serverKey: "ssh:autodl-1",
        serverName: "AutoDL-GPU",
        directory: "/root/other-repo",
      })

      // Resetting back to local clears both target and remote model.
      const backToLocal = updateSubagentTargetStore(reloaded, {
        directory: "/workspace/local-app",
        agentID: "gpu-worker",
      })
      expect(resolveEffectiveSubagentTarget(backToLocal, "/workspace/local-app", "gpu-worker")).toBeUndefined()
      expect(resolveEffectiveSubagentModel(backToLocal, "/workspace/local-app", "gpu-worker")).toBeUndefined()
      expect(backToLocal.projectTargets["/workspace/local-app"]).toBeUndefined()
    } finally {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  })

  test("builds unattended remote permissions while honoring read-only and custom deny rules", () => {
    const readOnlyRemote = SubagentRemote.buildRemotePermissions([
      { action: "*", resource: "*", effect: "deny" },
      { action: "read", resource: "*", effect: "allow" },
      { action: "read", resource: "*.env", effect: "ask" },
      { action: "grep", resource: "*", effect: "allow" },
      { action: "subagent", resource: "*", effect: "deny" },
    ])
    expect(Permission.evaluate("edit", "src/app.ts", readOnlyRemote).effect).toBe("deny")
    expect(Permission.evaluate("write", "src/app.ts", readOnlyRemote).effect).toBe("deny")
    expect(Permission.evaluate("read", "src/app.ts", readOnlyRemote).effect).toBe("allow")
    expect(Permission.evaluate("read", ".env", readOnlyRemote).effect).toBe("deny")
    expect(Permission.evaluate("subagent", "explore", readOnlyRemote).effect).toBe("deny")

    const readWriteRemote = SubagentRemote.buildRemotePermissions([
      { action: "question", resource: "*", effect: "deny" },
      { action: "subagent", resource: "*", effect: "deny" },
    ])
    expect(Permission.evaluate("edit", "train.py", readWriteRemote).effect).toBe("allow")
    expect(Permission.evaluate("shell", "nvidia-smi", readWriteRemote).effect).toBe("allow")
    expect(Permission.evaluate("question", "*", readWriteRemote).effect).toBe("deny")
    expect(Permission.evaluate("subagent", "*", readWriteRemote).effect).toBe("deny")
  })

  test("expands remote home paths, formats first-turn prompts, and extracts remote results", () => {
    expect(SubagentRemote.expandRemoteDirectory("~/repo/api", ["/home/alice/work"])).toBe("/home/alice/repo/api")
    expect(SubagentRemote.expandRemoteDirectory("~", ["/Users/bob/projects/app"])).toBe("/Users/bob")
    expect(SubagentRemote.expandRemoteDirectory("~/ml", ["/root/data"])).toBe("/root/ml")
    expect(SubagentRemote.expandRemoteDirectory("/opt/service", ["/home/alice"])).toBe("/opt/service")
    expect(SubagentRemote.expandRemoteDirectory("", ["/home/alice"])).toBeUndefined()

    const first = SubagentRemote.formatRemotePrompt({
      system: "Always verify GPU VRAM.",
      prompt: "Run nvidia-smi",
      isFirstTurn: true,
    })
    expect(first).toContain("<subagent_role_instructions>\nAlways verify GPU VRAM.\n</subagent_role_instructions>")
    expect(first).toContain("Run nvidia-smi")

    const followUp = SubagentRemote.formatRemotePrompt({
      system: "Always verify GPU VRAM.",
      prompt: "Now check disk usage",
      isFirstTurn: false,
    })
    expect(followUp).toBe("Now check disk usage")

    expect(
      SubagentRemote.extractRemoteAssistantResult([
        { type: "user", content: [{ type: "text", text: "hi" }] },
        {
          type: "assistant",
          time: { completed: 100 },
          content: [
            { type: "text", text: "GPU 0: A100" },
            { type: "text", text: "VRAM: 80GB" },
          ],
        },
      ]),
    ).toEqual({ text: "GPU 0: A100\n\nVRAM: 80GB" })

    expect(
      SubagentRemote.extractRemoteAssistantResult([
        {
          type: "assistant",
          time: { completed: 200 },
          error: { message: "CUDA out of memory" },
          content: [],
        },
      ]),
    ).toEqual({ error: "CUDA out of memory" })
  })

  test("mcpBridge annotates remote SSH host and directory in subagent tool description", async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "pigu-mcp-remote-subagent-"))
    const store = updateSubagentTargetStore(emptyStore(), {
      directory: tmpDir,
      agentID: "gpu-worker",
      serverKey: "ssh:gpu-box",
      serverName: "GPU-Box",
      targetDirectory: "~/training",
    })
    writeSubagentModelStoreSync(tmpDir, store)

    const fakeTool = {
      name: SubagentTool.name,
      description: SubagentTool.description,
      input: SubagentTool.Input,
      output: SubagentTool.Output,
      options: { codemode: false },
      execute: () => Effect.succeed({ output: { sessionID: "ses_1", status: "completed", output: "ok" }, content: [] }),
    } as unknown as Effect.Success<ReturnType<Tool.Interface["list"]>>[number]

    const bridge = createBridgeServer({
      runEffect: (eff) => Effect.runPromise(eff),
      toolService: { list: () => Effect.succeed([fakeTool]) } as unknown as Tool.Interface,
      agentService: {
        list: () =>
          Effect.succeed([
            {
              ...Agent.Info.default(Agent.ID.make("gpu-worker")),
              mode: "subagent",
              description: "Runs GPU benchmarks",
            },
          ]),
      } as unknown as Agent.Interface,
      configDir: tmpDir,
      homeDir: tmpDir,
      dataDir: tmpDir,
    })

    try {
      const lease = await bridge.acquireLease({
        sessionID: "ses_test_remote_desc",
        cwd: tmpDir,
        home: tmpDir,
        enableSubagent: true,
      })
      const list = await fetch(lease.mcpUrl, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }),
      }).then((r) => r.json() as Promise<{ result: { tools: Array<{ name: string; description: string }> } }>)
      const subTool = list.result.tools.find((t) => t.name === "subagent")
      expect(subTool?.description).toContain("- gpu-worker: Runs GPU benchmarks [remote SSH: GPU-Box, dir: ~/training]")
      lease.release()
    } finally {
      await bridge.close()
      fs.rmSync(tmpDir, { recursive: true, force: true })
    }
  })

  afterEach(() => {
    RemoteServer.clear()
    SubagentRemote.clearRuns()
  })
})
