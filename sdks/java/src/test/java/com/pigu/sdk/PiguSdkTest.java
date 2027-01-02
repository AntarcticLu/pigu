package com.pigu.sdk;

import com.sun.net.httpserver.HttpServer;

import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Base64;
import java.util.Comparator;
import java.util.HexFormat;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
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
        testV13CapabilitiesAndAutoDownload(piguBin);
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

    private static void testV13CapabilitiesAndAutoDownload(String piguBin) throws Exception {
        HttpServer mock = startMockOpenAiServer();
        Path tmp = Files.createTempDirectory("pigu-sdk-java-v13-");
        try {
            Path emptyCfg = tmp.resolve("empty-cfg");
            Path dataDir = tmp.resolve("data");
            Path rpcData = tmp.resolve("rpc-data");
            Path wsDir = tmp.resolve("ws");
            Files.createDirectories(emptyCfg);
            Files.createDirectories(dataDir);
            Files.createDirectories(rpcData);
            Files.createDirectories(wsDir);
            Files.writeString(dataDir.resolve("pigu-mobile-robots.json"), "{\"robots\":[]}\n");
            Files.writeString(rpcData.resolve("pigu-mobile-robots.json"), "{\"robots\":[]}\n");

            String mockBaseUrl = "http://127.0.0.1:" + mock.getAddress().getPort() + "/v1";
            List<String> hookEvents = new ArrayList<>();

            // 1. Inline providers (NO pigu.json), toolProfile=chat, namespace isolation, hooks, attachments, responseFormat, usage
            try (PiguClient pigu = Pigu.spawn(PiguSpawnOptions.defaults()
                    .bin(piguBin)
                    .directory(wsDir.toString())
                    .dataDir(dataDir.toString())
                    .configDir(emptyCfg.toString())
                    .toolProfile("chat")
                    .autoApprove(true)
                    .addProvider(PiguJson.obj(
                            "id", "java-inline",
                            "protocol", "openai-chat",
                            "apiKey", "inline-key",
                            "baseUrl", mockBaseUrl,
                            "models", List.of("java-chat"),
                            "defaultModel", "java-chat"))
                    .beforePrompt((sid, payload) -> {
                        if (PiguJson.asString(payload.get("text")).contains("FORBIDDEN_JAVA")) {
                            throw new IllegalArgumentException("Blocked by Java hook");
                        }
                        hookEvents.add("before");
                        return payload;
                    })
                    .afterTurn(res -> {
                        Map<String, Object> u = PiguJson.asMap(res.get("usage"));
                        hookEvents.add("after:" + u.get("total"));
                    }))) {
                assertTrue(
                        pigu.providers().stream().anyMatch(p -> "java-inline".equals(PiguJson.asString(p.get("id")))),
                        "inline provider registered");

                pigu.memory().upsert(PiguJson.obj(
                        "scope", "global",
                        "namespace", "java_alice",
                        "title", "Alice",
                        "content", "JAVA-ALICE-MEM"));
                pigu.memory().upsert(PiguJson.obj(
                        "scope", "global",
                        "namespace", "java_bob",
                        "title", "Bob",
                        "content", "JAVA-BOB-MEM"));

                Map<String, Object> aliceSes = pigu.sessions().create(PiguJson.obj(
                        "namespace", "java_alice",
                        "toolProfile", "full",
                        "model", PiguJson.obj("providerID", "java-inline", "id", "java-chat")));
                Map<String, Object> bobSes = pigu.sessions().create(PiguJson.obj(
                        "namespace", "java_bob",
                        "model", PiguJson.obj("providerID", "java-inline", "id", "java-chat")));
                String aliceId = PiguJson.asString(aliceSes.get("id"));
                String bobId = PiguJson.asString(bobSes.get("id"));
                assertTrue("java_alice".equals(PiguJson.asString(aliceSes.get("namespace"))), "alice namespace");
                List<Map<String, Object>> aliceList = pigu.sessions().list(50, null, "java_alice");
                assertTrue(aliceList.size() == 1 && aliceId.equals(PiguJson.asString(aliceList.get(0).get("id"))),
                        "alice session list isolated");
                List<Map<String, Object>> bobList = pigu.sessions().list(50, null, "java_bob");
                assertTrue(bobList.size() == 1 && bobId.equals(PiguJson.asString(bobList.get(0).get("id"))),
                        "bob session list isolated");

                boolean blocked = false;
                try {
                    pigu.sessions().ask(aliceId, "Say FORBIDDEN_JAVA");
                } catch (IllegalArgumentException expected) {
                    blocked = true;
                }
                assertTrue(blocked, "beforePrompt hook blocked forbidden prompt");

                Path pngPath = wsDir.resolve("dot.png");
                Files.write(pngPath, Base64.getDecoder().decode(
                        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="));
                Map<String, Object> att = Pigu.attachmentFromFile(pngPath, null);
                assertTrue("image/png".equals(PiguJson.asString(att.get("mime"))), "attachment mime");

                Map<String, Object> res = pigu.sessions().ask(aliceId, PiguJson.obj(
                        "text", "Return structured audit JSON",
                        "files", List.of(att),
                        "reasoningEffort", "low",
                        "responseFormat", PiguJson.obj("type", "json_object")));
                assertTrue("succeeded".equals(PiguJson.asString(res.get("outcome"))), "ask succeeded");
                Map<String, Object> usage = PiguJson.asMap(res.get("usage"));
                assertTrue(Long.valueOf(70L).equals(usage.get("input")), "usage.input=70, got " + usage);
                assertTrue(Long.valueOf(20L).equals(usage.get("output")), "usage.output=20, got " + usage);
                assertTrue(Long.valueOf(90L).equals(usage.get("total")), "usage.total=90, got " + usage);
                Map<String, Object> parsed = PiguJson.asMap(res.get("json"));
                assertTrue(PiguJson.asBool(parsed.get("ok")), "json.ok");
                assertTrue(!PiguJson.asBool(parsed.get("hasBash")), "bash blocked by chat profile");
                assertTrue(PiguJson.asBool(parsed.get("hasImage")), "image forwarded");
                assertTrue(PiguJson.asBool(parsed.get("hasAliceMem")), "alice saw own memory");
                assertTrue(!PiguJson.asBool(parsed.get("hasBobMem")), "alice never saw bob memory");
                assertTrue(hookEvents.contains("before") && hookEvents.contains("after:90"), "hooks ran: " + hookEvents);
                System.out.println("[PASS] java_sdk.v13_sandbox_namespace_attachments_usage_hooks");
            }

            // 2. RPC parity under chat sandbox
            try (PiguRpc rpc = Pigu.rpc(PiguSpawnOptions.defaults()
                    .bin(piguBin)
                    .directory(wsDir.toString())
                    .dataDir(rpcData.toString())
                    .configDir(emptyCfg.toString())
                    .toolProfile("chat")
                    .namespace("java_rpc_ns")
                    .autoApprove(true)
                    .addProvider(PiguJson.obj(
                            "id", "java-rpc-inline",
                            "protocol", "openai-chat",
                            "apiKey", "k",
                            "baseUrl", mockBaseUrl,
                            "models", List.of("m"))))) {
                rpc.memory().upsert(PiguJson.obj(
                        "scope", "global",
                        "namespace", "java_rpc_ns",
                        "title", "RPC Rule",
                        "content", "Isolated RPC memory"));
                Map<String, Object> snap = rpc.memory().snapshot(PiguJson.obj("namespace", "java_rpc_ns"));
                assertTrue(PiguJson.asList(snap.get("items")).size() == 1, "rpc memory isolated");
                boolean fsBlocked = false;
                try {
                    rpc.fs().list(".");
                } catch (PiguRpcError expected) {
                    fsBlocked = expected.getMessage().contains("disabled under toolProfile");
                }
                assertTrue(fsBlocked, "rpc fs.list blocked under chat profile");
                System.out.println("[PASS] java_sdk.v13_rpc_parity_and_chat_sandbox");
            }

            // 3. PiguBinary.ensureBinary SHA-256 verification + tamper rejection (POSIX tar.gz)
            String osName = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
            if (!osName.contains("win")) {
                Path dlDir = tmp.resolve("dl");
                Path stageBin = dlDir.resolve("stage").resolve("bin");
                Path cacheDir = dlDir.resolve("cache");
                Files.createDirectories(stageBin);
                Files.createDirectories(cacheDir);
                Files.writeString(stageBin.resolve("pigu"), "#!/bin/sh\necho java-dl-ok\n");
                String rawArch = System.getProperty("os.arch", "").toLowerCase(Locale.ROOT);
                String arch = ("aarch64".equals(rawArch) || "arm64".equals(rawArch)) ? "arm64" : "x64";
                String osSlug = (osName.contains("mac") || osName.contains("darwin")) ? "darwin" : "linux";
                String assetName = "pigu-cli-" + osSlug + "-" + arch + ".tar.gz";
                Path archivePath = dlDir.resolve(assetName);
                int tarExit = new ProcessBuilder(
                        "tar", "-czf", archivePath.toString(), "-C", dlDir.resolve("stage").toString(), ".")
                        .start()
                        .waitFor();
                assertTrue(tarExit == 0, "tar created archive");
                byte[] archiveBytes = Files.readAllBytes(archivePath);
                String sha = HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(archiveBytes));
                AtomicBoolean badHash = new AtomicBoolean(false);

                HttpServer dlSrv = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
                dlSrv.createContext("/" + assetName, ex -> {
                    ex.sendResponseHeaders(200, archiveBytes.length);
                    try (OutputStream os = ex.getResponseBody()) {
                        os.write(archiveBytes);
                    }
                });
                dlSrv.createContext("/SHA256SUMS.txt", ex -> {
                    String digest = badHash.get() ? "0".repeat(64) : sha;
                    byte[] body = (digest + "  " + assetName + "\n").getBytes(StandardCharsets.UTF_8);
                    ex.sendResponseHeaders(200, body.length);
                    try (OutputStream os = ex.getResponseBody()) {
                        os.write(body);
                    }
                });
                dlSrv.start();
                try {
                    String base = "http://127.0.0.1:" + dlSrv.getAddress().getPort();
                    String installed = PiguBinary.ensureBinary("1.3.0-java", base, cacheDir, true);
                    assertTrue(Files.readString(Path.of(installed)).contains("java-dl-ok"), "installed stub content");

                    badHash.set(true);
                    boolean rejected = false;
                    try {
                        PiguBinary.ensureBinary("1.3.0-bad", base, cacheDir, true);
                    } catch (IllegalStateException expected) {
                        rejected = expected.getMessage().contains("SHA-256 mismatch");
                    }
                    assertTrue(rejected, "tampered checksum rejected");
                    System.out.println("[PASS] java_sdk.v13_auto_download_sha256");
                } finally {
                    dlSrv.stop(0);
                }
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
                Map<String, Object> respFmt = PiguJson.asMap(body.get("response_format"));
                String fmtType = PiguJson.asString(respFmt.get("type"));
                boolean isJsonFmt = "json_object".equals(fmtType) || "json_schema".equals(fmtType);
                boolean hasBash = tools.stream().anyMatch(t ->
                        "bash".equals(PiguJson.asString(PiguJson.asMap(t.get("function")).get("name"))));
                boolean hasImage = messages.stream().anyMatch(m -> {
                    if (!"user".equals(PiguJson.asString(m.get("role")))) return false;
                    if (!(m.get("content") instanceof List<?> parts)) return false;
                    return parts.stream().anyMatch(p -> "image_url".equals(PiguJson.asString(PiguJson.asMap(p).get("type"))));
                });
                String reply = isJsonFmt
                        ? PiguJson.stringify(PiguJson.obj(
                                "ok", true,
                                "hasBash", hasBash,
                                "hasImage", hasImage,
                                "hasAliceMem", sysText.toString().contains("JAVA-ALICE-MEM"),
                                "hasBobMem", sysText.toString().contains("JAVA-BOB-MEM")))
                        : "JAVA-KERNEL-OK | tool=" + toolOut + " | hasPersona=" + hasPersona;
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
                        "choices", List.of(PiguJson.obj("index", 0, "delta", PiguJson.obj(), "finish_reason", "stop")),
                        "usage", PiguJson.obj("prompt_tokens", 70, "completion_tokens", 20, "total_tokens", 90)));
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
