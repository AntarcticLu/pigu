package com.pigu.sdk;

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.BiFunction;
import java.util.function.Consumer;

/**
 * Zero-port full-duplex stdio JSON-RPC 2.0 client communicating directly with {@code pigu rpc}.
 */
public final class PiguRpc implements AutoCloseable {
    private static final Map<String, Object> SENTINEL = Map.of("__pigu_eof__", true);

    private final Process process;
    private final BufferedWriter stdin;
    private final long requestTimeoutMs;
    private final Object writeLock = new Object();
    private final AtomicLong nextId = new AtomicLong(1);
    private final Map<Long, CompletableFuture<Object>> pending = new ConcurrentHashMap<>();
    private final Map<String, PiguToolHandler> toolHandlers = new ConcurrentHashMap<>();
    private final List<Consumer<Map<String, Object>>> eventListeners = new CopyOnWriteArrayList<>();
    private final AtomicBoolean subscribed = new AtomicBoolean(false);
    private final AtomicBoolean closed = new AtomicBoolean(false);
    private final List<String> stderrLines = new CopyOnWriteArrayList<>();
    private final ExecutorService callbackExecutor = Executors.newCachedThreadPool(r -> {
        Thread t = new Thread(r, "pigu-rpc-callback");
        t.setDaemon(true);
        return t;
    });

    private final BiFunction<String, Map<String, Object>, Map<String, Object>> beforePromptHook;
    private final Consumer<Map<String, Object>> afterTurnHook;
    private final Consumer<Map<String, Object>> onToolCallHook;

    private final RpcConfigNamespace config = new RpcConfigNamespace();
    private final RpcAgentsNamespace agents = new RpcAgentsNamespace();
    private final RpcToolsNamespace tools = new RpcToolsNamespace();
    private final RpcSessionsNamespace sessions = new RpcSessionsNamespace();
    private final RpcMemoryNamespace memory = new RpcMemoryNamespace();
    private final RpcMcpNamespace mcp = new RpcMcpNamespace();
    private final RpcFsNamespace fs = new RpcFsNamespace();
    private final RpcVcsNamespace vcs = new RpcVcsNamespace();
    private final RpcWebsearchNamespace websearch = new RpcWebsearchNamespace();

    private PiguRpc(
            Process process,
            long requestTimeoutMs,
            BiFunction<String, Map<String, Object>, Map<String, Object>> beforePromptHook,
            Consumer<Map<String, Object>> afterTurnHook,
            Consumer<Map<String, Object>> onToolCallHook) {
        this.process = process;
        this.stdin = new BufferedWriter(new OutputStreamWriter(process.getOutputStream(), StandardCharsets.UTF_8));
        this.requestTimeoutMs = requestTimeoutMs;
        this.beforePromptHook = beforePromptHook;
        this.afterTurnHook = afterTurnHook;
        this.onToolCallHook = onToolCallHook;

        Thread stdoutThread = new Thread(this::readStdoutLoop, "pigu-rpc-stdout");
        stdoutThread.setDaemon(true);
        stdoutThread.start();

        Thread stderrThread = new Thread(this::readStderrLoop, "pigu-rpc-stderr");
        stderrThread.setDaemon(true);
        stderrThread.start();
    }

