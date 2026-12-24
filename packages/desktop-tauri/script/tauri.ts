import { copyFileSync, existsSync, mkdirSync, rmSync, statSync, writeFileSync } from "node:fs"
import os from "node:os"
import path from "node:path"

const packageRoot = path.resolve(import.meta.dirname, "..")
const manifestPath = path.join(packageRoot, "src-tauri", "Cargo.toml")
const fastCacheRoot = resolveFastCacheRoot()
const fastTargetDir = process.env.CARGO_TARGET_DIR || path.join(fastCacheRoot, "pigu-tauri-target")
// On Windows, `tauri_utils::config::FrontendDist` is `#[serde(untagged)]` with `Url(Url)` before
// `Directory(PathBuf)`, so an absolute drive path like `C:\...` parses as URL scheme `c:` and
// silently skips embedding all frontend assets! Always keep Windows `frontendDist` relative.
const fastDistDir =
  process.platform === "win32" ? path.join(packageRoot, "dist") : path.join(fastCacheRoot, "pigu-tauri-dist")
const tauriFrontendDist = process.platform === "win32" ? "../dist" : fastDistDir
const cargoBin = path.join(os.homedir(), ".cargo", "bin")

mkdirSync(fastCacheRoot, { recursive: true })

const env = {
  ...process.env,
  CARGO_TARGET_DIR: fastTargetDir,
  PATH: `${cargoBin}${path.delimiter}${process.env.PATH ?? ""}`,
}

function resolveFastCacheRoot() {
  if (process.env.PIGU_CACHE_DIR?.trim()) return process.env.PIGU_CACHE_DIR.trim()
  // Keep multi-GB Rust target caches off the macOS system volume when the workspace lives on an external drive.
  if (process.platform === "darwin" && packageRoot.startsWith("/Volumes/")) {
    const parts = packageRoot.split("/").filter(Boolean)
    if (parts.length >= 2) return path.join("/", parts[0], parts[1], ".pigu-cache")
  }
  if (process.platform === "darwin") return path.join(os.homedir(), "Library", "Caches")
  if (process.platform === "win32") return process.env.LOCALAPPDATA || os.tmpdir()
  return process.env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache")
}

function run(cmd: string[], cwd = packageRoot) {
  const proc = Bun.spawnSync(cmd, { cwd, env, stdin: "inherit", stdout: "inherit", stderr: "inherit" })
  if (proc.exitCode !== 0) process.exit(proc.exitCode)
}

function stageFastDist(rebuildWeb: boolean) {
  if (rebuildWeb || !existsSync(path.join(fastDistDir, "index.html"))) {
    const proc = Bun.spawnSync(["bun", "run", "build:web"], {
      cwd: packageRoot,
      env: { ...env, PIGU_TAURI_DIST_DIR: fastDistDir },
      stdin: "inherit",
      stdout: "inherit",
      stderr: "inherit",
    })
    if (proc.exitCode !== 0) process.exit(proc.exitCode)
  }
}

function verifyDistinctBinaries(desktopBin: string, cliBin: string) {
  const desktopSize = statSync(desktopBin).size
  const cliSize = statSync(cliBin).size

  if (desktopSize < 20 * 1024 * 1024) {
    console.error(`Desktop binary looks unexpectedly small (${desktopSize} bytes): ${desktopBin}`)
    process.exit(1)
  }

  if (cliSize < 5 * 1024 * 1024) {
    console.error(`CLI binary looks unexpectedly small (${cliSize} bytes): ${cliBin}`)
    process.exit(1)
  }

  if (desktopSize === cliSize) {
    console.error(
      `Desktop binary and CLI binary have identical byte size (${desktopSize}); possible case-insensitive collision!`,
    )
    process.exit(1)
  }
}

function resolveLocalMacosSignIdentity(): string | undefined {
  const configured = process.env.PIGU_MACOS_SIGN_IDENTITY?.trim()
  if (configured) return configured
  const found = Bun.spawnSync(["security", "find-identity", "-v", "-p", "codesigning"])
  if (found.exitCode !== 0) return undefined
  const stdout = found.stdout.toString()
  const preferred = ['"Pigu Local Dev"', '"Apple Development:', '"Developer ID Application:']
  for (const prefix of preferred) {
    const match = stdout.split("\n").find((line) => line.includes(prefix))
    const quoted = match?.match(/"([^"]+)"/)?.[1]
    if (quoted) return quoted
  }
  return undefined
}

