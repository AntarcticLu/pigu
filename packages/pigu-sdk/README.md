# `@pigu/sdk`

Zero-dependency TypeScript / JavaScript SDK for the pure-Rust **Pigu** AI workspace kernel (`pigu serve` HTTP/SSE and `pigu rpc` stdio JSON-RPC).

Use Pigu as your agent kernel (multi-provider cloud models, 9 native CLI engines, persistent SQLite sessions, context compaction, files/shell/MCP/skills/memory/multi-agent Swarm) and add your own **custom agent persona**, **business tools**, and **UI / approval flow** in a few lines of code.

## Quickstart (HTTP / SSE)

```ts
import { Pigu } from "@pigu/sdk"

await using pigu = await Pigu.spawn({ autoApprove: true })

// 1. Register your domain-specific AI persona
await pigu.agents.register({
  id: "ops-ai",
  name: "SRE Assistant",
  prompt: "You are an SRE specialist. Always inspect live metrics before answering.",
})

// 2. Register a local TypeScript function as a model-callable tool
await pigu.tools.register({
  name: "query_metrics",
  description: "Query live QPS and error rate for a service",
  parameters: {
    type: "object",
    properties: { service: { type: "string" } },
    required: ["service"],
  },
  execute: async (input) => {
    const service = typeof input === "object" && input && !Array.isArray(input) ? String(input.service) : "unknown"
    return { service, qps: 1240, errorRate: "0.02%" }
  },
})

// 3. Stream a response
const session = await pigu.sessions.create({
  agent: "ops-ai",
  directory: process.cwd(),
})
for await (const chunk of pigu.sessions.stream(session.id, "Check payment service health")) {
  if (chunk.type === "text") process.stdout.write(chunk.delta)
}
```

## Zero-Port Stdio JSON-RPC (`pigu rpc`)

```ts
import { Pigu } from "@pigu/sdk"

await using rpc = await Pigu.rpc({ autoApprove: true })
const session = await rpc.sessions.create({ system: "Answer in one concise sentence." })
const result = await rpc.sessions.ask(session.id, "Summarize this repository")
console.log(result.text)
```

## Full Agent Harness Primitives

Beyond custom agents and callback tools, `PiguClient` exposes the full Pigu workspace harness:

- **`pigu.memory`**: `snapshot()`, `upsert()`, `toggle()`, `remove()` (Markdown persistent memory injected into sessions)
- **`pigu.skills`**: `list(directory?)`, `attach(sessionID, skill)` (auto-discovers `.agents/skills/*/SKILL.md` and global skills)
- **`pigu.mcp`**: `list()`, `add()`, `remove()`, `connect()`, `disconnect()`, `resources()`
- **`pigu.swarm` / `pigu.subagent`**: multi-agent coordination with Git worktree isolation
- **`pigu.sessions`**: `create`, `ask`, `stream`, `compact`, `fork`, `revertStage/Commit`, `move`, `generate` (`/btw`), `command`, `shell`
- **`pigu.permissions` / `pigu.forms`**: interactive approval hooks (`onRequest`) and user question forms
- **`pigu.fs` / `pigu.vcs` / `pigu.websearch`**: confined workspace files, Git status/diff/branches, and web search

## Connecting to an Existing Daemon

```ts
import { Pigu } from "@pigu/sdk"

// Auto-discovers ~/.local/state/pigu/service.json or PIGU_SERVER_URL / PIGU_SERVER_PASSWORD
await using pigu = await Pigu.connect()
console.log(await pigu.openapi())
```
