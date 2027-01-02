package com.pigu.sdk;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.SecureRandom;
import java.time.Duration;
import java.util.ArrayList;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Primary entrypoint for spawning or connecting to the pure-Rust Pigu AI workspace kernel from Java.
 */
public final class Pigu {
    private static final Pattern LISTEN_PATTERN = Pattern.compile("listening on\\s+(https?://\\S+)");
    private static final SecureRandom RNG = new SecureRandom();

    private Pigu() {}

    /** Spawns an ephemeral loopback {@code pigu serve} kernel and returns an authenticated {@link PiguClient}. */
    public static PiguClient spawn(PiguSpawnOptions options) {
        PiguSpawnOptions opts = options != null ? options : PiguSpawnOptions.defaults();
        String executable = PiguBinary.resolveBinary(opts);
        String password = opts.password();
        if (password == null || password.isEmpty()) {
            byte[] buf = new byte[16];
            RNG.nextBytes(buf);
            password = HexFormat.of().formatHex(buf);
        }

        List<String> args = new ArrayList<>();
        args.add(executable);
        args.add("serve");
        args.add("--hostname");
        args.add("127.0.0.1");
        args.add("--port");
        args.add("0");
        args.add("--password");
        args.add(password);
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
        pb.redirectErrorStream(true);
        if (opts.directory() != null && !opts.directory().isEmpty()) {
            pb.directory(Path.of(opts.directory()).toFile());
        }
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
            throw new RuntimeException("Failed to spawn `" + executable + " serve`: " + e.getMessage(), e);
        }

        CompletableFuture<String> urlFuture = new CompletableFuture<>();
        StringBuilder logTail = new StringBuilder();
        Thread readerThread = new Thread(() -> {
            try (BufferedReader reader = new BufferedReader(
                    new InputStreamReader(proc.getInputStream(), StandardCharsets.UTF_8))) {
                String line;
                while ((line = reader.readLine()) != null) {
                    synchronized (logTail) {
                        if (logTail.length() < 8192) {
                            logTail.append(line).append('\n');
                        }
                    }
                    if (!urlFuture.isDone()) {
                        Matcher m = LISTEN_PATTERN.matcher(line);
                        if (m.find()) {
                            urlFuture.complete(m.group(1));
                        }
                    }
                }
                if (!urlFuture.isDone()) {
                    urlFuture.completeExceptionally(new RuntimeException(
                            "pigu serve exited before printing listening URL: " + logTail));
                }
            } catch (IOException e) {
                if (!urlFuture.isDone()) {
                    urlFuture.completeExceptionally(e);
                }
            }
        }, "pigu-serve-stdout");
        readerThread.setDaemon(true);
        readerThread.start();

        String baseUrl;
        try {
            baseUrl = urlFuture.get(opts.startupTimeoutMs(), TimeUnit.MILLISECONDS);
        } catch (Exception e) {
            proc.destroyForcibly();
            throw new RuntimeException(
                    "Timed out waiting for `" + executable + " serve` after " + opts.startupTimeoutMs() + "ms: " + logTail,
                    e);
        }

        PiguClient client = new PiguClient(
                baseUrl,
                password,
                opts.directory(),
                null,
                Duration.ofMillis(opts.requestTimeoutMs()),
                proc,
                opts.beforePrompt(),
                opts.afterTurn(),
                opts.onToolCall());
        if (!opts.providers().isEmpty()) {
            try {
                for (Map<String, Object> prov : opts.providers()) {
                    client.configureProvider(prov);
                }
            } catch (RuntimeException err) {
                client.close();
                throw err;
            }
        }
        return client;
    }

    /** Downloads the standalone {@code < 6 MB} pure-Rust CLI binary for the current OS/CPU into cache. */
    public static String ensureBinary(String version, String downloadBaseUrl) {
        return PiguBinary.ensureBinary(version, downloadBaseUrl, null, true);
    }

    /** Loads a local image or file as an inline {@code data:} URI attachment ready for {@code sessions().prompt/ask}. */
    public static Map<String, Object> attachmentFromFile(Path filePath, String mimeOverride) {
        return PiguBinary.attachmentFromFile(filePath, mimeOverride);
    }

    /** Connects to an already-running Pigu server (explicit URL or auto-discovered {@code service.json}). */
    public static PiguClient connect(String url, String password, String directory) {
        String resolvedUrl = url;
        String resolvedPassword = password;
        if (resolvedUrl == null || resolvedUrl.isEmpty()) {
            resolvedUrl = System.getenv("PIGU_SERVER_URL");
        }
        if (resolvedPassword == null || resolvedPassword.isEmpty()) {
            resolvedPassword = System.getenv("PIGU_SERVER_PASSWORD");
        }
        if (resolvedUrl == null || resolvedUrl.isEmpty()) {
            String xdgState = System.getenv("XDG_STATE_HOME");
            Path stateDir = (xdgState != null && !xdgState.isEmpty())
                    ? Path.of(xdgState, "pigu")
                    : Path.of(System.getProperty("user.home"), ".local", "state", "pigu");
            Path regFile = stateDir.resolve("service.json");
            if (Files.isRegularFile(regFile)) {
                try {
                    Map<String, Object> doc = PiguJson.asMap(PiguJson.parse(Files.readString(regFile, StandardCharsets.UTF_8)));
                    resolvedUrl = PiguJson.asString(doc.get("url"));
                    if (resolvedPassword == null || resolvedPassword.isEmpty()) {
                        resolvedPassword = PiguJson.asString(doc.get("password"));
                    }
                } catch (IOException ignored) {
                    // fall through
                }
            }
        }
        if (resolvedUrl == null || resolvedUrl.isEmpty()) {
            throw new IllegalStateException(
                    "No Pigu server URL found (pass url, set PIGU_SERVER_URL, or start `pigu service`).");
        }
        return new PiguClient(resolvedUrl, resolvedPassword, directory, null, Duration.ofSeconds(120), null);
    }

    /** Spawns a zero-port stdio JSON-RPC {@code pigu rpc} session. */
    public static PiguRpc rpc(PiguSpawnOptions options) {
        return PiguRpc.spawn(options);
    }
}
