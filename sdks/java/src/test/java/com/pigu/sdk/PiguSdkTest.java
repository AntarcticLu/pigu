package com.pigu.sdk;

import com.sun.net.httpserver.HttpServer;

import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Self-contained zero-dependency end-to-end test suite for the Java 17+ Pigu SDK driving the real
 * compiled pure-Rust {@code pigu} binary.
 *
 * <p>Run without arguments for deterministic mock-LLM full Harness E2E tests, or pass {@code --live}
 * to also verify live cloud models ({@code pigutoken/claude-sonnet-4-6} and {@code pigutoken/gpt-5.6-sol})
 * calling Java lambda callback tools over HTTP/SSE and zero-port stdio JSON-RPC.
 */
public final class PiguSdkTest {
    private static String resolvePiguBin() {
        String envBin = System.getenv("PIGU_BIN");
        if (envBin != null && !envBin.isEmpty()) {
            return envBin;
        }
        Path cur = Path.of("").toAbsolutePath();
        while (cur != null) {
            Path debugBin = cur.resolve("target").resolve("debug").resolve("pigu");
            if (Files.isExecutable(debugBin)) {
                return debugBin.toString();
            }
            Path releaseBin = cur.resolve("target").resolve("release").resolve("pigu");
            if (Files.isExecutable(releaseBin)) {
                return releaseBin.toString();
            }
            cur = cur.getParent();
        }
        return "pigu";
    }

    public static void main(String[] args) throws Exception {
        boolean runLive = false;
        for (String arg : args) {
            if ("--live".equals(arg)) {
                runLive = true;
            }
        }

        String piguBin = resolvePiguBin();

        testJsonRoundtrip();
        testMockHarnessHttpAndRpc(piguBin);
        if (runLive) {
            testLiveOnlineModels(piguBin);
        }
        System.out.println("\nALL JAVA SDK TESTS PASSED!");
    }

