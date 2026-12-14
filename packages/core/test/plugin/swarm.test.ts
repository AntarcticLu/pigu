import fs from "node:fs"
import path from "node:path"
import { afterEach, describe, expect, test } from "bun:test"
import { Agent } from "@opencode/schema/agent"
import { Location } from "@opencode/schema/location"
import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Project } from "@opencode/schema/project"
import { Provider } from "@opencode/schema/provider"
import type { SessionMetadata } from "@opencode/schema/session-metadata"
import { Subagent } from "@opencode/schema/subagent"
import { Swarm } from "@opencode/schema/swarm"
import { DateTime, Effect } from "effect"
import { SwarmPlugin } from "../../src/plugin/swarm.js"
import { SwarmRuntime } from "../../src/plugin/swarm-runtime.js"
import { SwarmStore } from "../../src/plugin/swarm-store.js"
import { SwarmWorktree } from "../../src/plugin/swarm-worktree.js"
import { RemoteServer } from "../../src/remote-server.js"
import { AbsolutePath } from "../../src/schema.js"
import type { Session } from "../../src/session.js"
import { SessionSchema } from "../../src/session/schema.js"
import { SwarmTools } from "../../src/tool/plugin/swarm.js"
import { initRepo } from "../fixture/git.js"
import { tmpdir } from "../fixture/tmpdir.js"

afterEach(() => {
  SwarmRuntime.clearRuntime()
  RemoteServer.clear()
})

function makeFakeSessionService(initialDirectory: string) {
  const byID = new Map<string, SessionSchema.Info>()
  const prompts: Array<{ readonly sessionID: string; readonly text: string; readonly metadata?: Record<string, unknown> }> = []
  const moved: Array<{ readonly sessionID: string; readonly directory: string }> = []
  const switchedModels: Array<{ readonly sessionID: string; readonly model: Model.Ref }> = []
  const interrupted: string[] = []
  let seq = 0

  const makeInfo = (input: {
    id: SessionSchema.ID
    directory: string
    parentID?: SessionSchema.ID
    title?: string
    agent?: Agent.ID
    model?: Model.Ref
    metadata?: SessionMetadata
  }): SessionSchema.Info => {
    const now = DateTime.nowUnsafe()

    return {
      id: input.id,
      projectID: Project.ID.make("prj_test"),
      location: Location.Ref.make({ directory: AbsolutePath.make(input.directory) }),
      cost: Money.USD.zero,
      tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
      ...(input.parentID ? { parentID: input.parentID } : {}),
      title: input.title ?? "Test Swarm",
      agent: input.agent ?? Agent.ID.make("build"),
      model:
        input.model ??
        Model.Ref.make({
          providerID: Provider.ID.make("openai"),
          id: Model.ID.make("gpt-5"),
        }),
      ...(input.metadata ? { metadata: input.metadata } : {}),
      time: { created: now, updated: now },
    }
  }

  const rootID = SessionSchema.ID.make("ses_swarm_root_01")
  byID.set(
    rootID,
    makeInfo({
      id: rootID,
      directory: initialDirectory,
      metadata: { [Subagent.COLLABORATION_MODE_METADATA_KEY]: "swarm" },
    }),
  )

  const service = {
    get: (sessionID: SessionSchema.ID) =>
      Effect.sync(() => {
        const found = byID.get(sessionID)

        if (!found) throw new Error(`Session not found: ${sessionID}`)

        return found
      }),
    create: (input: Parameters<Session.Interface["create"]>[0]) =>
      Effect.sync(() => {
        seq += 1
        const id = input.id ?? SessionSchema.ID.make(`ses_swarm_worker_${seq}`)
        const parent = input.parentID ? byID.get(input.parentID) : undefined
        const dir = parent?.location.directory ?? input.location?.directory ?? initialDirectory
        const info = makeInfo({
          id,
          directory: dir,
          parentID: input.parentID,
          title: input.title,
          agent: input.agent,
          model: input.model,
          metadata: input.metadata,
        })
        byID.set(id, info)

        return info
      }),
    move: (input: { sessionID: SessionSchema.ID; directory: AbsolutePath }) =>
      Effect.sync(() => {
        moved.push({ sessionID: input.sessionID, directory: input.directory })
        const existing = byID.get(input.sessionID)

        if (existing) {
          byID.set(input.sessionID, {
            ...existing,
            location: Location.Ref.make({ directory: input.directory }),
          })
        }
      }),
    wait: () => Effect.void,
    prompt: (input: { sessionID: SessionSchema.ID; text: string; metadata?: Record<string, unknown> }) =>
      Effect.sync(() => {
        prompts.push({ sessionID: input.sessionID, text: input.text, metadata: input.metadata })
      }),
    interrupt: (sessionID: SessionSchema.ID) =>
      Effect.sync(() => {
        interrupted.push(sessionID)

        return true
      }),
    switchModel: (input: { sessionID: SessionSchema.ID; model: Model.Ref }) =>
      Effect.sync(() => {
        switchedModels.push(input)
        const existing = byID.get(input.sessionID)

        if (existing) byID.set(input.sessionID, { ...existing, model: input.model })
      }),
    rename: (input: { sessionID: SessionSchema.ID; title: string }) =>
      Effect.sync(() => {
        const existing = byID.get(input.sessionID)

        if (existing) byID.set(input.sessionID, { ...existing, title: input.title })
      }),
    active: Effect.succeed(new Set<SessionSchema.ID>()),
  } as unknown as Session.Interface

  return { rootID, service, prompts, moved, switchedModels, interrupted, byID }
}