function signMacosAppBundle(bundleAppPath: string) {
  if (process.platform !== "darwin" || !existsSync(bundleAppPath)) return
  const identity = resolveLocalMacosSignIdentity()
  if (!identity) return
  const signed = Bun.spawnSync(
    ["codesign", "--force", "--deep", "--sign", identity, "--identifier", "ai.pigu.desktop", bundleAppPath],
    { stdin: "inherit", stdout: "inherit", stderr: "inherit" },
  )
  if (signed.exitCode === 0) {
    console.log(`Signed macOS bundle with "${identity}": ${bundleAppPath}`)
  }
}

const mode = process.argv[2] ?? "dev"
const extra = process.argv.slice(3)

if (mode === "check") {
  run(["cargo", "fmt", "--manifest-path", manifestPath, "--check"])
  run(["cargo", "clippy", "--manifest-path", manifestPath, "--lib", "--tests", "--", "-D", "warnings"])
  run(["cargo", "test", "--manifest-path", manifestPath, "--lib", "--no-fail-fast"])
  process.exit(0)
}

if (mode === "dev") {
  run(["bunx", "tauri", "dev", ...extra])
  process.exit(0)
}

if (mode === "build:fast") {
  const rebuildWeb = extra.includes("--web")
  const filtered = extra.filter((arg) => arg !== "--web")
  stageFastDist(rebuildWeb)
  const config = JSON.stringify({
    build: { beforeBuildCommand: "", frontendDist: tauriFrontendDist },
  })
  const bundleMacosBin = path.join(
    fastTargetDir,
    "debug",
    "bundle",
    "macos",
    "Pigu.app",
    "Contents",
    "MacOS",
    "Pigu",
  )

  // Bypass tauri-cli's slow `npm list` monorepo scan during incremental local rebuilds when
  // the .app bundle skeleton already exists; call `cargo build` directly on internal SSD.
  if (process.platform === "darwin" && existsSync(bundleMacosBin) && filtered.length === 0) {
    const proc = Bun.spawnSync(
      ["cargo", "build", "--manifest-path", manifestPath, "--features", "tauri/custom-protocol"],
      {
        cwd: packageRoot,
        env: { ...env, TAURI_CONFIG: config },
        stdin: "inherit",
        stdout: "inherit",
        stderr: "inherit",
      },
    )
    if (proc.exitCode !== 0) process.exit(proc.exitCode)
    copyFileSync(path.join(fastTargetDir, "debug", "Pigu"), bundleMacosBin)
    const bundleInfoPlist = path.join(fastTargetDir, "debug", "bundle", "macos", "Pigu.app", "Contents", "Info.plist")
    if (existsSync(bundleInfoPlist)) {
      const micDesc = "Pigu uses the microphone for voice input and speech-to-text in chat."
      const hasKey = Bun.spawnSync(["/usr/libexec/PlistBuddy", "-c", "Print :NSMicrophoneUsageDescription", bundleInfoPlist])
      const cmd =
        hasKey.exitCode === 0
          ? `Set :NSMicrophoneUsageDescription "${micDesc}"`
          : `Add :NSMicrophoneUsageDescription string "${micDesc}"`
      Bun.spawnSync(["/usr/libexec/PlistBuddy", "-c", cmd, bundleInfoPlist])
    }
    const bundleAppPath = path.join(fastTargetDir, "debug", "bundle", "macos", "Pigu.app")
    signMacosAppBundle(bundleAppPath)
    console.log(`Updated fast bundle: ${bundleMacosBin}`)
    process.exit(0)
  }

  if (process.platform === "win32" && filtered.length === 0) {
    const proc = Bun.spawnSync(
      ["cargo", "build", "--manifest-path", manifestPath, "--features", "tauri/custom-protocol"],
      {
        cwd: packageRoot,
        env: { ...env, TAURI_CONFIG: config },
        stdin: "inherit",
        stdout: "inherit",
        stderr: "inherit",
      },
    )
    if (proc.exitCode !== 0) process.exit(proc.exitCode)
    console.log(`Updated fast Windows binary: ${path.join(fastTargetDir, "debug", "Pigu.exe")}`)
    process.exit(0)
  }

  const defaultBundles = process.platform === "darwin" ? ["--bundles", "app"] : ["--no-bundle"]
  run(["bunx", "tauri", "build", "--debug", ...defaultBundles, "--config", config, ...filtered])
  if (process.platform === "darwin") {
    signMacosAppBundle(path.join(fastTargetDir, "debug", "bundle", "macos", "Pigu.app"))
  }
  process.exit(0)
}

