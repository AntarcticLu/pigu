# `pigu-sdk` (Python)

Zero-dependency Python SDK (Python 3.9+ standard library only) for the pure-Rust **Pigu** AI workspace kernel.

Supports both:
- **`Pigu.spawn()` / `Pigu.connect()`**: HTTP + Server-Sent Events (`pigu serve` / `pigu service`)
- **`PiguRpc.spawn()`**: Zero-port full-duplex stdio JSON-RPC 2.0 (`pigu rpc`)

## Quickstart

```python
from pigu_sdk import Pigu

with Pigu.spawn(auto_approve=True) as pigu:
    pigu.agents.register(
        id="ops-ai",
        name="SRE Assistant",
        prompt="You are an SRE specialist. Always inspect live metrics before answering.",
    )

    @pigu.tool(
        name="query_metrics",
        description="Query live QPS and error rate for a service",
        parameters={
            "type": "object",
            "properties": {"service": {"type": "string"}},
            "required": ["service"],
        },
    )
    def query_metrics(args):
        return {"service": args["service"], "qps": 1240, "errorRate": "0.02%"}

    session = pigu.sessions.create(agent="ops-ai")
    result = pigu.sessions.ask(session["id"], "Check payment service health")
    print(result["text"])
```

## Full Agent Harness Primitives

`PiguClient` exposes the full Pigu workspace harness with zero third-party dependencies:

- **`pigu.agents` / `@pigu.tool`**: custom agent personas and Python callback tools
- **`pigu.memory`**: `snapshot()`, `upsert()`, `toggle()`, `remove()` (Markdown persistent memory)
- **`pigu.skills`**: `list(directory?)`, `attach(session_id, name=..., text=...)`
- **`pigu.mcp`**: `list()`, `add()`, `remove()`, `connect()`, `disconnect()`, `resources()`
- **`pigu.swarm` / `pigu.subagent`**: multi-agent orchestration and subagent management
- **`pigu.sessions`**: `create`, `ask`, `stream`, `compact`, `fork`, `revert_stage/commit`, `move`, `generate` (`/btw`), `command`, `shell`
- **`pigu.permissions` / `pigu.forms` / `pigu.fs` / `pigu.vcs` / `pigu.websearch`**

## Zero-Port Stdio JSON-RPC (`pigu rpc`)

```python
from pigu_sdk import PiguRpc

with PiguRpc.spawn(auto_approve=True) as rpc:
    session = rpc.sessions.create(system="Answer in one sentence.")
    result = rpc.sessions.ask(session["id"], "Hello!")
    print(result["text"])
```
