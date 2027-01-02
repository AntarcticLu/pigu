package com.pigu.sdk;

import java.io.IOException;
import java.io.InputStream;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.time.Duration;
import java.util.Base64;
import java.util.HexFormat;
import java.util.LinkedHashMap;
import java.util.Locale;
import java.util.Map;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

/**
 * Standalone {@code < 6 MB} Pigu CLI binary resolver, SHA-256 verified auto-downloader,
 * and multimodal file attachment helper (JDK 17 stdlib only).
 */
public final class PiguBinary {
    private static final String DEFAULT_RELEASE_BASE = "https://github.com/AntarcticLu/pigu/releases";

    private PiguBinary() {}

    public static String resolveBinary(PiguSpawnOptions opts) {
        if (opts != null && opts.bin() != null && !opts.bin().isEmpty()) {
            return opts.bin();
        }
        String envBin = System.getenv("PIGU_BIN");
        if (envBin != null && !envBin.isBlank()) {
            return envBin.trim();
        }
        String exeName = binaryFileName();
        Path home = Path.of(System.getProperty("user.home"));
        for (Path cand : new Path[] {
                home.resolve(".pigu").resolve("bin").resolve(exeName),
                home.resolve(".local").resolve("bin").resolve(exeName)
        }) {
            if (Files.isRegularFile(cand)) {
                return cand.toAbsolutePath().toString();
            }
        }
        String onPath = findOnPath(exeName);
        if (onPath != null) {
            return onPath;
        }
        if (opts != null && opts.autoDownload()) {
            return ensureBinary(opts.version(), opts.downloadBaseUrl(), null, true);
        }
        return exeName;
    }

