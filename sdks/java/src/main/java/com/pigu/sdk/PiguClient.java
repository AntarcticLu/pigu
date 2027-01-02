package com.pigu.sdk;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.net.InetSocketAddress;
import java.net.Proxy;
import java.net.ProxySelector;
import java.net.SocketAddress;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Base64;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.BiFunction;
import java.util.function.Consumer;
import java.util.function.Function;

/**
 * Zero-dependency HTTP + Server-Sent Events client for the pure-Rust Pigu AI workspace kernel.
 *
 * <p>Provides the full Agent Harness API: custom agents, Java lambda callback tools, streaming
 * sessions, persistent memory, skills, MCP servers, Swarm/SubAgent orchestration, workspace FS/VCS,
 * interactive permissions/forms, and web search.
 */
public final class PiguClient implements AutoCloseable {
    private final String baseUrl;
    private final String directory;
    private final String authHeader;
    private final String ownerId;
    private final Duration requestTimeout;
    private final Process managedProcess;
    private final HttpClient http;

    private final Map<String, PiguToolHandler> toolHandlers = new ConcurrentHashMap<>();
    private final Map<String, Map<String, Object>> toolSpecs = new ConcurrentHashMap<>();
    private volatile Function<Map<String, Object>, Object> permissionHandler;
    private final BiFunction<String, Map<String, Object>, Map<String, Object>> beforePromptHook;
    private final Consumer<Map<String, Object>> afterTurnHook;
    private final Consumer<Map<String, Object>> onToolCallHook;
    private final AtomicBoolean closed = new AtomicBoolean(false);
    private final AtomicBoolean callbackStarted = new AtomicBoolean(false);
    private final CountDownLatch callbackReady = new CountDownLatch(1);
    private volatile InputStream callbackStream;
    private final ExecutorService callbackExecutor = Executors.newCachedThreadPool(r -> {
        Thread t = new Thread(r, "pigu-sdk-callback");
        t.setDaemon(true);
        return t;
    });

    private final ConfigNamespace config = new ConfigNamespace();
    private final CredentialsNamespace credentials = new CredentialsNamespace();
    private final AgentsNamespace agents = new AgentsNamespace();
    private final ToolsNamespace tools = new ToolsNamespace();
    private final SessionsNamespace sessions = new SessionsNamespace();
    private final PermissionsNamespace permissions = new PermissionsNamespace();
    private final FormsNamespace forms = new FormsNamespace();
    private final McpNamespace mcp = new McpNamespace();
    private final SkillsNamespace skills = new SkillsNamespace();
    private final MemoryNamespace memory = new MemoryNamespace();
    private final SwarmNamespace swarm = new SwarmNamespace();
    private final SubagentNamespace subagent = new SubagentNamespace();
    private final FsNamespace fs = new FsNamespace();
    private final VcsNamespace vcs = new VcsNamespace();
    private final MobileNamespace mobile = new MobileNamespace();
    private final WebsearchNamespace websearch = new WebsearchNamespace();

    PiguClient(
            String baseUrl,
            String password,
            String directory,
            String ownerId,
            Duration requestTimeout,
            Process managedProcess) {
        this(baseUrl, password, directory, ownerId, requestTimeout, managedProcess, null, null, null);
    }

    PiguClient(
            String baseUrl,
            String password,
            String directory,
            String ownerId,
            Duration requestTimeout,
            Process managedProcess,
            BiFunction<String, Map<String, Object>, Map<String, Object>> beforePromptHook,
            Consumer<Map<String, Object>> afterTurnHook,
            Consumer<Map<String, Object>> onToolCallHook) {
        this.baseUrl = baseUrl.replaceAll("/+$", "");
        this.directory = directory;
        this.authHeader = (password != null && !password.isEmpty())
                ? "Basic " + Base64.getEncoder().encodeToString(("pigu:" + password).getBytes(StandardCharsets.UTF_8))
                : null;
        this.ownerId = (ownerId != null && !ownerId.isEmpty())
                ? ownerId
                : "pigu-java-" + UUID.randomUUID().toString().replace("-", "");
        this.requestTimeout = requestTimeout != null ? requestTimeout : Duration.ofSeconds(120);
        this.managedProcess = managedProcess;
        this.beforePromptHook = beforePromptHook;
        this.afterTurnHook = afterTurnHook;
        this.onToolCallHook = onToolCallHook;
        this.http = HttpClient.newBuilder()
                .connectTimeout(Duration.ofSeconds(15))
                .proxy(new LoopbackBypassProxySelector())
                .build();
    }

    public ConfigNamespace config() {
        return config;
    }

    public CredentialsNamespace credentials() {
        return credentials;
    }

    public String baseUrl() {
        return baseUrl;
    }

    public String ownerId() {
        return ownerId;
    }

    public AgentsNamespace agents() {
        return agents;
    }

    public ToolsNamespace tools() {
        return tools;
    }

    public SessionsNamespace sessions() {
        return sessions;
    }

    public PermissionsNamespace permissions() {
        return permissions;
    }

    public FormsNamespace forms() {
        return forms;
    }

    public McpNamespace mcp() {
        return mcp;
    }

    public SkillsNamespace skills() {
        return skills;
    }

    public MemoryNamespace memory() {
        return memory;
    }

    public SwarmNamespace swarm() {
        return swarm;
    }

    public SubagentNamespace subagent() {
        return subagent;
    }

    public FsNamespace fs() {
        return fs;
    }

    public VcsNamespace vcs() {
        return vcs;
    }

    public MobileNamespace mobile() {
        return mobile;
    }

    public WebsearchNamespace websearch() {
        return websearch;
    }

    public Map<String, Object> health() {
        return PiguJson.asMap(requestJson("GET", "/global/health", null));
    }

    public Map<String, Object> info() {
        return PiguJson.asMap(requestJson("GET", "/api/info", null));
    }

    public Map<String, Object> openapi() {
        return PiguJson.asMap(requestJson("GET", "/api/openapi.json", null));
    }

    public List<Map<String, Object>> providers() {
        return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/provider", null)).get("data"));
    }