describe("Swarm schema helpers", () => {
  test("validates worker roster names and rejects reserved names", () => {
    expect(Swarm.isValidWorkerName("backend")).toBe(true)
    expect(Swarm.isValidWorkerName("frontend-1")).toBe(true)
    expect(Swarm.isValidWorkerName("qa_2")).toBe(true)
    expect(Swarm.isValidWorkerName("leader")).toBe(false)
    expect(Swarm.isValidWorkerName("leader-1")).toBe(false)
    expect(Swarm.isValidWorkerName("coordinator")).toBe(false)
    expect(Swarm.isValidWorkerName("coordinator-1")).toBe(false)
    expect(Swarm.isValidWorkerName("all")).toBe(false)
    expect(Swarm.isValidWorkerName("user")).toBe(false)
    expect(Swarm.isValidWorkerName("bad name")).toBe(false)
    expect(Swarm.isValidWorkerName("")).toBe(false)
  })

  test("extracts explicit @mentions while ignoring emails and scoped packages", () => {
    const known = ["backend", "frontend", "reviewer"]
    expect(Swarm.extractMentions("Hi @frontend and @backend, check @opencode/ui or dev@backend.com", known)).toEqual([
      "frontend",
      "backend",
    ])
    expect(Swarm.extractMentions("@ALL please pause; @leader confirm", known)).toEqual(["all", "leader"])
    expect(Swarm.extractMentions("no mentions here @unknown", known)).toEqual([])
  })
})