if (mode === "pack:macos") {
  stageFastDist(true)
  const targetIdx = extra.indexOf("--target")
  const rustTarget = targetIdx >= 0 ? extra[targetIdx + 1] : undefined
  const targetArgs = rustTarget ? ["--target", rustTarget] : []
  const archLabel =
    rustTarget?.startsWith("x86_64") ? "x64" : rustTarget?.startsWith("aarch64") ? "arm64" : process.arch === "x64" ? "x64" : "arm64"
  const repoRoot = path.resolve(packageRoot, "..", "..")
  const config = JSON.stringify({
    build: { beforeBuildCommand: "", frontendDist: tauriFrontendDist },
  })

  // 1. Build pure-Rust Tauri v2 Pigu.app (with embedded pigu-server)
  run(["bunx", "tauri", "build", "--bundles", "app", "--config", config, "--features", "release-compress", ...targetArgs])

  // 2. Build pure-Rust standalone `pigu` CLI binary
  run(["cargo", "build", "--manifest-path", path.join(repoRoot, "Cargo.toml"), "--release", "-p", "pigu-cli", ...targetArgs], repoRoot)

  const targetSubdir = rustTarget ? path.join(fastTargetDir, rustTarget, "release") : path.join(fastTargetDir, "release")
  const builtApp = path.join(targetSubdir, "bundle", "macos", "Pigu.app")
  const builtCli = path.join(targetSubdir, "pigu")
  if (!existsSync(builtApp)) {
    console.error(`Expected release macOS bundle not found: ${builtApp}`)
    process.exit(1)
  }

  const stageDir = path.join(repoRoot, "dist", "desktop-tauri", `darwin-${archLabel}`)
  const stagedApp = path.join(stageDir, "Pigu.app")
  const resourcesDir = path.join(stagedApp, "Contents", "Resources")
  const binDir = path.join(stageDir, "bin")
  rmSync(stageDir, { recursive: true, force: true })
  mkdirSync(binDir, { recursive: true })
  run(["cp", "-R", builtApp, stagedApp], repoRoot)
  mkdirSync(resourcesDir, { recursive: true })

  // Inject microphone permission prompt into release Info.plist
  const plistPath = path.join(stagedApp, "Contents", "Info.plist")
  if (existsSync(plistPath)) {
    const micDesc = "Pigu uses the microphone for voice input and speech-to-text in chat."
    const hasKey = Bun.spawnSync(["/usr/libexec/PlistBuddy", "-c", "Print :NSMicrophoneUsageDescription", plistPath])
    const cmd = hasKey.exitCode === 0 ? `Set :NSMicrophoneUsageDescription "${micDesc}"` : `Add :NSMicrophoneUsageDescription string "${micDesc}"`
    Bun.spawnSync(["/usr/libexec/PlistBuddy", "-c", cmd, plistPath])
  }

  if (existsSync(builtCli)) {
    copyFileSync(builtCli, path.join(resourcesDir, "pigu"))
    run(["chmod", "755", path.join(resourcesDir, "pigu")], repoRoot)
    // Legacy v1.1.0 macOS in-place self-updater checks Contents/Resources/opencode-cli.
    run(["ln", "-sf", "pigu", path.join(resourcesDir, "opencode-cli")], repoRoot)
    run(["ln", "-sf", "../Pigu.app/Contents/Resources/pigu", path.join(binDir, "pigu")], repoRoot)
    run(["ln", "-sf", "pigu", path.join(binDir, "opencode")], repoRoot)
    verifyDistinctBinaries(path.join(stagedApp, "Contents", "MacOS", "Pigu"), path.join(resourcesDir, "pigu"))
  }

  console.log(`Staged pure-Rust macOS bundle: ${stageDir}`)
  process.exit(0)
}

