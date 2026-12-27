# `pigu-sdk` (Java 17+)

Zero-dependency Java 17+ SDK (JDK standard library only — `java.net.http.HttpClient`, `ProcessBuilder`, built-in RFC 8259 JSON codec) for the pure-Rust **Pigu** AI workspace kernel.

Supports both:
- **`Pigu.spawn(...)` / `Pigu.connect(...)`**: HTTP + Server-Sent Events (`pigu serve` / `pigu service`)
- **`Pigu.rpc(...)` / `PiguRpc.spawn(...)`**: Zero-port full-duplex stdio JSON-RPC 2.0 (`pigu rpc`)

## Quickstart (HTTP / SSE + Lambda Callback Tool)

```java
import com.pigu.sdk.Pigu;
import com.pigu.sdk.PiguClient;
import com.pigu.sdk.PiguJson;
import com.pigu.sdk.PiguSpawnOptions;

import java.util.Map;

try (PiguClient pigu = Pigu.spawn(PiguSpawnOptions.defaults().autoApprove(true))) {
    // 1. Register your custom AI persona
    pigu.agents().register(PiguJson.obj(
        "id", "ops-ai",
        "name", "SRE Assistant",
        "prompt", "You are an SRE specialist. Always inspect live metrics before answering."
    ));

    // 2. Register a Java lambda as a model-callable tool
    pigu.tools().register(
        "query_metrics",
        "Query live QPS and error rate for a service",
        PiguJson.obj(
            "type", "object",
            "properties", PiguJson.obj("service", PiguJson.obj("type", "string")),
            "required", java.util.List.of("service")
        ),
        input -> PiguJson.obj(
            "service", PiguJson.asString(input.get("service")),
            "qps", 1240,
            "errorRate", "0.02%"
        )
    );

    // 3. Create session and ask
    Map<String, Object> session = pigu.sessions().create(PiguJson.obj("agent", "ops-ai"));
    String sessionId = PiguJson.asString(session.get("id"));
    Map<String, Object> result = pigu.sessions().ask(sessionId, "Check payment service health");
    System.out.println(result.get("text"));
}
```

## Full Agent Harness Primitives

`PiguClient` exposes the full Pigu workspace harness with zero external dependencies:

- **`pigu.agents()` / `pigu.tools()`**: custom agent personas and live Java lambda callback tools
- **`pigu.memory()`**: `snapshot()`, `upsert()`, `toggle()`, `remove()`
- **`pigu.skills()`**: `list(directory)`, `attach(sessionId, name, text)`
- **`pigu.mcp()`**: `list()`, `add()`, `remove()`, `connect()`, `disconnect()`, `resources()`
- **`pigu.swarm()` / `pigu.subagent()`**: multi-agent coordination with Git worktree isolation
- **`pigu.sessions()`**: `create`, `ask`, `stream`, `compact`, `fork`, `revertStage/Clear/Commit`, `move`, `generate` (`/btw`), `command`, `shell`
- **`pigu.permissions()` / `pigu.forms()` / `pigu.fs()` / `pigu.vcs()` / `pigu.websearch()`**

## Zero-Port Stdio JSON-RPC (`pigu rpc`)

```java
try (PiguRpc rpc = Pigu.rpc(PiguSpawnOptions.defaults().autoApprove(true))) {
    Map<String, Object> session = rpc.sessions().create(PiguJson.obj("system", "Answer in one sentence."));
    Map<String, Object> result = rpc.sessions().ask(PiguJson.asString(session.get("id")), "Hello!");
    System.out.println(result.get("text"));
}
```

## Compiling & Running Tests (No Maven Required)

```bash
javac --release 17 -d out \
  sdks/java/src/main/java/com/pigu/sdk/*.java \
  sdks/java/src/test/java/com/pigu/sdk/PiguSdkTest.java
java -cp out com.pigu.sdk.PiguSdkTest
```