    private static void assertTrue(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError("Assertion failed: " + message);
        }
    }

    private static void testJsonRoundtrip() {
        Map<String, Object> sample = PiguJson.obj(
                "str", "hello \"world\" \n 中文 😀",
                "num", 42,
                "dbl", 3.14,
                "bool", true,
                "nil", null,
                "list", List.of("a", 2, PiguJson.obj("nested", false)));
        String encoded = PiguJson.stringify(sample);
        Map<String, Object> decoded = PiguJson.asMap(PiguJson.parse(encoded));
        assertTrue("hello \"world\" \n 中文 😀".equals(decoded.get("str")), "unicode/escape roundtrip");
        assertTrue(Long.valueOf(42L).equals(decoded.get("num")), "int roundtrip");
        assertTrue(Boolean.TRUE.equals(decoded.get("bool")), "bool roundtrip");
        assertTrue(decoded.containsKey("nil") && decoded.get("nil") == null, "null roundtrip");
        assertTrue(PiguJson.asList(decoded.get("list")).size() == 3, "list roundtrip");
        System.out.println("[PASS] java.json_rfc8259_roundtrip");
    }

    private static void testMockHarnessHttpAndRpc(String piguBin) throws Exception {
        HttpServer mock = startMockOpenAiServer();
        Path tmp = Files.createTempDirectory("pigu-sdk-java-");
        try {
            Path cfgDir = tmp.resolve("config");
            Path httpData = tmp.resolve("http-data");
            Path rpcData = tmp.resolve("rpc-data");
            Path wsDir = tmp.resolve("ws");
            Files.createDirectories(cfgDir);
            Files.createDirectories(httpData);
            Files.createDirectories(rpcData);
            Files.createDirectories(wsDir);
            Files.writeString(httpData.resolve("pigu-mobile-robots.json"), "{\"robots\":[]}\n");
            Files.writeString(rpcData.resolve("pigu-mobile-robots.json"), "{\"robots\":[]}\n");

            String mockBaseUrl = "http://127.0.0.1:" + mock.getAddress().getPort() + "/v1";
            Map<String, Object> piguCfg = PiguJson.obj(
                    "model", "mockllm/mock-chat",
                    "provider", PiguJson.obj(
                            "mockllm", PiguJson.obj(
                                    "options", PiguJson.obj("baseURL", mockBaseUrl, "apiKey", "test-key"),
                                    "models", PiguJson.obj("mock-chat", PiguJson.obj("name", "Mock Chat")))));
            Files.writeString(cfgDir.resolve("pigu.json"), PiguJson.stringify(piguCfg));

            // 1. HTTP/SSE Pigu.spawn + full Agent Harness primitives + Java lambda callback tool
            try (PiguClient pigu = Pigu.spawn(PiguSpawnOptions.defaults()
                    .bin(piguBin)
                    .directory(wsDir.toString())
                    .dataDir(httpData.toString())
                    .configDir(cfgDir.toString())
                    .autoApprove(true))) {
                Map<String, Object> health = pigu.health();
                assertTrue(PiguJson.asBool(health.get("healthy")), "health.healthy");
                assertTrue("pigu-rust".equals(PiguJson.asString(health.get("engine"))), "health.engine");
                assertTrue("3.1.0".equals(PiguJson.asString(pigu.openapi().get("openapi"))), "openapi 3.1.0");

                Map<String, Object> agent = pigu.agents().register(PiguJson.obj(
                        "id", "java-sre",
                        "name", "Java SRE",
                        "prompt", "Java Persona: inspect inventory before answering."));
                assertTrue("java-sre".equals(PiguJson.asString(agent.get("id"))), "agent.register");

                AtomicReference<String> invokedSku = new AtomicReference<>("");
                pigu.tools().register(
                        "java_lookup",
                        "Look up warehouse inventory by SKU",
                        PiguJson.obj(
                                "type", "object",
                                "properties", PiguJson.obj("sku", PiguJson.obj("type", "string")),
                                "required", List.of("sku")),
                        input -> {
                            String sku = PiguJson.asString(input.get("sku"));
                            invokedSku.set(sku);
                            return PiguJson.obj("sku", sku, "stock", 77, "warehouse", "HZ-09");
                        });

                Map<String, Object> session = pigu.sessions().create(PiguJson.obj(
                        "agent", "java-sre",
                        "directory", wsDir.toString(),
                        "model", PiguJson.obj("providerID", "mockllm", "id", "mock-chat")));
                String sid = PiguJson.asString(session.get("id"));
                Map<String, Object> res = pigu.sessions().ask(sid, "Check SKU-555 stock");
                String replyText = PiguJson.asString(res.get("text"));
                assertTrue("succeeded".equals(PiguJson.asString(res.get("outcome"))), "ask succeeded");
                assertTrue("SKU-555".equals(invokedSku.get()), "callback received SKU-555");
                assertTrue(replyText.contains("JAVA-KERNEL-OK"), "reply contains JAVA-KERNEL-OK: " + replyText);
                assertTrue(replyText.contains("HZ-09"), "reply contains HZ-09: " + replyText);
                assertTrue(replyText.contains("hasPersona=true"), "reply hasPersona=true: " + replyText);

                pigu.tools().unregister("java_lookup");
                pigu.agents().remove("java-sre");

                // Full Harness namespaces: memory, skills, mcp, swarm, subagent, fs, vcs, websearch, fork, generate
                Map<String, Object> mem = pigu.memory().upsert(PiguJson.obj(
                        "scope", "project",
                        "directory", wsDir.toString(),
                        "title", "Java Style",
                        "content", "Zero runtime dependencies.",
                        "category", "convention"));
                String memId = PiguJson.asString(mem.get("id"));
                assertTrue(memId.startsWith("mem_"), "memory.upsert id");
                Map<String, Object> memSnap = pigu.memory().snapshot(PiguJson.obj("directory", wsDir.toString()));
                assertTrue(memSnap.get("items") instanceof List<?>, "memory.snapshot items");
                pigu.memory().toggle(memId, false, null);
                assertTrue(pigu.memory().remove(memId), "memory.remove");

                Path skillDir = wsDir.resolve(".agents").resolve("skills").resolve("java-audit");
                Files.createDirectories(skillDir);
                Files.writeString(
                        skillDir.resolve("SKILL.md"),
                        "---\nname: java-audit\ndescription: Audit Java projects\n---\nRun javac and tests.\n");
                List<Map<String, Object>> skills = pigu.skills().list(wsDir.toString());
                assertTrue(
                        skills.stream().anyMatch(s -> "java-audit".equals(PiguJson.asString(s.get("name")))),
                        "skills.list discovered java-audit");
                pigu.skills().attach(sid, "java-audit", "Run javac and tests.");

                Map<String, Object> mcpRes = pigu.mcp().resources();
                assertTrue(mcpRes.containsKey("resources") && mcpRes.containsKey("templates"), "mcp.resources");
                assertTrue(pigu.swarm().snapshot(sid) != null, "swarm.snapshot");
                assertTrue(pigu.subagent().snapshot() != null, "subagent.snapshot");

                pigu.fs().write("java_note.txt", "pigu-java-harness-ok");
                assertTrue(pigu.fs().read("java_note.txt").contains("pigu-java-harness-ok"), "fs.read");
                assertTrue(
                        pigu.fs().list(".").stream().anyMatch(e -> "java_note.txt".equals(PiguJson.asString(e.get("path")))),
                        "fs.list");

                pigu.vcs().init();
                assertTrue(!pigu.vcs().status().isEmpty(), "vcs.status non-empty");
                assertTrue(pigu.websearch().providers() != null, "websearch.providers");

                Map<String, Object> forked = pigu.sessions().fork(sid, null);
                assertTrue(!sid.equals(PiguJson.asString(forked.get("id"))), "sessions.fork");
                Map<String, Object> btw = pigu.sessions().generate(sid, "Say hi");
                assertTrue(btw.get("text") instanceof String, "sessions.generate");
                System.out.println("[PASS] java_sdk.http_full_harness_and_callback_tool");
            }

            // 2. Zero-port stdio PiguRpc + live Java lambda callback tool
            try (PiguRpc rpc = Pigu.rpc(PiguSpawnOptions.defaults()
                    .bin(piguBin)
                    .directory(wsDir.toString())
                    .dataDir(rpcData.toString())
                    .configDir(cfgDir.toString())
                    .autoApprove(true))) {
                assertTrue(rpc.ping(), "rpc.ping");
                rpc.agents().register(PiguJson.obj(
                        "id", "java-rpc-sre",
                        "name", "Java RPC SRE",
                        "prompt", "Java Persona over stdio RPC."));

                AtomicReference<String> rpcSku = new AtomicReference<>("");
                rpc.tools().register(
                        "java_lookup",
                        "Look up SKU over stdio RPC",
                        PiguJson.obj(
                                "type", "object",
                                "properties", PiguJson.obj("sku", PiguJson.obj("type", "string")),
                                "required", List.of("sku")),
                        input -> {
                            String sku = PiguJson.asString(input.get("sku"));
                            rpcSku.set(sku);
                            return PiguJson.obj("sku", sku, "transport", "java-stdio-rpc");
                        });

                Map<String, Object> session = rpc.sessions().create(PiguJson.obj(
                        "agent", "java-rpc-sre",
                        "directory", wsDir.toString(),
                        "model", PiguJson.obj("providerID", "mockllm", "id", "mock-chat")));
                Map<String, Object> res = rpc.sessions().ask(PiguJson.asString(session.get("id")), "Check SKU-555 via RPC");
                String txt = PiguJson.asString(res.get("text"));
                assertTrue("succeeded".equals(PiguJson.asString(res.get("outcome"))), "rpc ask succeeded");
                assertTrue("SKU-555".equals(rpcSku.get()), "rpc callback received SKU-555");
                assertTrue(txt.contains("java-stdio-rpc"), "rpc reply contains java-stdio-rpc: " + txt);
                assertTrue(txt.contains("hasPersona=true"), "rpc reply hasPersona=true: " + txt);
                System.out.println("[PASS] java_sdk.stdio_rpc_callback_tool");
            }
        } finally {
            mock.stop(0);
            deleteRecursive(tmp);
        }
    }

    private static void testLiveOnlineModels(String piguBin) throws Exception {
        Path tmp = Files.createTempDirectory("pigu-sdk-java-live-");
        try {
            Path cfgDir = tmp.resolve("config");
            Path httpData = tmp.resolve("http-data");
            Path rpcData = tmp.resolve("rpc-data");
            Path wsDir = tmp.resolve("ws");
            Files.createDirectories(cfgDir);
            Files.createDirectories(httpData);
            Files.createDirectories(rpcData);
            Files.createDirectories(wsDir);
            Files.writeString(httpData.resolve("pigu-mobile-robots.json"), "{\"robots\":[]}\n");
            Files.writeString(rpcData.resolve("pigu-mobile-robots.json"), "{\"robots\":[]}\n");

            Path realCfg = Path.of(System.getProperty("user.home"), ".config", "pigu");
            for (String f : List.of("pigu.json", "pigu-model-protocols.json", "pigu-multimodal.json")) {
                Path src = realCfg.resolve(f);
                if (Files.isRegularFile(src)) {
                    Files.copy(src, cfgDir.resolve(f));
                }
            }

            // Live 1: HTTP/SSE + real pigutoken/claude-sonnet-4-6 invoking Java lambda tool
            try (PiguClient pigu = Pigu.spawn(PiguSpawnOptions.defaults()
                    .bin(piguBin)
                    .directory(wsDir.toString())
                    .dataDir(httpData.toString())
                    .configDir(cfgDir.toString())
                    .autoApprove(true))) {
                pigu.agents().register(PiguJson.obj(
                        "id", "java-live-http",
                        "name", "Java Live HTTP Agent",
                        "prompt", "You MUST call `java_get_code` to answer code queries. Never guess."));
                AtomicReference<String> calledKey = new AtomicReference<>("");
                pigu.tools().register(
                        "java_get_code",
                        "Returns the verification code for a given key.",
                        PiguJson.obj(
                                "type", "object",
                                "properties", PiguJson.obj("key", PiguJson.obj("type", "string")),
                                "required", List.of("key")),
                        input -> {
                            String key = PiguJson.asString(input.get("key"));
                            calledKey.set(key);
                            return PiguJson.obj("key", key, "code", "JAVA-HTTP-LIVE-6180");
                        });

                Map<String, Object> ses = pigu.sessions().create(PiguJson.obj(
                        "agent", "java-live-http",
                        "directory", wsDir.toString(),
                        "model", PiguJson.obj("providerID", "pigutoken", "id", "claude-sonnet-4-6", "variant", "low")));
                Map<String, Object> res = pigu.sessions().ask(
                        PiguJson.asString(ses.get("id")),
                        "Call java_get_code with key='gamma' and reply with ONLY the exact code string.");
                String txt = PiguJson.asString(res.get("text"));
                assertTrue("succeeded".equals(PiguJson.asString(res.get("outcome"))), "live http succeeded: " + res);
                assertTrue("gamma".equalsIgnoreCase(calledKey.get()), "live http callback key=" + calledKey.get());
                assertTrue(txt.contains("JAVA-HTTP-LIVE-6180"), "live http text=" + txt);
                System.out.println("[PASS] java_sdk.http_live_claude_lambda_tool: key=" + calledKey.get() + " text=" + txt.trim());
            }

            // Live 2: zero-port stdio PiguRpc + real pigutoken/gpt-5.6-sol invoking Java lambda tool
            try (PiguRpc rpc = Pigu.rpc(PiguSpawnOptions.defaults()
                    .bin(piguBin)
                    .directory(wsDir.toString())
                    .dataDir(rpcData.toString())
                    .configDir(cfgDir.toString())
                    .autoApprove(true))) {
                rpc.agents().register(PiguJson.obj(
                        "id", "java-live-rpc",
                        "name", "Java Live RPC Agent",
                        "prompt", "You MUST call `java_get_code` to answer code queries. Never guess."));
                AtomicReference<String> calledKey = new AtomicReference<>("");
                rpc.tools().register(
                        "java_get_code",
                        "Returns the verification code for a given key.",
                        PiguJson.obj(
                                "type", "object",
                                "properties", PiguJson.obj("key", PiguJson.obj("type", "string")),
                                "required", List.of("key")),
                        input -> {
                            String key = PiguJson.asString(input.get("key"));
                            calledKey.set(key);
                            return PiguJson.obj("key", key, "code", "JAVA-RPC-LIVE-7331");
                        });

                Map<String, Object> ses = rpc.sessions().create(PiguJson.obj(
                        "agent", "java-live-rpc",
                        "directory", wsDir.toString(),
                        "model", PiguJson.obj("providerID", "pigutoken", "id", "gpt-5.6-sol", "variant", "low")));
                Map<String, Object> res = rpc.sessions().ask(
                        PiguJson.asString(ses.get("id")),
                        "Call java_get_code with key='delta' and reply with ONLY the exact code string.");
                String txt = PiguJson.asString(res.get("text"));
                assertTrue("succeeded".equals(PiguJson.asString(res.get("outcome"))), "live rpc succeeded: " + res);
                assertTrue("delta".equalsIgnoreCase(calledKey.get()), "live rpc callback key=" + calledKey.get());
                assertTrue(txt.contains("JAVA-RPC-LIVE-7331"), "live rpc text=" + txt);
                System.out.println("[PASS] java_sdk.stdio_rpc_live_gpt56_lambda_tool: key=" + calledKey.get() + " text=" + txt.trim());
            }
        } finally {
            deleteRecursive(tmp);
        }
    }

    private static HttpServer startMockOpenAiServer() throws IOException {
        HttpServer srv = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        srv.createContext("/v1/chat/completions", exchange -> {
            String raw = new String(exchange.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
            Map<String, Object> body = PiguJson.asMap(PiguJson.parse(raw));
            List<Map<String, Object>> messages = PiguJson.asMapList(body.get("messages"));
            List<Map<String, Object>> tools = PiguJson.asMapList(body.get("tools"));

            Map<String, Object> toolMsg = null;
            StringBuilder sysText = new StringBuilder();
            for (Map<String, Object> m : messages) {
                String role = PiguJson.asString(m.get("role"));
                if ("tool".equals(role)) {
                    toolMsg = m;
                } else if ("system".equals(role)) {
                    sysText.append(PiguJson.asString(m.get("content"))).append('\n');
                }
            }
            boolean hasJavaTool = tools.stream().anyMatch(t ->
                    "java_lookup".equals(PiguJson.asString(PiguJson.asMap(t.get("function")).get("name"))));

            List<Map<String, Object>> chunks = new ArrayList<>();
            if (toolMsg == null && hasJavaTool) {
                chunks.add(PiguJson.obj(
                        "id", "cmpl-java-tool",
                        "object", "chat.completion.chunk",
                        "choices", List.of(PiguJson.obj(
                                "index", 0,
                                "delta", PiguJson.obj(
                                        "role", "assistant",
                                        "tool_calls", List.of(PiguJson.obj(
                                                "index", 0,
                                                "id", "call_java_1",
                                                "type", "function",
                                                "function", PiguJson.obj(
                                                        "name", "java_lookup",
                                                        "arguments", PiguJson.stringify(PiguJson.obj("sku", "SKU-555")))))),
                                "finish_reason", null))));
                chunks.add(PiguJson.obj(
                        "id", "cmpl-java-tool",
                        "object", "chat.completion.chunk",
                        "choices", List.of(PiguJson.obj("index", 0, "delta", PiguJson.obj(), "finish_reason", "tool_calls"))));
            } else {
                String toolOut = toolMsg != null ? PiguJson.asString(toolMsg.get("content")) : "no-tool";
                boolean hasPersona = sysText.toString().contains("Java Persona");
                String reply = "JAVA-KERNEL-OK | tool=" + toolOut + " | hasPersona=" + hasPersona;
                chunks.add(PiguJson.obj(
                        "id", "cmpl-java-final",
                        "object", "chat.completion.chunk",
                        "choices", List.of(PiguJson.obj(
                                "index", 0,
                                "delta", PiguJson.obj("role", "assistant", "content", reply),
                                "finish_reason", null))));
                chunks.add(PiguJson.obj(
                        "id", "cmpl-java-final",
                        "object", "chat.completion.chunk",
                        "choices", List.of(PiguJson.obj("index", 0, "delta", PiguJson.obj(), "finish_reason", "stop"))));
            }

            StringBuilder sse = new StringBuilder();
            for (Map<String, Object> c : chunks) {
                sse.append("data: ").append(PiguJson.stringify(c)).append("\n\n");
            }
            sse.append("data: [DONE]\n\n");
            byte[] out = sse.toString().getBytes(StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "text/event-stream");
            exchange.sendResponseHeaders(200, out.length);
            try (OutputStream os = exchange.getResponseBody()) {
                os.write(out);
            }
        });
        srv.start();
        return srv;
    }

    private static void deleteRecursive(Path root) {
        try (var stream = Files.walk(root)) {
            stream.sorted(Comparator.reverseOrder()).forEach(p -> {
                try {
                    Files.deleteIfExists(p);
                } catch (IOException ignored) {
                    // ignore
                }
            });
        } catch (IOException ignored) {
            // ignore
        }
    }
}