    public static String ensureBinary(
            String version,
            String downloadBaseUrl,
            Path cacheDir,
            boolean verifySha256) {
        String verKey = (version == null || version.isBlank()) ? "latest" : version.trim();
        Path cacheRoot = cacheDir != null
                ? cacheDir
                : Path.of(System.getProperty("user.home"), ".pigu", "cache", "bin");
        Path targetDir = cacheRoot.resolve(verKey);
        String exeName = binaryFileName();
        Path targetBin = targetDir.resolve(exeName);
        if (Files.isRegularFile(targetBin)) {
            return targetBin.toAbsolutePath().toString();
        }

        String[] assetInfo = resolvePlatformAsset();
        String assetName = assetInfo[0];
        String archiveType = assetInfo[1];
        String downloadUrl = buildDownloadUrl(assetName, version, downloadBaseUrl);

        HttpClient http = HttpClient.newBuilder()
                .connectTimeout(Duration.ofSeconds(20))
                .followRedirects(HttpClient.Redirect.NORMAL)
                .build();

        byte[] archiveBytes = fetchBytes(http, downloadUrl);
        if (verifySha256) {
            String expected = fetchExpectedSha256(http, assetName, version, downloadBaseUrl);
            if (expected != null) {
                String actual = sha256Hex(archiveBytes);
                if (!actual.equalsIgnoreCase(expected)) {
                    throw new IllegalStateException(
                            "SHA-256 mismatch for " + assetName + ": expected " + expected + ", got " + actual);
                }
            }
        }

        Path stageDir = null;
        try {
            Files.createDirectories(targetDir);
            stageDir = Files.createTempDirectory(targetDir, ".extract-");
            Path archivePath = stageDir.resolve(assetName);
            Files.write(archivePath, archiveBytes);

            if ("zip".equals(archiveType)) {
                extractZip(archivePath, stageDir);
            } else {
                Process proc = new ProcessBuilder("tar", "-xzf", archivePath.toString(), "-C", stageDir.toString())
                        .redirectErrorStream(true)
                        .start();
                int exit = proc.waitFor();
                if (exit != 0) {
                    throw new IOException("tar exited with status " + exit);
                }
            }

            Path extracted = Files.isRegularFile(stageDir.resolve("bin").resolve(exeName))
                    ? stageDir.resolve("bin").resolve(exeName)
                    : stageDir.resolve(exeName);
            if (!Files.isRegularFile(extracted)) {
                throw new IOException("Downloaded archive " + assetName + " did not contain " + exeName);
            }

            Path tmpTarget = targetDir.resolve("." + exeName + "." + ProcessHandle.current().pid() + ".tmp");
            Files.copy(extracted, tmpTarget, StandardCopyOption.REPLACE_EXISTING);
            if (!isWindows()) {
                tmpTarget.toFile().setExecutable(true, false);
            }
            Files.move(tmpTarget, targetBin, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
            return targetBin.toAbsolutePath().toString();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new RuntimeException("Interrupted downloading Pigu CLI", e);
        } catch (IOException e) {
            throw new RuntimeException("Failed installing Pigu CLI from " + downloadUrl + ": " + e.getMessage(), e);
        } finally {
            if (stageDir != null) {
                deleteRecursive(stageDir);
            }
        }
    }

    /** Loads a local image or file as an inline {@code data:} URI attachment ready for {@code sessions().prompt/ask}. */
    public static Map<String, Object> attachmentFromFile(Path filePath, String mimeOverride) {
        try {
            byte[] raw = Files.readAllBytes(filePath);
            String mime = (mimeOverride != null && !mimeOverride.isBlank())
                    ? mimeOverride.trim()
                    : guessMime(filePath.getFileName().toString());
            String b64 = Base64.getEncoder().encodeToString(raw);
            Map<String, Object> out = new LinkedHashMap<>();
            out.put("name", filePath.getFileName().toString());
            out.put("mime", mime);
            out.put("uri", "data:" + mime + ";base64," + b64);
            return out;
        } catch (IOException e) {
            throw new RuntimeException("Failed reading attachment file " + filePath + ": " + e.getMessage(), e);
        }
    }

    private static boolean isWindows() {
        return System.getProperty("os.name", "").toLowerCase(Locale.ROOT).contains("win");
    }

    private static String binaryFileName() {
        return isWindows() ? "pigu.exe" : "pigu";
    }

    private static String findOnPath(String exeName) {
        String pathEnv = System.getenv("PATH");
        if (pathEnv == null || pathEnv.isEmpty()) {
            return null;
        }
        String sep = isWindows() ? ";" : ":";
        for (String dir : pathEnv.split(java.util.regex.Pattern.quote(sep))) {
            if (dir.isBlank()) {
                continue;
            }
            Path cand = Path.of(dir.trim(), exeName);
            if (Files.isRegularFile(cand)) {
                return cand.toAbsolutePath().toString();
            }
        }
        return null;
    }

    private static String[] resolvePlatformAsset() {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
        String rawArch = System.getProperty("os.arch", "").toLowerCase(Locale.ROOT);
        String arch;
        if ("aarch64".equals(rawArch) || "arm64".equals(rawArch)) {
            arch = "arm64";
        } else if ("x86_64".equals(rawArch) || "amd64".equals(rawArch) || "x64".equals(rawArch)) {
            arch = "x64";
        } else {
            throw new IllegalStateException("Unsupported CPU architecture for Pigu CLI: " + rawArch);
        }
        if (os.contains("mac") || os.contains("darwin")) {
            return new String[] {"pigu-cli-darwin-" + arch + ".tar.gz", "tar.gz"};
        }
        if (os.contains("linux")) {
            return new String[] {"pigu-cli-linux-" + arch + ".tar.gz", "tar.gz"};
        }
        if (os.contains("win") && "x64".equals(arch)) {
            return new String[] {"pigu-cli-windows-x64.zip", "zip"};
        }
        throw new IllegalStateException("Unsupported OS/arch for Pigu CLI: " + os + "/" + arch);
    }

    private static String buildDownloadUrl(String assetName, String version, String customBase) {
        if (customBase != null && !customBase.isBlank()) {
            return customBase.trim().replaceAll("/+$", "") + "/" + assetName;
        }
        if (version != null && !version.isBlank() && !"latest".equalsIgnoreCase(version.trim())) {
            String v = version.trim();
            String tag = v.startsWith("v") ? v : "v" + v;
            return DEFAULT_RELEASE_BASE + "/download/" + URLEncoder.encode(tag, StandardCharsets.UTF_8) + "/" + assetName;
        }
        return DEFAULT_RELEASE_BASE + "/latest/download/" + assetName;
    }

    private static byte[] fetchBytes(HttpClient http, String url) {
        try {
            HttpRequest req = HttpRequest.newBuilder(URI.create(url))
                    .header("User-Agent", "pigu-sdk-java")
                    .timeout(Duration.ofSeconds(120))
                    .GET()
                    .build();
            HttpResponse<byte[]> resp = http.send(req, HttpResponse.BodyHandlers.ofByteArray());
            if (resp.statusCode() < 200 || resp.statusCode() >= 300) {
                throw new RuntimeException("HTTP " + resp.statusCode() + " downloading " + url);
            }
            return resp.body();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            throw new RuntimeException("Interrupted downloading " + url, e);
        } catch (IOException e) {
            throw new RuntimeException("Failed downloading " + url + ": " + e.getMessage(), e);
        }
    }

    private static String fetchExpectedSha256(
            HttpClient http,
            String assetName,
            String version,
            String downloadBaseUrl) {
        try {
            String url = buildDownloadUrl("SHA256SUMS.txt", version, downloadBaseUrl);
            HttpRequest req = HttpRequest.newBuilder(URI.create(url))
                    .header("User-Agent", "pigu-sdk-java")
                    .timeout(Duration.ofSeconds(30))
                    .GET()
                    .build();
            HttpResponse<String> resp = http.send(req, HttpResponse.BodyHandlers.ofString(StandardCharsets.UTF_8));
            if (resp.statusCode() < 200 || resp.statusCode() >= 300) {
                return null;
            }
            for (String line : resp.body().split("\\R")) {
                String trimmed = line.trim();
                int sp = trimmed.indexOf(' ');
                if (sp == 64) {
                    String digest = trimmed.substring(0, 64);
                    String fname = trimmed.substring(sp + 1).trim();
                    if (fname.startsWith("*")) {
                        fname = fname.substring(1).trim();
                    }
                    if (assetName.equals(fname)) {
                        return digest.toLowerCase(Locale.ROOT);
                    }
                }
            }
            return null;
        } catch (Exception ignored) {
            return null;
        }
    }

    private static String sha256Hex(byte[] bytes) {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            return HexFormat.of().formatHex(md.digest(bytes));
        } catch (NoSuchAlgorithmException e) {
            throw new IllegalStateException(e);
        }
    }

