package com.pigu.sdk;

import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * Fluent configuration options for spawning a managed {@code pigu serve} or {@code pigu rpc} kernel process.
 */
public final class PiguSpawnOptions {
    private String bin;
    private String directory;
    private String dataDir;
    private String configDir;
    private String password;
    private boolean autoApprove;
    private long startupTimeoutMs = 20_000L;
    private long requestTimeoutMs = 120_000L;
    private final Map<String, String> env = new LinkedHashMap<>();

    private PiguSpawnOptions() {}

    public static PiguSpawnOptions defaults() {
        return new PiguSpawnOptions();
    }

    public PiguSpawnOptions bin(String bin) {
        this.bin = bin;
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

    public String directory() {
        return directory;
    }

    public String dataDir() {
        return dataDir;
    }

    public String configDir() {
        return configDir;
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