describe("SwarmStore persistence and board routing", () => {
  test("routes user messages to leader by default, @worker directly, and never wakes on plain worker chatter", async () => {
    await using dir = await tmpdir()
    const now = Date.now()
    const swarm: SwarmStore.StoredSwarm = {
      version: 1,
      swarmID: "ses_1",
      directory: dir.path,
      gitAvailable: false,
      members: [
        {
          name: "leader",
          role: "leader",
          sessionID: "ses_1",
          workspace: "inherit",
          status: "waiting",
          tools: [],
          lastSeenMessageIndex: 0,
          createdAt: now,
          updatedAt: now,
        },
        {
          name: "backend",
          role: "worker",
          sessionID: "ses_2",
          workspace: "inherit",
          status: "waiting",
          tools: [],
          lastSeenMessageIndex: 0,
          createdAt: now,
          updatedAt: now,
        },
        {
          name: "frontend",
          role: "worker",
          sessionID: "ses_3",
          workspace: "inherit",
          status: "waiting",
          tools: [],
          lastSeenMessageIndex: 0,
          createdAt: now,
          updatedAt: now,
        },
      ],
      messages: [],
      tasks: [],
      autoWakeChainCount: 0,
      createdAt: now,
      updatedAt: now,
    }

    const m1 = SwarmStore.appendBoardMessage(swarm, { from: "user", text: "Build a login flow" })
    expect(SwarmStore.resolveWakeRecipients(swarm, m1).map((m) => m.name)).toEqual(["leader"])

    const m2 = SwarmStore.appendBoardMessage(swarm, { from: "user", text: "@frontend tighten button padding" })
    expect(SwarmStore.resolveWakeRecipients(swarm, m2).map((m) => m.name)).toEqual(["frontend"])

    const m3 = SwarmStore.appendBoardMessage(swarm, { from: "backend", text: "API is live, no mention" })
    expect(SwarmStore.resolveWakeRecipients(swarm, m3)).toEqual([])

    const m4 = SwarmStore.appendBoardMessage(swarm, { from: "backend", text: "@frontend API /login ready" })
    expect(SwarmStore.resolveWakeRecipients(swarm, m4).map((m) => m.name)).toEqual(["frontend"])

    const m5 = SwarmStore.appendBoardMessage(swarm, { from: "user", text: "@all pause" })
    expect(SwarmStore.resolveWakeRecipients(swarm, m5).map((m) => m.name)).toEqual([
      "leader",
      "backend",
      "frontend",
    ])

    // Unread delta advances per-member cursor cleanly.
    const backend = swarm.members[1]!
    const delta1 = SwarmStore.formatUnreadBoardDelta(swarm, backend)
    expect(delta1).toContain("Build a login flow")
    expect(delta1).toContain("@all pause")
    expect(SwarmStore.formatUnreadBoardDelta(swarm, backend)).toBe("")

    // Disk persistence round-trip preserves full state.
    SwarmStore.writeSwarmSync(dir.path, swarm)
    const loaded = SwarmStore.readSwarmSync(dir.path, "ses_1")
    expect(loaded?.messages.length).toBe(5)
    expect(loaded?.members.length).toBe(3)
  })
})

