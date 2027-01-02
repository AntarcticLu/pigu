# Pigu SDK Starter Examples

Three minimal, zero-bloat runnable applications demonstrating how to build custom AI products on top of Pigu's `< 6 MB` pure-Rust Agent Harness kernel in TypeScript, Python, and Java:

| Example | Language | Demonstrates |
| :--- | :--- | :--- |
| [`mini-chatgpt-ts/`](./mini-chatgpt-ts) | TypeScript (Bun / Node 20+) | Multi-user ChatGPT HTTP backend + Web UI with `namespace` isolation, `toolProfile: "chat"` host sandbox, SSE streaming, image attachments, persistent per-user memory, and `beforePrompt` / `afterTurn` quota & token usage hooks. |
| [`support-agent-python/`](./support-agent-python) | Python 3.9+ (0 deps) | Customer-support Agent with `@client.tool` Python callback tools, `toolProfile="chat"`, `namespace` memory isolation, and `response_format` JSON Schema structured output. |
| [`enterprise-agent-java/`](./enterprise-agent-java) | Java 17+ (0 deps) | Enterprise approval Agent with Java lambda callback tools, `namespace` tenant isolation, `toolProfile("chat")`, `beforePrompt`/`afterTurn` audit hooks, and per-turn token usage accounting. |

## Prerequisites

- A compiled or installed `pigu` binary on `PATH` (or set `PIGU_BIN=/path/to/pigu`, or pass `autoDownload: true` once `pigu-cli-*` assets are published).
- At least one configured cloud provider (via `~/.config/pigu/pigu.json`, `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `PIGUTOKEN_API_KEY`, or inline `providers` option).
