package com.pigu.sdk;

import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.BiFunction;
import java.util.function.Consumer;

/**
 * Fluent configuration options for spawning a managed {@code pigu serve} or {@code pigu rpc} kernel process.
 */
public final class PiguSpawnOptions {
    private String bin;
    private boolean autoDownload;
    private String downloadBaseUrl;
    private String version;
    private String directory;
    private String dataDir;
    private String configDir;
    private String toolProfile;
    private String namespace;
    private String password;
    private boolean autoApprove;
    private long startupTimeoutMs = 20_000L;
    private long requestTimeoutMs = 120_000L;
    private final Map<String, String> env = new LinkedHashMap<>();
    private final List<Map<String, Object>> providers = new ArrayList<>();
    private BiFunction<String, Map<String, Object>, Map<String, Object>> beforePrompt;
    private Consumer<Map<String, Object>> afterTurn;
    private Consumer<Map<String, Object>> onToolCall;

    private PiguSpawnOptions() {}

    public static PiguSpawnOptions defaults() {
        return new PiguSpawnOptions();
    }

    public PiguSpawnOptions bin(String bin) {
        this.bin = bin;
        return this;
    }

    public PiguSpawnOptions autoDownload(boolean autoDownload) {
        this.autoDownload = autoDownload;
        return this;
    }

    public PiguSpawnOptions downloadBaseUrl(String downloadBaseUrl) {
        this.downloadBaseUrl = downloadBaseUrl;
        return this;
    }

    public PiguSpawnOptions version(String version) {
        this.version = version;
        return this;
    }

    public PiguSpawnOptions directory(String directory) {
        this.directory = directory;
        return this;
    }

    public PiguSpawnOptions dataDir(String dataDir) {
        this.dataDir = dataDir;
        return this;
    }

    public PiguSpawnOptions configDir(String configDir) {
        this.configDir = configDir;
        return this;
    }

    public PiguSpawnOptions toolProfile(String toolProfile) {
        this.toolProfile = toolProfile;
        return this;
    }

    public PiguSpawnOptions namespace(String namespace) {
        this.namespace = namespace;
        return this;
    }

    public PiguSpawnOptions addProvider(Map<String, Object> providerConfig) {
        if (providerConfig != null) {
            this.providers.add(providerConfig);
        }
        return this;
    }

    public PiguSpawnOptions beforePrompt(BiFunction<String, Map<String, Object>, Map<String, Object>> hook) {
        this.beforePrompt = hook;
        return this;
    }

    public PiguSpawnOptions afterTurn(Consumer<Map<String, Object>> hook) {
        this.afterTurn = hook;
        return this;
    }

    public PiguSpawnOptions onToolCall(Consumer<Map<String, Object>> hook) {
        this.onToolCall = hook;
        return this;
    }

    public PiguSpawnOptions password(String password) {
        this.password = password;
        return this;
    }

    public PiguSpawnOptions autoApprove(boolean autoApprove) {
        this.autoApprove = autoApprove;
        return this;
    }

    public PiguSpawnOptions startupTimeoutMs(long startupTimeoutMs) {
        this.startupTimeoutMs = startupTimeoutMs;
        return this;
    }

    public PiguSpawnOptions requestTimeoutMs(long requestTimeoutMs) {
        this.requestTimeoutMs = requestTimeoutMs;
        return this;
    }

    public PiguSpawnOptions env(String key, String value) {
        this.env.put(key, value);
        return this;
    }

    public String bin() {
        return bin;
    }

    public boolean autoDownload() {
        return autoDownload;
    }

    public String downloadBaseUrl() {
        return downloadBaseUrl;
    }

    public String version() {
        return version;
    }

    public String directory() {
        return directory;
    }

    public String dataDir() {
        return dataDir;
    }

    public String configDir() {
        return configDir;
    }

    public String toolProfile() {
        return toolProfile;
    }

    public String namespace() {
        return namespace;
    }

    public List<Map<String, Object>> providers() {
        return Collections.unmodifiableList(providers);
    }

    public BiFunction<String, Map<String, Object>, Map<String, Object>> beforePrompt() {
        return beforePrompt;
    }

    public Consumer<Map<String, Object>> afterTurn() {
        return afterTurn;
    }

    public Consumer<Map<String, Object>> onToolCall() {
        return onToolCall;
    }

    public String password() {
        return password;
    }

    public boolean autoApprove() {
        return autoApprove;
    }

    public long startupTimeoutMs() {
        return startupTimeoutMs;
    }

    public long requestTimeoutMs() {
        return requestTimeoutMs;
    }

    public Map<String, String> env() {
        return Collections.unmodifiableMap(env);
    }
}