describe("SwarmWorktree isolated multi-worker workflow", () => {
  test("creates isolated worktrees, inspects diffs, merges two parallel workers cleanly, and removes worktrees", async () => {
    await using dir = await tmpdir()
    const repoDir = path.join(dir.path, "repo")
    const dataDir = path.join(dir.path, "data")
    fs.mkdirSync(repoDir, { recursive: true })
    await initRepo(repoDir)

    expect(await SwarmWorktree.isGitRepoWithHead(repoDir)).toBe(true)
    expect(await SwarmWorktree.isGitRepoWithHead(dataDir)).toBe(false)

    const wtBackend = await SwarmWorktree.create({
      baseDirectory: repoDir,
      dataDirectory: dataDir,
      swarmID: "ses_wt_01",
      workerName: "backend",
    })
    const wtFrontend = await SwarmWorktree.create({
      baseDirectory: repoDir,
      dataDirectory: dataDir,
      swarmID: "ses_wt_01",
      workerName: "frontend",
    })

    fs.writeFileSync(path.join(wtBackend.directory, "api.ts"), "export const api = 42\n", "utf8")
    fs.writeFileSync(path.join(wtFrontend.directory, "ui.ts"), "export const ui = 'ok'\n", "utf8")

    const statsBackend = await SwarmWorktree.inspect({
      directory: wtBackend.directory,
      branch: wtBackend.branch,
      baseCommit: wtBackend.baseCommit,
    })
    expect(statsBackend.changedFiles).toBe(1)
    expect(statsBackend.files).toEqual(["api.ts"])

    const diffBackend = await SwarmWorktree.diff({
      directory: wtBackend.directory,
      baseCommit: wtBackend.baseCommit,
    })
    expect(diffBackend.diff).toContain("api.ts")
    expect(diffBackend.diff).toContain("export const api = 42")

    const merge1 = await SwarmWorktree.merge({
      baseDirectory: repoDir,
      worktreeDirectory: wtBackend.directory,
      branch: wtBackend.branch,
      baseCommit: wtBackend.baseCommit,
      workerName: "backend",
    })
    expect(merge1.ok).toBe(true)
    expect(merge1.changedFiles).toEqual(["api.ts"])
    expect(merge1.mergedCommit).toBeTruthy()

    const merge2 = await SwarmWorktree.merge({
      baseDirectory: repoDir,
      worktreeDirectory: wtFrontend.directory,
      branch: wtFrontend.branch,
      baseCommit: wtFrontend.baseCommit,
      workerName: "frontend",
    })
    expect(merge2.ok).toBe(true)
    expect(merge2.changedFiles).toEqual(["ui.ts"])

    expect(fs.readFileSync(path.join(repoDir, "api.ts"), "utf8")).toContain("export const api = 42")
    expect(fs.readFileSync(path.join(repoDir, "ui.ts"), "utf8")).toContain("export const ui = 'ok'")

    // Round 2 incremental edit on persistent backend worktree merges cleanly without colliding with Round 1.
    fs.appendFileSync(path.join(wtBackend.directory, "api.ts"), "export const v2 = 99\n", "utf8")
    const round2Diff = await SwarmWorktree.diff({
      directory: wtBackend.directory,
      baseCommit: merge1.mergedCommit,
    })
    expect(round2Diff.files).toEqual(["api.ts"])
    expect(round2Diff.diff).toContain("+export const v2 = 99")

    const merge3 = await SwarmWorktree.merge({
      baseDirectory: repoDir,
      worktreeDirectory: wtBackend.directory,
      branch: wtBackend.branch,
      baseCommit: merge1.mergedCommit,
      workerName: "backend",
    })
    expect(merge3.ok).toBe(true)
    expect(fs.readFileSync(path.join(repoDir, "api.ts"), "utf8")).toContain("export const v2 = 99")

    expect(
      SwarmStore.summarizeToolInput("execute", {
        code: 'await tools.swarm.manage({ action: "add", name: "backend" }); await tools.swarm.post({ text: "@backend go" })',
      }),
    ).toBe("swarm.manage(add), swarm.post")

    await SwarmWorktree.remove({
      baseDirectory: repoDir,
      worktreeDirectory: wtBackend.directory,
      branch: wtBackend.branch,
    })
    await SwarmWorktree.remove({
      baseDirectory: repoDir,
      worktreeDirectory: wtFrontend.directory,
      branch: wtFrontend.branch,
    })
    expect(fs.existsSync(wtBackend.directory)).toBe(false)
    expect(fs.existsSync(wtFrontend.directory)).toBe(false)
  })
})