    public Map<String, Object> configureProvider(Map<String, Object> configInput) {
        return PiguJson.asMap(PiguJson.asMap(requestJson("POST", "/api/sdk/provider", configInput)).get("data"));
    }

    public void removeProvider(String providerId) {
        requestJson("DELETE", "/api/sdk/provider/" + encode(providerId), null);
    }

    public List<Map<String, Object>> models() {
        return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/model", null)).get("data"));
    }

    @Override
    public void close() {
        if (!closed.compareAndSet(false, true)) {
            return;
        }
        InputStream stream = callbackStream;
        callbackStream = null;
        if (stream != null) {
            try {
                stream.close();
            } catch (IOException ignored) {
                // ignore
            }
        }
        boolean hadTools = !toolHandlers.isEmpty();
        toolHandlers.clear();
        toolSpecs.clear();
        permissionHandler = null;
        if (hadTools) {
            try {
                requestJson("DELETE", "/api/sdk/tool?ownerID=" + encode(ownerId), null);
            } catch (RuntimeException ignored) {
                // best-effort cleanup
            }
        }
        callbackExecutor.shutdownNow();
        if (managedProcess != null && managedProcess.isAlive()) {
            managedProcess.destroy();
            try {
                if (!managedProcess.waitFor(3, TimeUnit.SECONDS)) {
                    managedProcess.destroyForcibly();
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                managedProcess.destroyForcibly();
            }
        }
    }

    // =========================================================================
    // Namespaces
    // =========================================================================

    public final class ConfigNamespace {
        public Object get() {
            return requestJson("GET", "/api/config", null);
        }

        public void update(Map<String, Object> patch) {
            requestJson("PATCH", "/api/experimental/config", patch != null ? patch : PiguJson.obj());
        }
    }

    public final class CredentialsNamespace {
        public List<Map<String, Object>> list() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/credential", null)).get("data"));
        }

        public Map<String, Object> create(Map<String, Object> payload) {
            return PiguJson.asMap(PiguJson.asMap(requestJson("POST", "/api/credential", payload)).get("data"));
        }

        public void connectKey(String integrationId, String key, String label, Map<String, Object> metadata) {
            Map<String, Object> payload = new LinkedHashMap<>();
            payload.put("key", key);
            if (label != null && !label.isEmpty()) {
                payload.put("label", label);
            }
            if (metadata != null) {
                payload.put("metadata", metadata);
            }
            requestJson("POST", "/api/integration/" + encode(integrationId) + "/connect/key", payload);
        }

        public void remove(String credentialId) {
            requestJson("DELETE", "/api/credential/" + encode(credentialId), null);
        }
    }

    public final class AgentsNamespace {
        public List<Map<String, Object>> list() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/agent", null)).get("data"));
        }

        public Map<String, Object> get(String agentId) {
            return PiguJson.asMap(PiguJson.asMap(requestJson("GET", "/api/agent/" + encode(agentId), null)).get("data"));
        }

        public Map<String, Object> register(Map<String, Object> spec) {
            return PiguJson.asMap(PiguJson.asMap(requestJson("POST", "/api/agent", spec)).get("data"));
        }