    public static PiguRpc spawn(PiguSpawnOptions options) {
        PiguSpawnOptions opts = options != null ? options : PiguSpawnOptions.defaults();
        String executable = PiguBinary.resolveBinary(opts);
        List<String> args = new ArrayList<>();
        args.add(executable);
        args.add("rpc");
        if (opts.directory() != null && !opts.directory().isEmpty()) {
            args.add("--dir");
            args.add(opts.directory());
        }
        if (opts.dataDir() != null && !opts.dataDir().isEmpty()) {
            args.add("--data-dir");
            args.add(opts.dataDir());
        }
        if (opts.configDir() != null && !opts.configDir().isEmpty()) {
            args.add("--config-dir");
            args.add(opts.configDir());
        }
        if (opts.autoApprove()) {
            args.add("--auto-approve");
        }
        if (opts.toolProfile() != null && !opts.toolProfile().isEmpty()) {
            args.add("--tool-profile");
            args.add(opts.toolProfile());
        }
        if (opts.namespace() != null && !opts.namespace().isEmpty()) {
            args.add("--namespace");
            args.add(opts.namespace());
        }

        ProcessBuilder pb = new ProcessBuilder(args);
        if (opts.configDir() != null && !opts.configDir().isEmpty()) {
            pb.environment().put("PIGU_CONFIG_DIR", opts.configDir());
        }
        if (opts.dataDir() != null && !opts.dataDir().isEmpty()) {
            pb.environment().put("PIGU_DATA_DIR", opts.dataDir());
        }
        pb.environment().putAll(opts.env());

        Process proc;
        try {
            proc = pb.start();
        } catch (IOException e) {
            throw new RuntimeException("Failed to spawn `" + executable + " rpc`: " + e.getMessage(), e);
        }

        PiguRpc rpc = new PiguRpc(
                proc,
                opts.requestTimeoutMs(),
                opts.beforePrompt(),
                opts.afterTurn(),
                opts.onToolCall());
        try {
            rpc.call("initialize", PiguJson.obj("client", "pigu-sdk-java"));
            for (Map<String, Object> prov : opts.providers()) {
                rpc.configureProvider(prov);
            }
        } catch (RuntimeException err) {
            rpc.close();
            throw err;
        }
        return rpc;
    }

    public RpcConfigNamespace config() {
        return config;
    }

    public RpcAgentsNamespace agents() {
        return agents;
    }

    public RpcToolsNamespace tools() {
        return tools;
    }

    public RpcSessionsNamespace sessions() {
        return sessions;
    }

    public RpcMemoryNamespace memory() {
        return memory;
    }

    public RpcMcpNamespace mcp() {
        return mcp;
    }

    public RpcFsNamespace fs() {
        return fs;
    }

    public RpcVcsNamespace vcs() {
        return vcs;
    }

    public RpcWebsearchNamespace websearch() {
        return websearch;
    }

    public Map<String, Object> configureProvider(Map<String, Object> configInput) {
        return PiguJson.asMap(PiguJson.asMap(call("provider.configure", configInput)).get("provider"));
    }

    public boolean removeProvider(String providerId) {
        return PiguJson.asBool(PiguJson.asMap(call("provider.remove", PiguJson.obj("id", providerId))).get("removed"));
    }

    public List<Map<String, Object>> listSkills(String directory) {
        Map<String, Object> params = (directory != null && !directory.isEmpty())
                ? PiguJson.obj("directory", directory)
                : PiguJson.obj();
        return PiguJson.asMapList(PiguJson.asMap(call("skill.list", params)).get("skills"));
    }

    public boolean ping() {
        Map<String, Object> res = PiguJson.asMap(call("ping", PiguJson.obj()));
        return PiguJson.asBool(res.get("ok")) || PiguJson.asBool(res.get("pong"));
    }

    public List<Map<String, Object>> providers() {
        return PiguJson.asMapList(PiguJson.asMap(call("provider.list", PiguJson.obj())).get("providers"));
    }

    public List<Map<String, Object>> models() {
        return PiguJson.asMapList(PiguJson.asMap(call("model.list", PiguJson.obj())).get("models"));
    }