describe("SwarmPlugin runtime end-to-end", () => {
  test("supports draft presets, worker spawning, peer @mentions, tasks, tool activity, stopAll, and loop guard", async () => {
    await using dir = await tmpdir()
    const repoDir = path.join(dir.path, "repo")
    const dataDir = path.join(dir.path, "data")
    fs.mkdirSync(repoDir, { recursive: true })
    await initRepo(repoDir)

    const fake = makeFakeSessionService(repoDir)

    // Pre-configure a draft worker before session starts.
    const draftSnap = await Effect.runPromise(
      SwarmPlugin.addWorker({
        dataDir,
        sessions: fake.service,
        directory: repoDir,
        name: "reviewer",
        workspace: "inherit",
      }),
    )
    expect(draftSnap.members.map((m) => m.name)).toEqual(["leader", "reviewer"])

    // User sends opening message via Team post -> adopts draft worker & wakes leader.
    const post1 = await Effect.runPromise(
      SwarmPlugin.postAndWake({
        dataDir,
        sessions: fake.service,
        swarmID: fake.rootID,
        from: "user",
        text: "Split backend and frontend work",
      }),
    )
    expect(post1.deliveredTo).toEqual(["leader"])
    expect(post1.snapshot.members.map((m) => m.name)).toEqual(["leader", "reviewer"])

    // Leader adds an isolated worktree worker with a brief.
    const addedSnap = await Effect.runPromise(
      SwarmPlugin.addWorker({
        dataDir,
        sessions: fake.service,
        directory: repoDir,
        sessionID: fake.rootID,
        callerName: "leader",
        name: "backend",
        brief: "Implement /api/calc endpoint",
        workspace: "worktree",
      }),
    )
    const backendMember = addedSnap.members.find((m) => m.name === "backend")
    expect(backendMember?.workspace).toBe("worktree")
    expect(backendMember?.worktree?.directory).toBeTruthy()
    expect(fake.moved.some((item) => item.sessionID === backendMember?.sessionID)).toBe(true)

    // External tool activity records cleanly into right-panel tools list.
    SwarmRuntime.recordExternalToolActivity(backendMember!.sessionID, {
      id: "call_1",
      name: "edit",
      status: "completed",
      summary: "src/calc.ts",
    })
    const afterTool = await Effect.runPromise(
      SwarmPlugin.getSnapshot({
        dataDir,
        sessions: fake.service,
        directory: repoDir,
        sessionID: fake.rootID,
      }),
    )
    expect(afterTool.members.find((m) => m.name === "backend")?.tools[0]?.summary).toBe("src/calc.ts")

    // Backend directly @mentions reviewer -> materializes reviewer session and wakes it.
    const peerRes = await Effect.runPromise(
      SwarmPlugin.postAndWake({
        dataDir,
        sessions: fake.service,
        swarmID: fake.rootID,
        from: "backend",
        text: "@reviewer Please review src/calc.ts",
      }),
    )
    expect(peerRes.deliveredTo).toEqual(["reviewer"])

    // Shared task lifecycle: create -> claim -> complete.
    const createdTask = await Effect.runPromise(
      SwarmPlugin.manageTask({
        dataDir,
        sessions: fake.service,
        swarmID: fake.rootID,
        callerName: "leader",
        action: "create",
        title: "Build /api/calc",
        owner: "backend",
      }),
    )
    expect(createdTask.tasks.length).toBe(1)
    const taskID = createdTask.tasks[0]!.id
    const completedTask = await Effect.runPromise(
      SwarmPlugin.manageTask({
        dataDir,
        sessions: fake.service,
        swarmID: fake.rootID,
        callerName: "backend",
        action: "complete",
        id: taskID,
      }),
    )
    expect(completedTask.tasks[0]?.status).toBe("completed")

    // Stop all interrupts all materialized sessions.
    const stopped = await Effect.runPromise(
      SwarmPlugin.stopAll({
        dataDir,
        sessions: fake.service,
        sessionID: fake.rootID,
      }),
    )
    expect(stopped.activeCount).toBe(0)
    expect(fake.interrupted).toContain(fake.rootID)
    expect(fake.interrupted).toContain(backendMember!.sessionID)

    // Clean up worker removes its worktree cleanly.
    const removed = await Effect.runPromise(
      SwarmPlugin.removeWorker({
        dataDir,
        sessions: fake.service,
        directory: repoDir,
        sessionID: fake.rootID,
        name: "backend",
      }),
    )
    expect(removed.members.find((m) => m.name === "backend")?.status).toBe("killed")
    expect(fs.existsSync(backendMember!.worktree!.directory)).toBe(false)
  })

  test("bridges cross-device SSH workers: creates remote session, syncs tools, posts reply to board, and wakes local leader", async () => {
    await using dir = await tmpdir()
    const repoDir = path.join(dir.path, "repo")
    const dataDir = path.join(dir.path, "data")
    fs.mkdirSync(repoDir, { recursive: true })
    await initRepo(repoDir)

    const remoteCalls: string[] = []
    let switchedModelBody: unknown
    let interruptedRemote = false

    const remoteServer = Bun.serve({
      port: 0,
      async fetch(req) {
        const url = new URL(req.url)
        remoteCalls.push(`${req.method} ${url.pathname}`)

        if (req.method === "POST" && url.pathname === "/api/session") {
          return Response.json({
            data: {
              id: "ses_remote_linux_01",
              location: { directory: "/srv/app" },
              model: { providerID: "local", id: "claude/claude-haiku-5-5", variant: "low" },
            },
          })
        }

        if (req.method === "POST" && url.pathname === "/api/session/ses_remote_linux_01/prompt") {
          return Response.json({ ok: true })
        }

        if (req.method === "POST" && url.pathname === "/api/experimental/session/ses_remote_linux_01/wait") {
          return Response.json({ ok: true })
        }

        if (req.method === "GET" && url.pathname === "/api/session/ses_remote_linux_01/message") {
          return Response.json({
            data: [
              {
                id: "msg_r_1",
                type: "assistant",
                time: { completed: Date.now() },
                content: [
                  {
                    id: "tool_r_1",
                    type: "tool",
                    name: "shell",
                    state: { status: "completed", input: { command: "uptime" } },
                  },
                  {
                    type: "text",
                    text: "@leader Remote Linux host is healthy (uptime ok).",
                  },
                ],
              },
            ],
          })
        }

        if (req.method === "POST" && url.pathname === "/api/session/ses_remote_linux_01/model") {
          switchedModelBody = await req.json()

          return Response.json({ ok: true })
        }

        if (req.method === "POST" && url.pathname === "/api/session/ses_remote_linux_01/interrupt") {
          interruptedRemote = true

          return Response.json({ ok: true })
        }

        return new Response("Not Found", { status: 404 })
      },
    })

    try {
      RemoteServer.register({
        key: "ssh:linux-box",
        name: "linux-box",
        url: remoteServer.url.origin,
      })

      const fake = makeFakeSessionService(repoDir)
      const leaderPrompt = await Effect.runPromise(
        SwarmPlugin.getSystemPromptForSession({
          dataDir,
          sessions: fake.service,
          sessionID: fake.rootID,
        }),
      )
      expect(leaderPrompt).toContain("linux-box")
      expect(leaderPrompt).toContain("ssh:linux-box")

      // Register subscription BEFORE spawning so we observe the bridged remote reply deterministically with no sleep.
      const bridged = Promise.withResolvers<Swarm.Snapshot>()
      const unsubscribe = SwarmPlugin.subscribe((event) => {
        if (event.swarmID === fake.rootID && event.snapshot.messages.some((m) => m.from === "ops")) {
          bridged.resolve(event.snapshot)
        }
      })

      // Leader spawns a remote SSH worker referencing the server by friendly name "linux-box".
      const added = await Effect.runPromise(
        SwarmPlugin.addWorker({
          dataDir,
          sessions: fake.service,
          directory: repoDir,
          sessionID: fake.rootID,
          callerName: "leader",
          name: "ops",
          brief: "Check remote uptime",
          serverKey: "linux-box",
          targetDirectory: "/srv/app",
        }),
      )

      const opsInitial = added.members.find((m) => m.name === "ops")
      expect(opsInitial?.target?.serverKey).toBe("ssh:linux-box")
      expect(opsInitial?.target?.serverName).toBe("linux-box")
      expect(opsInitial?.target?.directory).toBe("/srv/app")
      expect(opsInitial?.workspace).toBe("inherit")
      expect(opsInitial?.sessionID).toBe("ses_remote_linux_01")

      const settled = await bridged.promise
      unsubscribe()

      const opsFinal = settled?.members.find((m) => m.name === "ops")
      expect(opsFinal?.status).toBe("waiting")
      expect(opsFinal?.tools.some((t) => t.name === "shell" && t.summary === "uptime")).toBe(true)
      expect(settled?.messages.some((m) => m.from === "ops" && m.mentions.includes("leader"))).toBe(true)
      expect(fake.prompts.some((p) => p.sessionID === fake.rootID && p.text.includes("uptime ok"))).toBe(true)

      // Switching model forwards to the remote SSH server.
      await Effect.runPromise(
        SwarmPlugin.setMemberModel({
          dataDir,
          sessions: fake.service,
          directory: repoDir,
          sessionID: fake.rootID,
          name: "ops",
          model: "local/claude/claude-sonnet-5-5#high",
        }),
      )
      expect(switchedModelBody).toEqual({
        model: { providerID: "local", id: "claude/claude-sonnet-5-5", variant: "high" },
      })

      // Reassigning target back to local interrupts remote session and clears remote target/sessionID.
      const localAgain = await Effect.runPromise(
        SwarmPlugin.setMemberTarget({
          dataDir,
          sessions: fake.service,
          directory: repoDir,
          sessionID: fake.rootID,
          name: "ops",
        }),
      )
      const opsLocal = localAgain.members.find((m) => m.name === "ops")
      expect(interruptedRemote).toBe(true)
      expect(opsLocal?.target).toBeUndefined()
      expect(opsLocal?.sessionID).toBe("")
      expect(remoteCalls).toContain("POST /api/session")
      expect(remoteCalls).toContain("POST /api/experimental/session/ses_remote_linux_01/wait")
    } finally {
      remoteServer.stop(true)
    }
  })

  test("auto-falls back to parent directory on remote LocationNotFoundError and backfills model from assistant response", async () => {
    await using dir = await tmpdir()
    const repoDir = path.join(dir.path, "repo")
    const dataDir = path.join(dir.path, "data")
    fs.mkdirSync(repoDir, { recursive: true })
    await initRepo(repoDir)

    const createdDirs: Array<string | undefined> = []
    const deletedSessions: string[] = []
    let promptCount = 0

    const remoteServer = Bun.serve({
      port: 0,
      async fetch(req) {
        const url = new URL(req.url)

        if (req.method === "POST" && url.pathname === "/api/session") {
          const body = (await req.json()) as { location?: { directory?: string } }
          createdDirs.push(body.location?.directory)
          const id = createdDirs.length === 1 ? "ses_remote_missing_dir" : "ses_remote_parent_dir"

          return Response.json({
            data: {
              id,
              ...(body.location?.directory ? { location: { directory: body.location.directory } } : {}),
            },
          })
        }

        if (req.method === "DELETE" && url.pathname.startsWith("/api/session/")) {
          deletedSessions.push(url.pathname.slice("/api/session/".length))

          return new Response(null, { status: 204 })
        }

        if (req.method === "POST" && url.pathname === "/api/session/ses_remote_missing_dir/prompt") {
          promptCount += 1

          return Response.json(
            {
              _tag: "LocationNotFoundError",
              location: { directory: "/tmp/not-created-yet" },
              message: "Location not found: /tmp/not-created-yet",
            },
            { status: 404 },
          )
        }

        if (req.method === "POST" && url.pathname === "/api/session/ses_remote_parent_dir/prompt") {
          promptCount += 1

          return Response.json({ ok: true })
        }

        if (req.method === "POST" && url.pathname === "/api/experimental/session/ses_remote_parent_dir/wait") {
          return Response.json({ ok: true })
        }

        if (req.method === "GET" && url.pathname === "/api/session/ses_remote_parent_dir/message") {
          return Response.json({
            data: [
              {
                id: "msg_r_fb_1",
                type: "assistant",
                model: { providerID: "pigutoken", id: "claude-sonnet-5-5" },
                time: { completed: Date.now() },
                content: [{ type: "text", text: "@leader Fallback succeeded and created directory." }],
              },
            ],
          })
        }

        return new Response("Not Found", { status: 404 })
      },
    })

    try {
      RemoteServer.register({
        key: "ssh:linux-fb",
        name: "linux-fb",
        url: remoteServer.url.origin,
      })

      const fake = makeFakeSessionService(repoDir)
      const bridged = Promise.withResolvers<Swarm.Snapshot>()
      const unsubscribe = SwarmPlugin.subscribe((event) => {
        if (event.swarmID === fake.rootID && event.snapshot.messages.some((m) => m.from === "ops")) {
          bridged.resolve(event.snapshot)
        }
      })

      await Effect.runPromise(
        SwarmPlugin.addWorker({
          dataDir,
          sessions: fake.service,
          directory: repoDir,
          sessionID: fake.rootID,
          callerName: "leader",
          name: "ops",
          brief: "Create /tmp/not-created-yet",
          serverKey: "linux-fb",
          targetDirectory: "/tmp/not-created-yet",
        }),
      )

      const settled = await bridged.promise
      unsubscribe()

      const ops = settled.members.find((m) => m.name === "ops")
      expect(createdDirs).toEqual(["/tmp/not-created-yet", "/tmp"])
      expect(deletedSessions).toContain("ses_remote_missing_dir")
      expect(promptCount).toBe(2)
      expect(ops?.status).toBe("waiting")
      expect(ops?.sessionID).toBe("ses_remote_parent_dir")
      expect(ops?.target?.directory).toBe("/tmp")
      expect(ops?.model).toBe("pigutoken/claude-sonnet-5-5")
    } finally {
      remoteServer.stop(true)
    }
  })

  test("preserves leader turn reply flag on addWorker brief, resolves child sessionID to root swarm, and excludes remote team workers from swarm tool visibility", async () => {
    await using dir = await tmpdir()
    const repoDir = path.join(dir.path, "repo")
    const dataDir = path.join(dir.path, "data")
    fs.mkdirSync(repoDir, { recursive: true })
    await initRepo(repoDir)

    const createdPermissions: Array<unknown> = []
    const fake = makeFakeSessionService(repoDir)
    const origCreate = fake.service.create
    const trackedService = {
      ...fake.service,
      create: (input: Parameters<Session.Interface["create"]>[0]) => {
        createdPermissions.push(input.permissions)
        return origCreate(input)
      },
    } as unknown as Session.Interface

    // Remote team worker metadata must NOT activate local swarm tools
    expect(
      SwarmTools.isSwarmSessionMetadata({
        [Subagent.COLLABORATION_MODE_METADATA_KEY]: "swarm",
        piguRemoteTeamWorker: true,
      }),
    ).toBe(false)
    expect(
      SwarmTools.isSwarmSessionMetadata({
        [Subagent.COLLABORATION_MODE_METADATA_KEY]: "swarm",
      }),
    ).toBe(true)

    // Leader adds a worker with a brief: brief must NOT suppress leader's own final assistant reply
    const added = await Effect.runPromise(
      SwarmPlugin.addWorker({
        dataDir,
        sessions: trackedService,
        directory: repoDir,
        sessionID: fake.rootID,
        callerName: "leader",
        name: "coder",
        brief: "Implement helper",
        workspace: "inherit",
      }),
    )
    expect(SwarmRuntime.postedInTurn.has(fake.rootID)).toBe(false)

    // Worker permissions must never contain an unrestricted wildcard allow rule
    const flattenedPerms = createdPermissions.flatMap((entry) => (Array.isArray(entry) ? entry : []))
    expect(
      flattenedPerms.some(
        (rule) =>
          typeof rule === "object" &&
          rule !== null &&
          (rule as Record<string, unknown>).action === "*" &&
          (rule as Record<string, unknown>).resource === "*" &&
          (rule as Record<string, unknown>).effect === "allow",
      ),
    ).toBe(false)

    // Calling getSnapshot with a child worker's sessionID resolves cleanly to the root swarm
    const workerSessionID = added.members.find((m) => m.name === "coder")?.sessionID
    expect(workerSessionID).toBeTruthy()
    const childView = await Effect.runPromise(
      SwarmPlugin.getSnapshot({
        dataDir,
        sessions: trackedService,
        directory: repoDir,
        sessionID: workerSessionID!,
      }),
    )
    expect(childView.swarmID).toBe(fake.rootID)
    expect(childView.members.map((m) => m.name)).toEqual(["leader", "coder"])
  })
})