    private static void extractZip(Path zipPath, Path destDir) throws IOException {
        Path normDest = destDir.toAbsolutePath().normalize();
        try (InputStream fis = Files.newInputStream(zipPath);
             ZipInputStream zis = new ZipInputStream(fis)) {
            ZipEntry entry;
            while ((entry = zis.getNextEntry()) != null) {
                Path target = normDest.resolve(entry.getName()).normalize();
                if (!target.startsWith(normDest)) {
                    throw new IOException("Blocked Zip Slip path: " + entry.getName());
                }
                if (entry.isDirectory()) {
                    Files.createDirectories(target);
                } else {
                    if (target.getParent() != null) {
                        Files.createDirectories(target.getParent());
                    }
                    Files.copy(zis, target, StandardCopyOption.REPLACE_EXISTING);
                }
                zis.closeEntry();
            }
        }
    }

    private static void deleteRecursive(Path root) {
        try (var stream = Files.walk(root)) {
            stream.sorted(java.util.Comparator.reverseOrder()).forEach(p -> {
                try {
                    Files.deleteIfExists(p);
                } catch (IOException ignored) {
                    // ignore cleanup errors
                }
            });
        } catch (IOException ignored) {
            // ignore
        }
    }

    private static String guessMime(String fileName) {
        String lower = fileName.toLowerCase(Locale.ROOT);
        if (lower.endsWith(".png")) return "image/png";
        if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
        if (lower.endsWith(".webp")) return "image/webp";
        if (lower.endsWith(".gif")) return "image/gif";
        if (lower.endsWith(".svg")) return "image/svg+xml";
        if (lower.endsWith(".pdf")) return "application/pdf";
        if (lower.endsWith(".txt")) return "text/plain";
        if (lower.endsWith(".md")) return "text/markdown";
        if (lower.endsWith(".json")) return "application/json";
        if (lower.endsWith(".csv")) return "text/csv";
        return "application/octet-stream";
    }
}