    public Object call(String method, Map<String, Object> params) {
        if (closed.get()) {
            throw new IllegalStateException("PiguRpc connection is closed");
        }
        long id = nextId.getAndIncrement();
        CompletableFuture<Object> future = new CompletableFuture<>();
        pending.put(id, future);
        Map<String, Object> req = PiguJson.obj(
                "jsonrpc", "2.0",
                "id", id,
                "method", method,
                "params", params != null ? params : PiguJson.obj());
        writeLine(PiguJson.stringify(req));
        try {
            return future.get(requestTimeoutMs, TimeUnit.MILLISECONDS);
        } catch (TimeoutException e) {
            pending.remove(id);
            throw new PiguRpcError(-32_000, "Timed out waiting for RPC response to `" + method + "`");
        } catch (InterruptedException e) {
            pending.remove(id);
            Thread.currentThread().interrupt();
            throw new PiguRpcError(-32_000, "Interrupted waiting for RPC response to `" + method + "`");
        } catch (ExecutionException e) {
            Throwable cause = e.getCause();
            if (cause instanceof RuntimeException re) {
                throw re;
            }
            throw new PiguRpcError(-32_000, cause != null ? cause.getMessage() : e.getMessage());
        }
    }

    @Override
    public void close() {
        if (!closed.compareAndSet(false, true)) {
            return;
        }
        try {
            if (process.isAlive()) {
                long id = nextId.getAndIncrement();
                writeLine(PiguJson.stringify(PiguJson.obj(
                        "jsonrpc", "2.0", "id", id, "method", "shutdown", "params", PiguJson.obj())));
            }
        } catch (RuntimeException ignored) {
            // ignore
        }
        try {
            stdin.close();
        } catch (IOException ignored) {
            // ignore
        }
        callbackExecutor.shutdownNow();
        if (process.isAlive()) {
            try {
                if (!process.waitFor(2, TimeUnit.SECONDS)) {
                    process.destroy();
                    if (!process.waitFor(2, TimeUnit.SECONDS)) {
                        process.destroyForcibly();
                    }
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                process.destroyForcibly();
            }
        }
        for (CompletableFuture<Object> fut : pending.values()) {
            fut.completeExceptionally(new PiguRpcError(-32_000, "PiguRpc closed"));
        }
        pending.clear();
    }

    // =========================================================================
    // Namespaces
    // =========================================================================

    public final class RpcAgentsNamespace {
        public List<Map<String, Object>> list() {
            return PiguJson.asMapList(PiguJson.asMap(call("agent.list", PiguJson.obj())).get("agents"));
        }

        public Map<String, Object> get(String agentId) {
            return PiguJson.asMap(PiguJson.asMap(call("agent.get", PiguJson.obj("id", agentId))).get("agent"));
        }

        public Map<String, Object> register(Map<String, Object> spec) {
            return PiguJson.asMap(PiguJson.asMap(call("agent.register", spec)).get("agent"));
        }

        public void remove(String agentId) {
            call("agent.remove", PiguJson.obj("id", agentId));
        }
    }

    public final class RpcToolsNamespace {
        public List<Map<String, Object>> list() {
            return PiguJson.asMapList(PiguJson.asMap(call("tool.list", PiguJson.obj())).get("tools"));
        }

        public Map<String, Object> register(
                String name,
                String description,
                Map<String, Object> parameters,
                PiguToolHandler handler) {
            ensureSubscribed();
            toolHandlers.put(name, handler);
            Map<String, Object> params = PiguJson.obj(
                    "name", name,
                    "description", description,
                    "parameters", parameters != null
                            ? parameters
                            : PiguJson.obj("type", "object", "properties", PiguJson.obj()));
            return PiguJson.asMap(PiguJson.asMap(call("tool.register", params)).get("tool"));
        }

        public void unregister(String name) {
            toolHandlers.remove(name);
            call("tool.unregister", PiguJson.obj("name", name));
        }
    }

    public final class RpcSessionsNamespace {
        public Map<String, Object> create(Map<String, Object> input) {
            Map<String, Object> params = new LinkedHashMap<>();
            if (input != null) {
                params.putAll(input);
                if (params.containsKey("directory") && !params.containsKey("location")) {
                    Object dirVal = params.remove("directory");
                    if (dirVal != null) {
                        params.put("location", PiguJson.obj("directory", String.valueOf(dirVal)));
                    }
                }
            }
            return PiguJson.asMap(PiguJson.asMap(call("session.create", params)).get("session"));
        }

        public Map<String, Object> get(String sessionId) {
            return PiguJson.asMap(PiguJson.asMap(call("session.get", PiguJson.obj("sessionID", sessionId))).get("session"));
        }

        public List<Map<String, Object>> list(int limit) {
            return list(limit, null);
        }

        public List<Map<String, Object>> list(int limit, String namespace) {
            Map<String, Object> params = new LinkedHashMap<>();
            params.put("limit", limit);
            if (namespace != null && !namespace.isEmpty()) {
                params.put("namespace", namespace);
            }
            return PiguJson.asMapList(PiguJson.asMap(call("session.list", params)).get("sessions"));
        }

        public List<Map<String, Object>> messages(String sessionId, int limit) {
            return PiguJson.asMapList(PiguJson.asMap(
                    call("session.messages", PiguJson.obj("sessionID", sessionId, "limit", limit))).get("messages"));
        }

        public Map<String, Object> prompt(String sessionId, String text) {
            return prompt(sessionId, PiguJson.obj("text", text));
        }

        public Map<String, Object> prompt(String sessionId, Map<String, Object> input) {
            Map<String, Object> params = new LinkedHashMap<>();
            if (input != null) {
                params.putAll(input);
            }
            if (beforePromptHook != null) {
                Map<String, Object> hooked = beforePromptHook.apply(sessionId, params);
                if (hooked != null) {
                    params = new LinkedHashMap<>(hooked);
                }
            }
            params.put("sessionID", sessionId);
            return PiguJson.asMap(call("session.prompt", params));
        }

        public void waitIdle(String sessionId) {
            call("session.wait", PiguJson.obj("sessionID", sessionId));
        }

        public void interrupt(String sessionId) {
            call("session.interrupt", PiguJson.obj("sessionID", sessionId));
        }

        public Map<String, Object> fork(String sessionId, String beforeMessageId) {
            Map<String, Object> params = (beforeMessageId != null && !beforeMessageId.isEmpty())
                    ? PiguJson.obj("sessionID", sessionId, "before", beforeMessageId)
                    : PiguJson.obj("sessionID", sessionId);
            return PiguJson.asMap(PiguJson.asMap(call("session.fork", params)).get("session"));
        }

        public Map<String, Object> revertStage(String sessionId, String messageId, boolean files) {
            return PiguJson.asMap(PiguJson.asMap(call(
                    "session.revert_stage",
                    PiguJson.obj("sessionID", sessionId, "messageID", messageId, "files", files))).get("revert"));
        }

        public void revertClear(String sessionId) {
            call("session.revert_clear", PiguJson.obj("sessionID", sessionId));
        }

        public void revertCommit(String sessionId) {
            call("session.revert_commit", PiguJson.obj("sessionID", sessionId));
        }

        public String generate(String sessionId, String promptText, String system) {
            Map<String, Object> params = new LinkedHashMap<>();
            params.put("sessionID", sessionId);
            params.put("prompt", promptText);
            if (system != null && !system.isEmpty()) {
                params.put("system", system);
            }
            return PiguJson.asString(PiguJson.asMap(call("session.generate", params)).get("text"));
        }

        public Map<String, Object> move(String sessionId, String directory) {
            return PiguJson.asMap(PiguJson.asMap(call(
                    "session.move", PiguJson.obj("sessionID", sessionId, "directory", directory))).get("session"));
        }

        public void stream(String sessionId, String text, Consumer<Map<String, Object>> onEvent) {
            stream(sessionId, PiguJson.obj("text", text), onEvent);
        }

        public void stream(String sessionId, Map<String, Object> promptInput, Consumer<Map<String, Object>> onEvent) {
            ensureSubscribed();
            BlockingQueue<Map<String, Object>> queue = new LinkedBlockingQueue<>();
            Consumer<Map<String, Object>> listener = event -> {
                Map<String, Object> data = PiguJson.asMap(event.get("data"));
                if (!sessionId.equals(PiguJson.asString(data.get("sessionID")))) {
                    return;
                }
                Map<String, Object> mapped = PiguClient.mapStreamEvent(sessionId, event);
                queue.offer(mapped);
                String kind = PiguJson.asString(mapped.get("type"));
                if ("completed".equals(kind) || "failed".equals(kind) || "interrupted".equals(kind)) {
                    queue.offer(SENTINEL);
                }
            };
            eventListeners.add(listener);
            try {
                prompt(sessionId, promptInput);
                while (true) {
                    Map<String, Object> item = queue.poll(requestTimeoutMs, TimeUnit.MILLISECONDS);
                    if (item == null) {
                        throw new PiguRpcError(-32_000, "Timed out waiting for session stream completion");
                    }
                    if (item == SENTINEL) {
                        break;
                    }
                    onEvent.accept(item);
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new PiguRpcError(-32_000, "Interrupted while streaming session");
            } finally {
                eventListeners.remove(listener);
            }
        }

        public Map<String, Object> ask(String sessionId, String text) {
            return ask(sessionId, PiguJson.obj("text", text));
        }

        public Map<String, Object> ask(String sessionId, Map<String, Object> promptInput) {
            StringBuilder outText = new StringBuilder();
            StringBuilder reasoning = new StringBuilder();
            Map<String, Map<String, Object>> byCallId = new LinkedHashMap<>();
            List<Map<String, Object>> anonTools = new ArrayList<>();
            Map<String, Object> usage = PiguClient.emptyUsage();
            String[] outcome = {"succeeded"};
            String[] errorMsg = {null};

            stream(sessionId, promptInput, item -> {
                String kind = PiguJson.asString(item.get("type"));
                switch (kind) {
                    case "text" -> outText.append(PiguJson.asString(item.get("delta")));
                    case "reasoning" -> reasoning.append(PiguJson.asString(item.get("delta")));
                    case "usage" -> {
                        if (item.get("usage") instanceof Map<?, ?> um) {
                            PiguClient.accumulateUsage(usage, PiguJson.asMap(um));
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
                    case "completed" -> PiguClient.overrideUsageIfNonZero(usage, item.get("usage"));
                    case "failed" -> {
                        outcome[0] = "failed";
                        errorMsg[0] = PiguJson.asString(item.get("message"));
                        PiguClient.overrideUsageIfNonZero(usage, item.get("usage"));
                    }
                    case "interrupted" -> {
                        outcome[0] = "interrupted";
                        PiguClient.overrideUsageIfNonZero(usage, item.get("usage"));
                    }
                    default -> {
                        // ignore
                    }
                }
            });

            List<Map<String, Object>> toolCalls = new ArrayList<>(byCallId.values());
            toolCalls.addAll(anonTools);
            String finalText = outText.toString();
            Map<String, Object> res = new LinkedHashMap<>();
            res.put("sessionID", sessionId);
            res.put("text", finalText);
            res.put("reasoning", reasoning.toString());
            res.put("toolCalls", toolCalls);
            res.put("usage", usage);
            res.put("json", PiguClient.tryParseStructuredJson(finalText));
            res.put("outcome", outcome[0]);
            res.put("error", errorMsg[0]);
            if (afterTurnHook != null) {
                afterTurnHook.accept(res);
            }
            return res;
        }
    }

    public final class RpcConfigNamespace {
        public Map<String, Object> get() {
            return PiguJson.asMap(call("config.get", PiguJson.obj()));
        }

        public Map<String, Object> update(Map<String, Object> patch) {
            return PiguJson.asMap(call("config.update", PiguJson.obj("patch", patch != null ? patch : PiguJson.obj())));
        }
    }

    public final class RpcMemoryNamespace {
        public Map<String, Object> snapshot(Map<String, Object> params) {
            return PiguJson.asMap(call("memory.snapshot", params != null ? params : PiguJson.obj()));
        }

        public Map<String, Object> upsert(Map<String, Object> params) {
            return PiguJson.asMap(call("memory.upsert", params));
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
            return PiguJson.asMap(call("memory.toggle", params));
        }

        public boolean remove(String id, String namespace) {
            Map<String, Object> params = (namespace != null && !namespace.isEmpty())
                    ? PiguJson.obj("id", id, "namespace", namespace)
                    : PiguJson.obj("id", id);
            return PiguJson.asBool(PiguJson.asMap(call("memory.remove", params)).get("removed"));
        }
    }

    public final class RpcMcpNamespace {
        public List<Map<String, Object>> list() {
            return PiguJson.asMapList(PiguJson.asMap(call("mcp.list", PiguJson.obj())).get("servers"));
        }

        public Map<String, Object> add(String name, Map<String, Object> config) {
            return PiguJson.asMap(call("mcp.add", PiguJson.obj("name", name, "config", config)));
        }

        public void remove(String name) {
            call("mcp.remove", PiguJson.obj("name", name));
        }

        public void connect(String name) {
            call("mcp.connect", PiguJson.obj("name", name));
        }

        public void disconnect(String name) {
            call("mcp.disconnect", PiguJson.obj("name", name));
        }

        public Map<String, Object> resources() {
            return PiguJson.asMap(call("mcp.resources", PiguJson.obj()));
        }
    }

    public final class RpcFsNamespace {
        public List<Map<String, Object>> list(String relPath) {
            Map<String, Object> params = (relPath != null && !relPath.isEmpty())
                    ? PiguJson.obj("path", relPath)
                    : PiguJson.obj();
            return PiguJson.asMapList(PiguJson.asMap(call("fs.list", params)).get("entries"));
        }

        public List<Map<String, Object>> find(String query, String type) {
            Map<String, Object> params = new LinkedHashMap<>();
            params.put("query", query);
            if (type != null && !type.isEmpty()) {
                params.put("type", type);
            }
            return PiguJson.asMapList(PiguJson.asMap(call("fs.find", params)).get("entries"));
        }

        public String read(String relPath) {
            return PiguJson.asString(PiguJson.asMap(call("fs.read", PiguJson.obj("path", relPath))).get("content"));
        }

        public Map<String, Object> write(String relPath, String content) {
            return PiguJson.asMap(call("fs.write", PiguJson.obj("path", relPath, "content", content)));
        }
    }

    public final class RpcVcsNamespace {
        public List<Map<String, Object>> status() {
            return PiguJson.asMapList(PiguJson.asMap(call("vcs.status", PiguJson.obj())).get("files"));
        }

        public List<Object> branches() {
            return PiguJson.asList(PiguJson.asMap(call("vcs.branches", PiguJson.obj())).get("branches"));
        }

        public List<Map<String, Object>> diff() {
            return PiguJson.asMapList(PiguJson.asMap(call("vcs.diff", PiguJson.obj())).get("files"));
        }
    }

    public final class RpcWebsearchNamespace {
        public List<Map<String, Object>> providers() {
            return PiguJson.asMapList(PiguJson.asMap(call("websearch.providers", PiguJson.obj())).get("providers"));
        }

        public Map<String, Object> search(String query, Integer limit) {
            Map<String, Object> params = new LinkedHashMap<>();
            params.put("query", query);
            if (limit != null) {
                params.put("limit", limit);
            }
            return PiguJson.asMap(call("websearch.search", params));
        }
    }

    // =========================================================================
    // Internal Framing
    // =========================================================================

    private void ensureSubscribed() {
        if (subscribed.compareAndSet(false, true)) {
            call("events.subscribe", PiguJson.obj());
        }
    }

    private void writeLine(String line) {
        synchronized (writeLock) {
            try {
                stdin.write(line);
                stdin.newLine();
                stdin.flush();
            } catch (IOException e) {
                throw new PiguRpcError(-32_000, "Failed writing to pigu rpc stdin: " + e.getMessage());
            }
        }
    }

    private void readStdoutLoop() {
        try (BufferedReader reader = new BufferedReader(
                new InputStreamReader(process.getInputStream(), StandardCharsets.UTF_8))) {
            String line;
            while ((line = reader.readLine()) != null) {
                String trimmed = line.trim();
                if (trimmed.isEmpty()) {
                    continue;
                }
                Object parsed;
                try {
                    parsed = PiguJson.parse(trimmed);
                } catch (RuntimeException ignored) {
                    continue;
                }
                if (!(parsed instanceof Map<?, ?>)) {
                    continue;
                }
                Map<String, Object> msg = PiguJson.asMap(parsed);
                Object idObj = msg.get("id");
                if (idObj instanceof Number num) {
                    CompletableFuture<Object> fut = pending.remove(num.longValue());
                    if (fut != null) {
                        if (msg.get("error") instanceof Map<?, ?> errMap) {
                            Map<String, Object> err = PiguJson.asMap(errMap);
                            int code = err.get("code") instanceof Number n ? n.intValue() : -32_000;
                            String m = PiguJson.asString(err.get("message"));
                            fut.completeExceptionally(new PiguRpcError(code, m));
                        } else {
                            fut.complete(msg.get("result"));
                        }
                    }
                    continue;
                }
                String method = PiguJson.asString(msg.get("method"));
                if ("event".equals(method) && msg.get("params") instanceof Map<?, ?>) {
                    Map<String, Object> ev = PiguJson.asMap(msg.get("params"));
                    if ("sdk.tool.requested".equals(PiguJson.asString(ev.get("type")))) {
                        Map<String, Object> data = PiguJson.asMap(ev.get("data"));
                        callbackExecutor.submit(() -> dispatchRpcToolCall(data));
                    }
                    for (Consumer<Map<String, Object>> listener : eventListeners) {
                        listener.accept(ev);
                    }
                } else if ("tool.call".equals(method) && msg.get("params") instanceof Map<?, ?>) {
                    Map<String, Object> data = PiguJson.asMap(msg.get("params"));
                    callbackExecutor.submit(() -> dispatchRpcToolCall(data));
                }
            }
        } catch (IOException ignored) {
            // stream closed
        } finally {
            String tail = String.join("\n", stderrLines);
            for (CompletableFuture<Object> fut : pending.values()) {
                fut.completeExceptionally(new PiguRpcError(
                        -32_000, tail.isEmpty() ? "pigu rpc process exited" : "pigu rpc exited: " + tail));
            }
            pending.clear();
        }
    }

    private void readStderrLoop() {
        try (BufferedReader reader = new BufferedReader(
                new InputStreamReader(process.getErrorStream(), StandardCharsets.UTF_8))) {
            String line;
            while ((line = reader.readLine()) != null) {
                stderrLines.add(line);
                if (stderrLines.size() > 64) {
                    stderrLines.remove(0);
                }
            }
        } catch (IOException ignored) {
            // ignore
        }
    }

    private void dispatchRpcToolCall(Map<String, Object> data) {
        String callId = PiguJson.asString(data.get("callID"));
        String name = PiguJson.asString(data.get("name"));
        if (callId.isEmpty() || name.isEmpty()) {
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
            call("tool.reply", PiguJson.obj("callID", callId, "output", result != null ? result : "ok"));
        } catch (Exception err) {
            try {
                String msg = err.getMessage() != null ? err.getMessage() : err.getClass().getSimpleName();
                call("tool.reply", PiguJson.obj("callID", callId, "error", msg));
            } catch (RuntimeException ignored) {
                // ignore
            }
        }
    }
}