if (mode === "pack:windows") {
  stageFastDist(true)
  const repoRoot = path.resolve(packageRoot, "..", "..")
  const config = JSON.stringify({
    build: { beforeBuildCommand: "", frontendDist: tauriFrontendDist },
  })
  const buildProc = Bun.spawnSync(
    ["cargo", "build", "--manifest-path", manifestPath, "--release", "--features", "release-compress,tauri/custom-protocol"],
    {
      cwd: packageRoot,
      env: { ...env, TAURI_CONFIG: config },
      stdin: "inherit",
      stdout: "inherit",
      stderr: "inherit",
    },
  )
  if (buildProc.exitCode !== 0) process.exit(buildProc.exitCode)

  const stageDir = path.join(repoRoot, "dist", "desktop-tauri", "windows-x64")
  const resourcesDir = path.join(stageDir, "resources")
  const binDir = path.join(stageDir, "bin")
  rmSync(stageDir, { recursive: true, force: true })
  mkdirSync(resourcesDir, { recursive: true })
  mkdirSync(binDir, { recursive: true })

  // Stage desktop `Pigu.exe` BEFORE building `pigu-cli`: Windows NTFS is case-insensitive, so
  // compiling `pigu.exe` into the same `CARGO_TARGET_DIR/release/` directory overwrites `Pigu.exe`.
  const releaseExe = existsSync(path.join(fastTargetDir, "release", "Pigu.exe"))
    ? path.join(fastTargetDir, "release", "Pigu.exe")
    : path.join(fastTargetDir, "release", "pigu-desktop-tauri.exe")

  if (!existsSync(releaseExe)) {
    console.error(`Expected release executable not found: ${releaseExe}`)
    process.exit(1)
  }

  const stagedDesktopExe = path.join(stageDir, "Pigu.exe")
  copyFileSync(releaseExe, stagedDesktopExe)

  // Build pure-Rust standalone `pigu.exe` CLI (replaces legacy 186 MB Bun opencode-cli.exe)
  run(["cargo", "build", "--manifest-path", path.join(repoRoot, "Cargo.toml"), "--release", "-p", "pigu-cli"], repoRoot)

  const rustCliExe = process.env.PIGU_CLI_BIN || path.join(fastTargetDir, "release", "pigu.exe")
  const stagedCliExe = path.join(resourcesDir, "pigu.exe")

  if (existsSync(rustCliExe)) {
    copyFileSync(rustCliExe, stagedCliExe)
    verifyDistinctBinaries(stagedDesktopExe, stagedCliExe)
  } else {
    console.error(`Expected pure-Rust CLI executable not found: ${rustCliExe}`)
    process.exit(1)
  }

  const cmdShim = '@echo off\r\n"%~dp0..\\resources\\pigu.exe" %*\r\nexit /b %ERRORLEVEL%\r\n'
  const shShim = '#!/bin/sh\nbasedir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)\nexec "$basedir/../resources/pigu.exe" "$@"\n'
  writeFileSync(path.join(binDir, "pigu.cmd"), cmdShim, "utf8")
  writeFileSync(path.join(binDir, "opencode.cmd"), cmdShim, "utf8")
  writeFileSync(path.join(binDir, "pigu"), shShim, "utf8")
  writeFileSync(path.join(binDir, "opencode"), shShim, "utf8")

  console.log(`Staged pure-Rust Windows portable directory: ${stageDir}`)
  process.exit(0)
}

if (mode === "build:release") {
  stageFastDist(true)
  const config = JSON.stringify({
    build: { beforeBuildCommand: "", frontendDist: tauriFrontendDist },
  })
  run(["bunx", "tauri", "build", "--config", config, "--features", "release-compress", ...extra])
  process.exit(0)
}

console.error(`Unknown mode: ${mode}. Use dev | check | build:fast | build:release | pack:macos | pack:windows`)
process.exit(1)