        public void remove(String agentId) {
            requestJson("DELETE", "/api/agent/" + encode(agentId), null);
        }
    }

    public final class ToolsNamespace {
        public List<Map<String, Object>> list() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/sdk/tool", null)).get("data"));
        }

        public Map<String, Object> register(
                String name,
                String description,
                Map<String, Object> parameters,
                PiguToolHandler handler) {
            return register(name, description, parameters, null, null, handler);
        }

        public Map<String, Object> register(
                String name,
                String description,
                Map<String, Object> parameters,
                String sessionId,
                Long timeoutMs,
                PiguToolHandler handler) {
            ensureCallbackLoop();
            toolHandlers.put(name, handler);
            Map<String, Object> spec = new LinkedHashMap<>();
            spec.put("name", name);
            spec.put("description", description);
            spec.put("parameters", parameters != null
                    ? parameters
                    : PiguJson.obj("type", "object", "properties", PiguJson.obj()));
            spec.put("ownerID", ownerId);
            if (sessionId != null && !sessionId.isEmpty()) {
                spec.put("sessionID", sessionId);
            }
            if (timeoutMs != null) {
                spec.put("timeoutMs", timeoutMs);
            }
            toolSpecs.put(name, spec);
            return PiguJson.asMap(PiguJson.asMap(requestJson("POST", "/api/sdk/tool", spec)).get("data"));
        }

        public void unregister(String name) {
            toolHandlers.remove(name);
            toolSpecs.remove(name);
            requestJson("DELETE", "/api/sdk/tool/" + encode(name), null);
        }

        public List<Object> unregisterAll() {
            toolHandlers.clear();
            toolSpecs.clear();
            Map<String, Object> res = PiguJson.asMap(
                    requestJson("DELETE", "/api/sdk/tool?ownerID=" + encode(ownerId), null));
            return PiguJson.asList(PiguJson.asMap(res.get("data")).get("removed"));
        }

        public void reply(String callId, Object output, String error) {
            Map<String, Object> payload = new LinkedHashMap<>();
            if (output != null) {
                payload.put("output", output);
            }
            if (error != null) {
                payload.put("error", error);
            }
            requestJson("POST", "/api/sdk/tool/call/" + encode(callId) + "/reply", payload);
        }
    }

    public final class SessionsNamespace {
        public Map<String, Object> create(Map<String, Object> input) {
            Map<String, Object> payload = new LinkedHashMap<>();
            if (input != null) {
                payload.putAll(input);
                if (payload.containsKey("directory") && !payload.containsKey("location")) {
                    Object dirVal = payload.remove("directory");
                    if (dirVal != null) {
                        payload.put("location", PiguJson.obj("directory", String.valueOf(dirVal)));
                    }
                }
            }
            return PiguJson.asMap(PiguJson.asMap(requestJson("POST", "/api/session", payload)).get("data"));
        }

        public Map<String, Object> get(String sessionId) {
            return PiguJson.asMap(PiguJson.asMap(requestJson("GET", "/api/session/" + encode(sessionId), null)).get("data"));
        }

        public List<Map<String, Object>> list(int limit, String search) {
            return list(limit, search, null);
        }

        public List<Map<String, Object>> list(int limit, String search, String namespace) {
            StringBuilder q = new StringBuilder("/api/session?limit=").append(limit);
            if (search != null && !search.isEmpty()) {
                q.append("&search=").append(encode(search));
            }
            if (namespace != null && !namespace.isEmpty()) {
                q.append("&namespace=").append(encode(namespace));
            }
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", q.toString(), null)).get("data"));
        }

        public void update(String sessionId, Map<String, Object> patch) {
            requestJson("PATCH", "/api/session/" + encode(sessionId), patch);
        }

        public void delete(String sessionId) {
            requestJson("DELETE", "/api/session/" + encode(sessionId), null);
        }

        public List<Map<String, Object>> messages(String sessionId, int limit) {
            return PiguJson.asMapList(PiguJson.asMap(
                    requestJson("GET", "/api/session/" + encode(sessionId) + "/message?limit=" + limit, null)).get("data"));
        }

        public Map<String, Object> prompt(String sessionId, String text) {
            return prompt(sessionId, PiguJson.obj("text", text, "delivery", "steer"));
        }

        public Map<String, Object> prompt(String sessionId, Map<String, Object> payload) {
            Map<String, Object> effective = payload;
            if (beforePromptHook != null) {
                Map<String, Object> hooked = beforePromptHook.apply(sessionId, payload);
                if (hooked != null) {
                    effective = hooked;
                }
            }
            return PiguJson.asMap(PiguJson.asMap(
                    requestJson("POST", "/api/session/" + encode(sessionId) + "/prompt", effective)).get("data"));
        }

        public void waitIdle(String sessionId) {
            requestJson("POST", "/api/session/" + encode(sessionId) + "/wait", PiguJson.obj());
        }

        public Map<String, Object> interrupt(String sessionId) {
            return PiguJson.asMap(requestJson("POST", "/api/session/" + encode(sessionId) + "/interrupt", PiguJson.obj()));
        }

        public Map<String, Object> compact(String sessionId, Map<String, Object> input) {
            return PiguJson.asMap(requestJson(
                    "POST", "/api/session/" + encode(sessionId) + "/compact", input != null ? input : PiguJson.obj()));
        }

        public List<Map<String, Object>> diff(String sessionId) {
            return PiguJson.asMapList(PiguJson.asMap(
                    requestJson("GET", "/api/session/" + encode(sessionId) + "/diff", null)).get("data"));
        }

        public Map<String, Object> fork(String sessionId, String beforeMessageId) {
            Map<String, Object> payload = (beforeMessageId != null && !beforeMessageId.isEmpty())
                    ? PiguJson.obj("before", beforeMessageId)
                    : PiguJson.obj();
            return PiguJson.asMap(PiguJson.asMap(
                    requestJson("POST", "/api/session/" + encode(sessionId) + "/fork", payload)).get("data"));
        }

        public Map<String, Object> revertStage(String sessionId, String messageId, boolean files) {
            return PiguJson.asMap(PiguJson.asMap(requestJson(
                    "POST",
                    "/api/session/" + encode(sessionId) + "/revert/stage",
                    PiguJson.obj("messageID", messageId, "files", files))).get("data"));
        }

        public void revertClear(String sessionId) {
            requestJson("DELETE", "/api/session/" + encode(sessionId) + "/revert", null);
        }

        public void revertCommit(String sessionId) {
            requestJson("POST", "/api/session/" + encode(sessionId) + "/revert/commit", PiguJson.obj());
        }

        public void command(String sessionId, String name, String args) {
            Map<String, Object> payload = new LinkedHashMap<>();
            payload.put("name", name);
            if (args != null) {
                payload.put("arguments", args);
            }
            requestJson("POST", "/api/session/" + encode(sessionId) + "/command", payload);
        }

        public Map<String, Object> shell(String sessionId, String command) {
            return PiguJson.asMap(requestJson(
                    "POST", "/api/session/" + encode(sessionId) + "/shell", PiguJson.obj("command", command)));
        }

        public void move(String sessionId, String targetDirectory) {
            requestJson("POST", "/api/session/" + encode(sessionId) + "/move", PiguJson.obj("directory", targetDirectory));
        }

        public Map<String, Object> generate(String sessionId, String promptText) {
            return PiguJson.asMap(PiguJson.asMap(requestJson(
                    "POST", "/api/session/" + encode(sessionId) + "/generate", PiguJson.obj("prompt", promptText))).get("data"));
        }

        public void switchAgent(String sessionId, String agentId) {
            requestJson("POST", "/api/session/" + encode(sessionId) + "/agent", PiguJson.obj("agent", agentId));
        }

        public void switchModel(String sessionId, Map<String, Object> model) {
            requestJson("POST", "/api/session/" + encode(sessionId) + "/model", PiguJson.obj("model", model));
        }

        public void stream(String sessionId, String text, Consumer<Map<String, Object>> onEvent) {
            stream(sessionId, PiguJson.obj("text", text, "delivery", "steer"), onEvent);
        }

        public void stream(String sessionId, Map<String, Object> promptPayload, Consumer<Map<String, Object>> onEvent) {
            HttpRequest req = baseRequestBuilder("/api/event")
                    .header("Accept", "text/event-stream")
                    .GET()
                    .build();
            HttpResponse<InputStream> resp;
            try {
                resp = http.send(req, HttpResponse.BodyHandlers.ofInputStream());
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new RuntimeException("Interrupted opening SSE stream", e);
            } catch (IOException e) {
                throw new RuntimeException("Failed to open SSE stream: " + e.getMessage(), e);
            }
            if (resp.statusCode() >= 400) {
                String errBody = readAll(resp.body());
                throw new PiguApiError(resp.statusCode(), errBody.isEmpty() ? "HTTP " + resp.statusCode() : errBody, null);
            }
            try (InputStream in = resp.body();
                 BufferedReader reader = new BufferedReader(new InputStreamReader(in, StandardCharsets.UTF_8))) {
                boolean prompted = false;
                StringBuilder dataBuf = new StringBuilder();
                String line;
                while ((line = reader.readLine()) != null) {
                    if (line.isEmpty()) {
                        if (dataBuf.length() > 0) {
                            String raw = dataBuf.toString();
                            dataBuf.setLength(0);
                            Map<String, Object> ev = parseEvent(raw);
                            if (ev == null) {
                                continue;
                            }
                            String evType = PiguJson.asString(ev.get("type"));
                            if (!prompted && "server.connected".equals(evType)) {
                                prompted = true;
                                prompt(sessionId, promptPayload);
                                continue;
                            }
                            Map<String, Object> data = PiguJson.asMap(ev.get("data"));
                            if (!sessionId.equals(PiguJson.asString(data.get("sessionID")))) {
                                continue;
                            }
                            Map<String, Object> mapped = mapStreamEvent(sessionId, ev);
                            onEvent.accept(mapped);
                            String kind = PiguJson.asString(mapped.get("type"));
                            if ("completed".equals(kind) || "failed".equals(kind) || "interrupted".equals(kind)) {
                                break;
                            }
                        }
                        continue;
                    }
                    if (line.startsWith("data:")) {
                        if (dataBuf.length() > 0) {
                            dataBuf.append('\n');
                        }
                        String piece = line.substring(5);
                        if (piece.startsWith(" ")) {
                            piece = piece.substring(1);
                        }
                        dataBuf.append(piece);
                    }
                }
            } catch (IOException e) {
                if (!closed.get()) {
                    throw new RuntimeException("SSE stream error: " + e.getMessage(), e);
                }
            }
        }

        public Map<String, Object> ask(String sessionId, String text) {
            return ask(sessionId, PiguJson.obj("text", text, "delivery", "steer"));
        }

        public Map<String, Object> ask(String sessionId, Map<String, Object> promptPayload) {
            StringBuilder text = new StringBuilder();
            StringBuilder reasoning = new StringBuilder();
            Map<String, Map<String, Object>> byCallId = new LinkedHashMap<>();
            List<Map<String, Object>> anonTools = new ArrayList<>();
            Map<String, Object> usage = emptyUsage();
            String[] outcome = {"succeeded"};
            String[] errorMsg = {null};

            stream(sessionId, promptPayload, item -> {
                String kind = PiguJson.asString(item.get("type"));
                switch (kind) {
                    case "text" -> text.append(PiguJson.asString(item.get("delta")));
                    case "reasoning" -> reasoning.append(PiguJson.asString(item.get("delta")));
                    case "usage" -> {
                        if (item.get("usage") instanceof Map<?, ?> um) {
                            accumulateUsage(usage, PiguJson.asMap(um));
                        }
                    }
                    case "tool_called" -> {
                        Map<String, Object> rec = new LinkedHashMap<>();
                        String cid = PiguJson.asString(item.get("callID"));
                        rec.put("callID", cid.isEmpty() ? null : cid);
                        rec.put("name", PiguJson.asString(item.get("name")));
                        rec.put("input", item.get("input"));
                        if (!cid.isEmpty()) {
                            byCallId.put(cid, rec);
                        } else {
                            anonTools.add(rec);
                        }
                    }
                    case "tool_success" -> {
                        String cid = PiguJson.asString(item.get("callID"));
                        if (!cid.isEmpty() && byCallId.containsKey(cid)) {
                            byCallId.get(cid).put("output", item.get("output"));
                        }
                    }
                    case "tool_failed" -> {
                        String cid = PiguJson.asString(item.get("callID"));
                        if (!cid.isEmpty() && byCallId.containsKey(cid)) {
                            byCallId.get(cid).put("error", item.get("error"));
                        }
                    }
                    case "completed" -> overrideUsageIfNonZero(usage, item.get("usage"));
                    case "failed" -> {
                        outcome[0] = "failed";
                        errorMsg[0] = PiguJson.asString(item.get("message"));
                        overrideUsageIfNonZero(usage, item.get("usage"));
                    }
                    case "interrupted" -> {
                        outcome[0] = "interrupted";
                        overrideUsageIfNonZero(usage, item.get("usage"));
                    }
                    default -> {
                        // ignore informational events
                    }
                }
            });

            List<Map<String, Object>> toolCalls = new ArrayList<>(byCallId.values());
            toolCalls.addAll(anonTools);
            String finalText = text.toString();
            Map<String, Object> out = new LinkedHashMap<>();
            out.put("sessionID", sessionId);
            out.put("text", finalText);
            out.put("reasoning", reasoning.toString());
            out.put("toolCalls", toolCalls);
            out.put("usage", usage);
            out.put("json", tryParseStructuredJson(finalText));
            out.put("outcome", outcome[0]);
            out.put("error", errorMsg[0]);
            if (afterTurnHook != null) {
                afterTurnHook.accept(out);
            }
            return out;
        }
    }

    public final class PermissionsNamespace {
        public List<Map<String, Object>> list(String sessionId) {
            String path = (sessionId != null && !sessionId.isEmpty())
                    ? "/api/session/" + encode(sessionId) + "/permission"
                    : "/api/permission/request";
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", path, null)).get("data"));
        }

        public void reply(String sessionId, String requestId, String decision, String message) {
            Map<String, Object> payload = new LinkedHashMap<>();
            payload.put("decision", decision);
            if (message != null) {
                payload.put("message", message);
            }
            requestJson(
                    "POST",
                    "/api/session/" + encode(sessionId) + "/permission/" + encode(requestId) + "/reply",
                    payload);
        }

        public void onRequest(Function<Map<String, Object>, Object> handler) {
            permissionHandler = handler;
            ensureCallbackLoop();
        }
    }

    public final class FormsNamespace {
        public List<Map<String, Object>> list(String sessionId) {
            String path = (sessionId != null && !sessionId.isEmpty())
                    ? "/api/session/" + encode(sessionId) + "/form"
                    : "/api/form";
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", path, null)).get("data"));
        }

        public void reply(String sessionId, String formId, Object answers) {
            requestJson(
                    "POST",
                    "/api/session/" + encode(sessionId) + "/form/" + encode(formId) + "/reply",
                    PiguJson.obj("answers", answers));
        }

        public void cancel(String sessionId, String formId) {
            requestJson(
                    "POST",
                    "/api/session/" + encode(sessionId) + "/form/" + encode(formId) + "/cancel",
                    PiguJson.obj());
        }
    }

    public final class McpNamespace {
        public Map<String, Object> list() {
            return PiguJson.asMap(PiguJson.asMap(requestJson("GET", "/api/mcp", null)).get("data"));
        }

        public Map<String, Object> add(String name, Map<String, Object> config) {
            return PiguJson.asMap(requestJson("PUT", "/api/mcp/" + encode(name), config));
        }

        public void remove(String name) {
            requestJson("DELETE", "/api/mcp/" + encode(name), null);
        }

        public void connect(String name) {
            requestJson("POST", "/api/mcp/" + encode(name) + "/connect", PiguJson.obj());
        }

        public void disconnect(String name) {
            requestJson("POST", "/api/mcp/" + encode(name) + "/disconnect", PiguJson.obj());
        }

        public Map<String, Object> resources() {
            return PiguJson.asMap(PiguJson.asMap(requestJson("GET", "/api/mcp/resource", null)).get("data"));
        }
    }

    public final class SkillsNamespace {
        public List<Map<String, Object>> list(String targetDir) {
            String path = (targetDir != null && !targetDir.isEmpty())
                    ? "/api/skill?directory=" + encode(targetDir)
                    : "/api/skill";
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", path, null)).get("data"));
        }

        public void attach(String sessionId, String name, String text) {
            Map<String, Object> payload = new LinkedHashMap<>();
            payload.put("name", name);
            if (text != null) {
                payload.put("text", text);
            }
            requestJson("POST", "/api/experimental/session/" + encode(sessionId) + "/skill", payload);
        }
    }

    public final class MemoryNamespace {
        public Object rpc(String method, Map<String, Object> params) {
            return callRpc("pigu.memory", method, params);
        }

        public Map<String, Object> snapshot(Map<String, Object> params) {
            return PiguJson.asMap(rpc("snapshot", params));
        }

        public Map<String, Object> upsert(Map<String, Object> params) {
            return PiguJson.asMap(rpc("upsert", params));
        }

        public Map<String, Object> toggle(String id, Boolean enabled, Boolean pinned) {
            return toggle(id, enabled, pinned, null);
        }

        public Map<String, Object> toggle(String id, Boolean enabled, Boolean pinned, String namespace) {
            Map<String, Object> params = new LinkedHashMap<>();
            params.put("id", id);
            if (enabled != null) {
                params.put("enabled", enabled);
            }
            if (pinned != null) {
                params.put("pinned", pinned);
            }
            if (namespace != null && !namespace.isEmpty()) {
                params.put("namespace", namespace);
            }
            return PiguJson.asMap(rpc("toggle", params));
        }

        public boolean remove(String id) {
            return remove(id, null);
        }

        public boolean remove(String id, String namespace) {
            Map<String, Object> params = (namespace != null && !namespace.isEmpty())
                    ? PiguJson.obj("id", id, "namespace", namespace)
                    : PiguJson.obj("id", id);
            return PiguJson.asBool(rpc("remove", params));
        }
    }

    public final class SwarmNamespace {
        public Object rpc(String method, Map<String, Object> params) {
            return callRpc("pigu.swarm", method, params);
        }

        public Map<String, Object> snapshot(String sessionId) {
            Map<String, Object> params = (sessionId != null && !sessionId.isEmpty())
                    ? PiguJson.obj("sessionID", sessionId)
                    : PiguJson.obj();
            return PiguJson.asMap(rpc("snapshot", params));
        }

        public Map<String, Object> post(Map<String, Object> params) {
            return PiguJson.asMap(rpc("post", params));
        }

        public Map<String, Object> addMember(Map<String, Object> params) {
            return PiguJson.asMap(rpc("addMember", params));
        }

        public Map<String, Object> removeMember(Map<String, Object> params) {
            return PiguJson.asMap(rpc("removeMember", params));
        }

        public Object stopAll(String sessionId) {
            return rpc("stopAll", PiguJson.obj("sessionID", sessionId));
        }
    }

    public final class SubagentNamespace {
        public Object rpc(String method, Map<String, Object> params) {
            return callRpc("pigu.subagent", method, params);
        }

        public Map<String, Object> snapshot() {
            return PiguJson.asMap(rpc("snapshot", PiguJson.obj()));
        }

        public Object setModel(Map<String, Object> params) {
            return rpc("setModel", params);
        }

        public Object setEnabled(Map<String, Object> params) {
            return rpc("setEnabled", params);
        }
    }

    public final class FsNamespace {
        public List<Map<String, Object>> list(String relPath) {
            String p = (relPath == null || relPath.isEmpty()) ? "." : relPath;
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/fs/list?path=" + encode(p), null)).get("data"));
        }

        public List<Map<String, Object>> find(String query, String type) {
            StringBuilder q = new StringBuilder("/api/fs/find?query=").append(encode(query));
            if (type != null && !type.isEmpty()) {
                q.append("&type=").append(encode(type));
            }
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", q.toString(), null)).get("data"));
        }

        public String read(String filePath) {
            String clean = encodePathSegments(filePath);
            byte[] bytes = requestRaw("GET", "/api/fs/read/" + clean, null, null);
            return new String(bytes, StandardCharsets.UTF_8);
        }

        public Map<String, Object> write(String filePath, String content) {
            byte[] bytes = requestRaw(
                    "POST",
                    "/api/experimental/fs/write?path=" + encode(filePath),
                    content.getBytes(StandardCharsets.UTF_8),
                    "application/octet-stream");
            String txt = new String(bytes, StandardCharsets.UTF_8);
            Map<String, Object> parsed = PiguJson.asMap(PiguJson.parse(txt));
            Object data = parsed.get("data");
            return data instanceof Map<?, ?> ? PiguJson.asMap(data) : parsed;
        }
    }

    public final class VcsNamespace {
        public List<Map<String, Object>> status() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/vcs/status", null)).get("data"));
        }

        public List<Map<String, Object>> branches() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/vcs/branch", null)).get("data"));
        }

        public List<Map<String, Object>> diff() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/vcs/diff", null)).get("data"));
        }

        public Map<String, Object> init() {
            return PiguJson.asMap(requestJson("POST", "/api/vcs/init", PiguJson.obj()));
        }
    }

    public final class MobileNamespace {
        public List<Map<String, Object>> listRobots() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/experimental/mobile/robots", null)).get("data"));
        }

        public Map<String, Object> importRobot(String code) {
            return PiguJson.asMap(requestJson("POST", "/api/experimental/mobile/import", PiguJson.obj("code", code)));
        }

        public Map<String, Object> settings() {
            return PiguJson.asMap(PiguJson.asMap(requestJson("GET", "/api/experimental/mobile/settings", null)).get("data"));
        }
    }

    public final class WebsearchNamespace {
        public List<Map<String, Object>> providers() {
            return PiguJson.asMapList(PiguJson.asMap(requestJson("GET", "/api/websearch/provider", null)).get("data"));
        }

        public Map<String, Object> search(String query, Map<String, Object> extra) {
            Map<String, Object> payload = new LinkedHashMap<>();
            payload.put("query", query);
            if (extra != null) {
                payload.putAll(extra);
            }
            return PiguJson.asMap(PiguJson.asMap(requestJson("POST", "/api/websearch", payload)).get("data"));
        }
    }

    // =========================================================================
    // Internal HTTP & SSE Callback Loop
    // =========================================================================

    private Object callRpc(String namespace, String method, Map<String, Object> params) {
        Map<String, Object> res = PiguJson.asMap(requestJson(
                "POST",
                "/api/rpc/" + encode(namespace) + "/" + encode(method),
                PiguJson.obj("input", params != null ? params : PiguJson.obj())));
        return res.get("output");
    }

    private HttpRequest.Builder baseRequestBuilder(String path) {
        HttpRequest.Builder builder = HttpRequest.newBuilder(URI.create(baseUrl + path));
        if (authHeader != null) {
            builder.header("Authorization", authHeader);
        }
        if (directory != null && !directory.isEmpty()) {
            builder.header("x-pigu-directory", encode(directory));
        }
        return builder;
    }

    private Object requestJson(String method, String path, Object body) {
        byte[] bodyBytes = body != null ? PiguJson.stringify(body).getBytes(StandardCharsets.UTF_8) : null;
        byte[] raw = requestRaw(method, path, bodyBytes, body != null ? "application/json" : null);
        if (raw.length == 0) {
            return null;
        }
        String text = new String(raw, StandardCharsets.UTF_8).trim();
        return text.isEmpty() ? null : PiguJson.parse(text);
    }

    private byte[] requestRaw(String method, String path, byte[] body, String contentType) {
        HttpRequest.Builder builder = baseRequestBuilder(path).timeout(requestTimeout);
        if (contentType != null) {
            builder.header("Content-Type", contentType);
        }
        HttpRequest.BodyPublisher pub = body != null
                ? HttpRequest.BodyPublishers.ofByteArray(body)
                : HttpRequest.BodyPublishers.noBody();
        builder.method(method, pub);
        HttpResponse<byte[]> resp;
        try {
            resp = http.send(builder.build(), HttpResponse.BodyHandlers.ofByteArray());
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new RuntimeException("HTTP request interrupted: " + path, e);
        } catch (IOException e) {
            throw new RuntimeException("HTTP request failed (" + method + " " + path + "): " + e.getMessage(), e);
        }
        if (resp.statusCode() == 204) {
            return new byte[0];
        }
        if (resp.statusCode() >= 400) {
            String rawStr = new String(resp.body(), StandardCharsets.UTF_8);
            Object parsed = null;
            try {
                parsed = PiguJson.parse(rawStr);
            } catch (RuntimeException ignored) {
                // plain text error
            }
            String msg = extractErrorMessage(parsed, resp.statusCode(), rawStr);
            throw new PiguApiError(resp.statusCode(), msg, parsed);
        }
        return resp.body();
    }

    private void ensureCallbackLoop() {
        if (callbackStarted.compareAndSet(false, true)) {
            Thread t = new Thread(this::runCallbackLoop, "pigu-sdk-sse-callbacks");
            t.setDaemon(true);
            t.start();
        }
        try {
            callbackReady.await(5, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    private void runCallbackLoop() {
        boolean wasConnected = false;
        long backoffMs = 300L;
        while (!closed.get()) {
            HttpRequest req = baseRequestBuilder("/api/event?types=" + encode("sdk.tool.requested,permission.asked"))
                    .header("Accept", "text/event-stream")
                    .GET()
                    .build();
            try {
                HttpResponse<InputStream> resp = http.send(req, HttpResponse.BodyHandlers.ofInputStream());
                if (resp.statusCode() >= 400) {
                    resp.body().close();
                    Thread.sleep(backoffMs);
                    backoffMs = Math.min(backoffMs * 2L, 5_000L);
                    continue;
                }
                try (InputStream in = resp.body();
                     BufferedReader reader = new BufferedReader(new InputStreamReader(in, StandardCharsets.UTF_8))) {
                    callbackStream = in;
                    StringBuilder dataBuf = new StringBuilder();
                    String line;
                    while (!closed.get() && (line = reader.readLine()) != null) {
                        if (line.isEmpty()) {
                            if (dataBuf.length() > 0) {
                                String raw = dataBuf.toString();
                                dataBuf.setLength(0);
                                Map<String, Object> ev = parseEvent(raw);
                                if (ev == null) {
                                    continue;
                                }
                                String evType = PiguJson.asString(ev.get("type"));
                                if ("server.connected".equals(evType)) {
                                    backoffMs = 300L;
                                    if (wasConnected && !toolSpecs.isEmpty()) {
                                        for (Map<String, Object> spec : toolSpecs.values()) {
                                            try {
                                                requestJson("POST", "/api/sdk/tool", spec);
                                            } catch (RuntimeException ignored) {
                                                // best-effort re-registration on reconnect
                                            }
                                        }
                                    }
                                    wasConnected = true;
                                    callbackReady.countDown();
                                } else if ("sdk.tool.requested".equals(evType)) {
                                    Map<String, Object> data = PiguJson.asMap(ev.get("data"));
                                    callbackExecutor.submit(() -> dispatchToolCall(data));
                                } else if ("permission.asked".equals(evType)) {
                                    Map<String, Object> data = PiguJson.asMap(ev.get("data"));
                                    callbackExecutor.submit(() -> dispatchPermission(data));
                                }
                            }
                            continue;
                        }
                        if (line.startsWith("data:")) {
                            if (dataBuf.length() > 0) {
                                dataBuf.append('\n');
                            }
                            String piece = line.substring(5);
                            if (piece.startsWith(" ")) {
                                piece = piece.substring(1);
                            }
                            dataBuf.append(piece);
                        }
                    }
                }
                if (!closed.get()) {
                    Thread.sleep(backoffMs);
                    backoffMs = Math.min(backoffMs * 2L, 5_000L);
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                break;
            } catch (Exception ignored) {
                if (closed.get()) {
                    break;
                }
                try {
                    Thread.sleep(backoffMs);
                    backoffMs = Math.min(backoffMs * 2L, 5_000L);
                } catch (InterruptedException ie) {
                    Thread.currentThread().interrupt();
                    break;
                }
            } finally {
                callbackStream = null;
            }
        }
    }

    private void dispatchToolCall(Map<String, Object> data) {
        String callId = PiguJson.asString(data.get("callID"));
        String name = PiguJson.asString(data.get("name"));
        String reqOwner = PiguJson.asString(data.get("ownerID"));
        if (callId.isEmpty() || name.isEmpty()) {
            return;
        }
        if (!reqOwner.isEmpty() && !reqOwner.equals(ownerId)) {
            return;
        }
        PiguToolHandler handler = toolHandlers.get(name);
        if (handler == null) {
            return;
        }
        try {
            if (onToolCallHook != null) {
                onToolCallHook.accept(data);
            }
            Object result = handler.execute(PiguJson.asMap(data.get("input")));
            tools.reply(callId, result != null ? result : "ok", null);
        } catch (Exception err) {
            try {
                String msg = err.getMessage() != null ? err.getMessage() : err.getClass().getSimpleName();
                tools.reply(callId, null, msg);
            } catch (RuntimeException ignored) {
                // ignore
            }
        }
    }

    private void dispatchPermission(Map<String, Object> data) {
        Function<Map<String, Object>, Object> handler = permissionHandler;
        if (handler == null) {
            return;
        }
        String sessionId = PiguJson.asString(data.get("sessionID"));
        String requestId = PiguJson.asString(data.get("id"));
        if (sessionId.isEmpty() || requestId.isEmpty()) {
            return;
        }
        try {
            Object res = handler.apply(data);
            if (res instanceof String decision && !decision.isEmpty()) {
                permissions.reply(sessionId, requestId, decision, null);
            } else if (res instanceof Map<?, ?> map) {
                Map<String, Object> m = PiguJson.asMap(map);
                String decision = PiguJson.asString(m.get("decision"));
                if (!decision.isEmpty()) {
                    Object msg = m.get("message");
                    permissions.reply(sessionId, requestId, decision, msg != null ? String.valueOf(msg) : null);
                }
            }
        } catch (RuntimeException ignored) {
            // ignore
        }
    }

    static Map<String, Object> emptyUsage() {
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("input", 0L);
        m.put("output", 0L);
        m.put("reasoning", 0L);
        m.put("cacheRead", 0L);
        m.put("cacheWrite", 0L);
        m.put("total", 0L);
        m.put("cost", 0.0);
        return m;
    }

    static Map<String, Object> extractTurnUsage(Map<String, Object> data) {
        if (!(data.get("tokens") instanceof Map<?, ?> tokensRaw)) {
            return null;
        }
        Map<String, Object> tokens = PiguJson.asMap(tokensRaw);
        long inp = toLong(tokens.get("input"));
        long out = toLong(tokens.get("output"));
        long reas = toLong(tokens.get("reasoning"));
        long cr = 0L;
        long cw = 0L;
        if (tokens.get("cache") instanceof Map<?, ?> cacheRaw) {
            Map<String, Object> cache = PiguJson.asMap(cacheRaw);
            cr = toLong(cache.get("read"));
            cw = toLong(cache.get("write"));
        }
        double cost = data.get("cost") instanceof Number n ? n.doubleValue() : 0.0;
        Map<String, Object> m = new LinkedHashMap<>();
        m.put("input", inp);
        m.put("output", out);
        m.put("reasoning", reas);
        m.put("cacheRead", cr);
        m.put("cacheWrite", cw);
        m.put("total", inp + out + reas + cr + cw);
        m.put("cost", cost);
        return m;
    }

    static void accumulateUsage(Map<String, Object> target, Map<String, Object> delta) {
        long inp = toLong(target.get("input")) + toLong(delta.get("input"));
        long out = toLong(target.get("output")) + toLong(delta.get("output"));
        long reas = toLong(target.get("reasoning")) + toLong(delta.get("reasoning"));
        long cr = toLong(target.get("cacheRead")) + toLong(delta.get("cacheRead"));
        long cw = toLong(target.get("cacheWrite")) + toLong(delta.get("cacheWrite"));
        double cost = toDouble(target.get("cost")) + toDouble(delta.get("cost"));
        target.put("input", inp);
        target.put("output", out);
        target.put("reasoning", reas);
        target.put("cacheRead", cr);
        target.put("cacheWrite", cw);
        target.put("total", inp + out + reas + cr + cw);
        target.put("cost", cost);
    }

    static void overrideUsageIfNonZero(Map<String, Object> target, Object maybeUsage) {
        if (maybeUsage instanceof Map<?, ?> um) {
            Map<String, Object> u = PiguJson.asMap(um);
            if (toLong(u.get("total")) > 0L) {
                target.clear();
                target.putAll(u);
            }
        }
    }

    static Object tryParseStructuredJson(String text) {
        if (text == null) {
            return null;
        }
        String trimmed = text.trim();
        if (trimmed.isEmpty()) {
            return null;
        }
        String candidate = trimmed;
        if (candidate.startsWith("```") && candidate.endsWith("```")) {
            int firstNl = candidate.indexOf('\n');
            if (firstNl > 0 && candidate.length() > firstNl + 4) {
                candidate = candidate.substring(firstNl + 1, candidate.length() - 3).trim();
            }
        }
        if (!candidate.startsWith("{") && !candidate.startsWith("[")) {
            return null;
        }
        try {
            return PiguJson.parse(candidate);
        } catch (RuntimeException ignored) {
            return null;
        }
    }

    private static long toLong(Object value) {
        return value instanceof Number n ? n.longValue() : 0L;
    }

    private static double toDouble(Object value) {
        return value instanceof Number n ? n.doubleValue() : 0.0;
    }

    static Map<String, Object> mapStreamEvent(String sessionId, Map<String, Object> event) {
        String evType = PiguJson.asString(event.get("type"));
        Map<String, Object> data = PiguJson.asMap(event.get("data"));
        return switch (evType) {
            case "session.text.delta" -> PiguJson.obj(
                    "type", "text", "delta", PiguJson.asString(data.get("delta")), "event", event);
            case "session.reasoning.delta" -> PiguJson.obj(
                    "type", "reasoning", "delta", PiguJson.asString(data.get("delta")), "event", event);
            case "session.tool.called" -> PiguJson.obj(
                    "type", "tool_called",
                    "name", PiguJson.asString(data.get("name")),
                    "callID", data.get("callID") != null ? data.get("callID") : data.get("id"),
                    "input", data.get("input"),
                    "event", event);
            case "session.tool.success" -> PiguJson.obj(
                    "type", "tool_success",
                    "name", PiguJson.asString(data.get("name")),
                    "callID", data.get("callID") != null ? data.get("callID") : data.get("id"),
                    "output", data.containsKey("output") ? data.get("output") : data.get("content"),
                    "event", event);
            case "session.tool.failed" -> {
                Object errObj = data.get("error");
                String msg = errObj instanceof Map<?, ?>
                        ? PiguJson.asString(PiguJson.asMap(errObj).get("message"))
                        : (errObj != null ? String.valueOf(errObj) : null);
                yield PiguJson.obj(
                        "type", "tool_failed",
                        "name", PiguJson.asString(data.get("name")),
                        "callID", data.get("callID") != null ? data.get("callID") : data.get("id"),
                        "error", msg,
                        "event", event);
            }
            case "session.step.ended" -> {
                Map<String, Object> usage = extractTurnUsage(data);
                yield usage != null
                        ? PiguJson.obj("type", "usage", "usage", usage, "event", event)
                        : PiguJson.obj("type", "event", "event", event);
            }
            case "permission.asked" -> PiguJson.obj("type", "permission_asked", "request", data, "event", event);
            case "session.execution.succeeded" -> PiguJson.obj(
                    "type", "completed", "sessionID", sessionId, "usage", extractTurnUsage(data), "event", event);
            case "session.execution.failed" -> {
                Object errObj = data.get("error");
                String msg = errObj instanceof Map<?, ?>
                        ? PiguJson.asString(PiguJson.asMap(errObj).get("message"))
                        : "Session execution failed";
                yield PiguJson.obj(
                        "type", "failed",
                        "sessionID", sessionId,
                        "message", msg,
                        "usage", extractTurnUsage(data),
                        "event", event);
            }
            case "session.execution.interrupted" -> PiguJson.obj(
                    "type", "interrupted", "sessionID", sessionId, "usage", extractTurnUsage(data), "event", event);
            default -> PiguJson.obj("type", "event", "event", event);
        };
    }

    private static Map<String, Object> parseEvent(String raw) {
        try {
            Object parsed = PiguJson.parse(raw);
            if (parsed instanceof Map<?, ?>) {
                Map<String, Object> m = PiguJson.asMap(parsed);
                if (m.get("type") instanceof String) {
                    return m;
                }
            }
        } catch (RuntimeException ignored) {
            // ignore malformed frame
        }
        return null;
    }

    private static String extractErrorMessage(Object parsed, int status, String raw) {
        if (parsed instanceof Map<?, ?>) {
            Map<String, Object> m = PiguJson.asMap(parsed);
            if (m.get("message") instanceof String s && !s.isEmpty()) {
                return s;
            }
            if (m.get("data") instanceof Map<?, ?> dm) {
                Object sub = PiguJson.asMap(dm).get("message");
                if (sub instanceof String s && !s.isEmpty()) {
                    return s;
                }
            }
        }
        return raw != null && !raw.isBlank() ? raw.trim() : "HTTP " + status;
    }

    private static String readAll(InputStream in) {
        try (in) {
            return new String(in.readAllBytes(), StandardCharsets.UTF_8);
        } catch (IOException e) {
            return "";
        }
    }

    private static String encode(String s) {
        return URLEncoder.encode(s, StandardCharsets.UTF_8).replace("+", "%20");
    }

    private static String encodePathSegments(String path) {
        String clean = path.replaceAll("^/+", "");
        String[] parts = clean.split("/");
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < parts.length; i++) {
            if (i > 0) {
                sb.append('/');
            }
            sb.append(encode(parts[i]));
        }
        return sb.toString();
    }

    private static final class LoopbackBypassProxySelector extends ProxySelector {
        private final ProxySelector delegate = ProxySelector.getDefault();

        @Override
        public List<Proxy> select(URI uri) {
            String host = uri != null ? uri.getHost() : null;
            if (host != null && ("127.0.0.1".equals(host) || "localhost".equalsIgnoreCase(host) || "::1".equals(host))) {
                return List.of(Proxy.NO_PROXY);
            }
            return delegate != null ? delegate.select(uri) : List.of(Proxy.NO_PROXY);
        }

        @Override
        public void connectFailed(URI uri, SocketAddress sa, IOException ioe) {
            if (delegate != null && sa instanceof InetSocketAddress) {
                delegate.connectFailed(uri, sa, ioe);
            }
        }
    }
}
