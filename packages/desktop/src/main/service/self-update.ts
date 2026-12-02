import { execFile, spawn } from "node:child_process"
import { createWriteStream } from "node:fs"
import http from "node:http"
import { chmod, copyFile, mkdir, mkdtemp, readdir, rename, rm, stat, unlink, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { promisify } from "node:util"
import { app, BrowserWindow, shell } from "electron"
import { VERSION } from "../constants"
import { emitIpcEvent } from "../ipc-events"
import type { SelfUpdateState } from "../../shared/ipc-contract"
import { SelfUpdateChanged } from "../../shared/ipc-rpc/events"
import {
  parseMacScutilProxy,
  parseTotalBytes,
  parseWindowsRegProxy,
  probeGitHubRelease,
  resolveMacAppBundlePath,
  resolveReleaseAssetName,
  resolveWindowsInstallDir,
} from "./self-update-probe"

const execFileAsync = promisify(execFile)

const REPO_BASE = "https://github.com/AntarcticLu/pigu"

const MICROSOFT_STORE_URL = "ms-windows-store://pdp/?ProductId=9P8R26Z8HTK4"

const MIN_ARCHIVE_BYTES = 5 * 1024 * 1024

const setGlobalProxy = (http as { setGlobalProxyFromEnv?: (env?: Record<string, string>) => void })
  .setGlobalProxyFromEnv

function currentCleanVersion() {
  return VERSION.replace(/^v/i, "")
}

function isMicrosoftStoreBuild() {
  return Boolean(process.windowsStore)
}

let currentState: SelfUpdateState = {
  status: isMicrosoftStoreBuild() ? "microsoft-store" : "idle",
  currentVersion: currentCleanVersion(),
}

let activeRawTag: string | undefined

function updateState(next: SelfUpdateState): SelfUpdateState {
  currentState = next
  const event = new SelfUpdateChanged({ state: next })
  BrowserWindow.getAllWindows().forEach((win) => {
    if (!win.isDestroyed() && !win.webContents.isDestroyed()) {
      emitIpcEvent(win.webContents, event)
    }
  })

  return next
}

async function detectSystemHttpProxy(): Promise<string | undefined> {
  const fromEnv =
    process.env.HTTPS_PROXY ||
    process.env.https_proxy ||
    process.env.HTTP_PROXY ||
    process.env.http_proxy ||
    undefined

  if (fromEnv && /^https?:\/\//i.test(fromEnv.trim())) {
    return fromEnv.trim()
  }

  if (process.platform === "darwin") {
    const out = await execFileAsync("/usr/sbin/scutil", ["--proxy"], { timeout: 2_000 })
      .then((res) => res.stdout)
      .catch(() => "")

    return parseMacScutilProxy(out)
  }

  if (process.platform === "win32") {
    const out = await execFileAsync(
      "reg.exe",
      ["query", "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings"],
      { windowsHide: true, timeout: 2_000 },
    )
      .then((res) => res.stdout)
      .catch(() => "")

    return parseWindowsRegProxy(out)
  }

  return undefined
}

function applyNodeFetchProxy(proxyUrl: string | undefined) {
  if (!setGlobalProxy) return

  if (!proxyUrl) {
    setGlobalProxy({})

    return
  }

  setGlobalProxy({
    HTTP_PROXY: proxyUrl,
    HTTPS_PROXY: proxyUrl,
    NO_PROXY: "127.0.0.1,localhost,::1",
  })
}

export function getSelfUpdateState(): SelfUpdateState {
  if (isMicrosoftStoreBuild()) {
    return { status: "microsoft-store", currentVersion: currentCleanVersion() }
  }

  return currentState
}

export async function checkSelfUpdate(): Promise<SelfUpdateState> {
  if (isMicrosoftStoreBuild()) {
    return updateState({ status: "microsoft-store", currentVersion: currentCleanVersion() })
  }

  if (currentState.status === "downloading" || currentState.status === "installing") {
    return currentState
  }

  const version = currentCleanVersion()
  const assetName = resolveReleaseAssetName(process.platform, process.arch)
  updateState({
    status: "checking",
    currentVersion: version,
    assetName,
  })

  const proxyUrl = await detectSystemHttpProxy()
  applyNodeFetchProxy(proxyUrl)

  const first = await probeGitHubRelease({
    repoBase: REPO_BASE,
    currentVersion: version,
    assetName,
    fetchImpl: (url, init) => fetch(url, init),
  })

  // If a stale system proxy failed, retry once directly (e.g. TUN mode or direct network) before reporting offline.
  const probed = await (async () => {
    if (first.state.status !== "offline" || !proxyUrl) return first
    applyNodeFetchProxy(undefined)

    return probeGitHubRelease({
      repoBase: REPO_BASE,
      currentVersion: version,
      assetName,
      fetchImpl: (url, init) => fetch(url, init),
    })
  })()

  activeRawTag = probed.rawTag

  return updateState(probed.state)
}

export async function installSelfUpdate(onLinuxRelaunch?: () => void): Promise<SelfUpdateState> {
  if (isMicrosoftStoreBuild()) {
    await shell.openExternal(MICROSOFT_STORE_URL).catch(() => undefined)

    return updateState({ status: "microsoft-store", currentVersion: currentCleanVersion() })
  }

  if (currentState.status === "downloading" || currentState.status === "installing") {
    return currentState
  }

  if (currentState.status !== "available" || !currentState.latestVersion || !currentState.assetName) {
    const checked = await checkSelfUpdate()

    if (checked.status !== "available" || !checked.latestVersion || !checked.assetName) {
      return checked
    }
  }

  if (!app.isPackaged) {
    return updateState({
      ...currentState,
      status: "error",
      message: "开发模式不支持原地替换安装包，请在正式打包版中使用",
    })
  }

  const latestVersion = currentState.latestVersion!
  const assetName = currentState.assetName!
  const rawTag = activeRawTag || `v${latestVersion}`
  const downloadUrl = `${REPO_BASE}/releases/download/${rawTag}/${assetName}`

  return downloadAndStageUpdate({
    downloadUrl,
    latestVersion,
    assetName,
    expectedBytes: currentState.totalBytes,
    onLinuxRelaunch,
  }).catch((cause: unknown) =>
    updateState({
      status: "error",
      currentVersion: currentCleanVersion(),
      latestVersion,
      assetName,
      message: cause instanceof Error && cause.message ? cause.message : "下载或安装更新失败",
    }),
  )
}

async function downloadAndStageUpdate(input: {
  downloadUrl: string
  latestVersion: string
  assetName: string
  expectedBytes?: number
  onLinuxRelaunch?: () => void
}): Promise<SelfUpdateState> {
  const stageDir = await mkdtemp(path.join(tmpdir(), "pigu-self-update-"))
  const archivePath = path.join(stageDir, input.assetName)
  const extractDir = path.join(stageDir, "extracted")

  const cleanupOnFailure = async (err: unknown) => {
    await rm(stageDir, { recursive: true, force: true }).catch(() => undefined)
    throw err
  }

  return downloadArchiveWithProgress({
    downloadUrl: input.downloadUrl,
    archivePath,
    latestVersion: input.latestVersion,
    assetName: input.assetName,
    expectedBytes: input.expectedBytes,
  })
    .then(async (downloadedBytes) => {
      updateState({
        status: "installing",
        currentVersion: currentCleanVersion(),
        latestVersion: input.latestVersion,
        assetName: input.assetName,
        totalBytes: downloadedBytes,
        downloadedBytes,
        percent: 100,
      })

      if (process.platform === "darwin") {
        await stageMacUpdate({ archivePath, extractDir, stageDir })

        return currentState
      }

      if (process.platform === "win32") {
        await stageWindowsUpdate({
          archivePath,
          extractDir,
          stageDir,
          latestVersion: input.latestVersion,
        })

        return currentState
      }

      await stageLinuxUpdate({ archivePath, extractDir, stageDir, onLinuxRelaunch: input.onLinuxRelaunch })

      return currentState
    })
    .catch(cleanupOnFailure)
}

async function fetchWithProxyFallback(url: string, proxyUrl: string | undefined) {
  const first = await fetch(url, { redirect: "follow" }).catch((err) => {
    if (!proxyUrl) throw err

    return undefined
  })

  if (first?.ok) return first

  if (!proxyUrl) {
    throw new Error(`下载更新包失败 (HTTP ${first?.status ?? "network"})`)
  }

  first?.body?.cancel().catch(() => undefined)
  applyNodeFetchProxy(undefined)

  return fetch(url, { redirect: "follow" })
}

async function downloadArchiveWithProgress(input: {
  downloadUrl: string
  archivePath: string
  latestVersion: string
  assetName: string
  expectedBytes?: number
}): Promise<number> {
  updateState({
    status: "downloading",
    currentVersion: currentCleanVersion(),
    latestVersion: input.latestVersion,
    assetName: input.assetName,
    totalBytes: input.expectedBytes,
    downloadedBytes: 0,
    percent: 0,
  })

  const proxyUrl = await detectSystemHttpProxy()
  applyNodeFetchProxy(proxyUrl)
  const res = await fetchWithProxyFallback(input.downloadUrl, proxyUrl)

  if (!res.ok || !res.body) {
    throw new Error(`下载更新包失败 (HTTP ${res.status})`)
  }

  const totalBytes = parseTotalBytes(res) ?? input.expectedBytes
  const fileStream = createWriteStream(input.archivePath)
  const reader = res.body.getReader()
  let downloadedBytes = 0
  let lastEmitAt = 0

  const writeChunk = (chunk: Uint8Array) =>
    new Promise<void>((resolve, reject) => {
      fileStream.write(chunk, (err) => (err ? reject(err) : resolve()))
    })

  const closeStream = () =>
    new Promise<void>((resolve, reject) => {
      fileStream.end((err?: Error | null) => (err ? reject(err) : resolve()))
    })

  while (true) {
    const step = await reader.read()

    if (step.done) break

    if (step.value && step.value.byteLength > 0) {
      await writeChunk(step.value)
      downloadedBytes += step.value.byteLength
      const now = Date.now()

      if (now - lastEmitAt >= 120) {
        lastEmitAt = now
        const percent = totalBytes ? Math.min(99, Math.round((downloadedBytes * 100) / totalBytes)) : undefined
        updateState({
          status: "downloading",
          currentVersion: currentCleanVersion(),
          latestVersion: input.latestVersion,
          assetName: input.assetName,
          totalBytes,
          downloadedBytes,
          percent,
        })
      }
    }
  }

  await closeStream()

  if (downloadedBytes < MIN_ARCHIVE_BYTES) {
    throw new Error("下载的更新包体积异常，已取消安装")
  }

  if (totalBytes && downloadedBytes !== totalBytes) {
    throw new Error("更新包下载不完整，请重试")
  }

  return downloadedBytes
}

async function stageMacUpdate(input: { archivePath: string; extractDir: string; stageDir: string }) {
  await writeFile(path.join(input.stageDir, ".keep"), "")
  await mkdir(input.extractDir, { recursive: true })
  await execFileAsync("tar", ["-xzf", input.archivePath, "-C", input.extractDir], { timeout: 120_000 })

  const entries = await readdir(input.extractDir)
  const appFolder = entries.find((item) => item.endsWith(".app"))

  if (!appFolder) {
    throw new Error("更新包内未找到 macOS 应用包 (.app)")
  }

  const extractedApp = path.join(input.extractDir, appFolder)
  const mainBin = path.join(extractedApp, "Contents", "MacOS", "Pigu")
  const binInfo = await stat(mainBin).catch(() => undefined)

  if (!binInfo?.isFile()) {
    throw new Error("更新包结构校验失败")
  }

  const targetApp = resolveMacAppBundlePath(app.getPath("exe")) ?? "/Applications/Pigu.app"
  const scriptPath = path.join(input.stageDir, "apply-update.sh")
  const script = [
    "#!/bin/sh",
    'APP_PID="$1"',
    'SRC_APP="$2"',
    'DEST_APP="$3"',
    'STAGE_DIR="$4"',
    "i=0",
    'while kill -0 "$APP_PID" 2>/dev/null && [ "$i" -lt 75 ]; do',
    "  sleep 0.2",
    "  i=$((i + 1))",
    "done",
    'CLI_SRC="$SRC_APP/Contents/Resources/opencode-cli"',
    'if [ -f "$CLI_SRC" ]; then',
    '  mkdir -p "$HOME/.opencode/bin" "$HOME/.local/bin" 2>/dev/null || true',
    '  cp -f "$CLI_SRC" "$HOME/.opencode/bin/.opencode.tmp.$$" && chmod 755 "$HOME/.opencode/bin/.opencode.tmp.$$" && mv -f "$HOME/.opencode/bin/.opencode.tmp.$$" "$HOME/.opencode/bin/opencode"',
    '  ln -sf "$HOME/.opencode/bin/opencode" "$HOME/.opencode/bin/pigu" 2>/dev/null || true',
    '  ln -sf "$HOME/.opencode/bin/opencode" "$HOME/.local/bin/pigu" 2>/dev/null || true',
    '  if [ -d "$HOME/.pigu/bin" ]; then',
    '    printf "#!/bin/sh\\nexec \\"%s\\" \\"\\$@\\"\\n" "$HOME/.opencode/bin/opencode" > "$HOME/.pigu/bin/pigu" 2>/dev/null && chmod 755 "$HOME/.pigu/bin/pigu" 2>/dev/null || true',
    "  fi",
    '  "$HOME/.opencode/bin/opencode" service stop >/dev/null 2>&1 || true',
    '  pkill -f "opencode.*serve --service" >/dev/null 2>&1 || true',
    "fi",
    'DEST_PARENT="$(dirname "$DEST_APP")"',
    'if [ ! -w "$DEST_PARENT" ]; then',
    '  mkdir -p "$HOME/Applications" 2>/dev/null || true',
    '  DEST_APP="$HOME/Applications/Pigu.app"',
    "fi",
    'BACKUP_APP="${DEST_APP}.bak.$$"',
    'if [ -d "$DEST_APP" ]; then',
    '  mv "$DEST_APP" "$BACKUP_APP" 2>/dev/null || rm -rf "$DEST_APP"',
    "fi",
    'if mv "$SRC_APP" "$DEST_APP" 2>/dev/null || cp -R "$SRC_APP" "$DEST_APP"; then',
    '  xattr -cr "$DEST_APP" 2>/dev/null || true',
    '  rm -rf "$BACKUP_APP" "$STAGE_DIR" 2>/dev/null || true',
    '  open "$DEST_APP"',
    "else",
    '  if [ -d "$BACKUP_APP" ] && [ ! -d "$DEST_APP" ]; then',
    '    mv "$BACKUP_APP" "$DEST_APP" 2>/dev/null || true',
    "  fi",
    "fi",
    "",
  ].join("\n")

  await writeFile(scriptPath, script, { mode: 0o755 })
  await chmod(scriptPath, 0o755)

  const child = spawn("/bin/sh", [scriptPath, String(process.pid), extractedApp, targetApp, input.stageDir], {
    detached: true,
    stdio: "ignore",
  })
  child.unref()
  setTimeout(() => app.quit(), 150)
}

async function extractWindowsArchive(archivePath: string, extractDir: string) {
  await mkdir(extractDir, { recursive: true })
  const systemRoot = process.env.SystemRoot || "C:\\Windows"
  const tarExe = path.join(systemRoot, "System32", "tar.exe")
  const extractedWithTar = await execFileAsync(tarExe, ["-xf", archivePath, "-C", extractDir], {
    windowsHide: true,
    timeout: 120_000,
  })
    .then(() => true)
    .catch(() => false)

  if (extractedWithTar) return

  await execFileAsync(
    "powershell.exe",
    [
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "$ProgressPreference = 'SilentlyContinue'; Expand-Archive -LiteralPath $env:PIGU_ZIP -DestinationPath $env:PIGU_DEST -Force",
    ],
    {
      env: { ...process.env, PIGU_ZIP: archivePath, PIGU_DEST: extractDir },
      windowsHide: true,
      timeout: 240_000,
    },
  )
}

async function canWriteWindowsTarget(targetDir: string): Promise<boolean> {
  const probeFile = path.join(targetDir, `.pigu-write-probe-${process.pid}`)

  return mkdir(targetDir, { recursive: true })
    .then(() => writeFile(probeFile, "ok", "utf8"))
    .then(() => unlink(probeFile))
    .then(() => true)
    .catch(() => false)
}

async function stageWindowsUpdate(input: {
  archivePath: string
  extractDir: string
  stageDir: string
  latestVersion: string
}) {
  await extractWindowsArchive(input.archivePath, input.extractDir)

  const rootExe = path.join(input.extractDir, "Pigu.exe")
  const hasRootExe = await stat(rootExe)
    .then((s) => s.isFile())
    .catch(() => false)
  const sourceDir = await (async () => {
    if (hasRootExe) return input.extractDir
    const entries = await readdir(input.extractDir, { withFileTypes: true })
    const sub = entries.find((entry) => entry.isDirectory())

    if (!sub) throw new Error("更新包内未找到 Pigu.exe")
    const nestedDir = path.join(input.extractDir, sub.name)
    const nestedExe = await stat(path.join(nestedDir, "Pigu.exe"))
      .then((s) => s.isFile())
      .catch(() => false)

    if (!nestedExe) throw new Error("更新包内未找到 Pigu.exe")

    return nestedDir
  })()

  const installTarget = resolveWindowsInstallDir(app.getPath("exe"), tmpdir(), process.env.LOCALAPPDATA)
  const targetDir = installTarget.targetDir
  const needsElevation = !(await canWriteWindowsTarget(targetDir))
  const configPath = path.join(input.stageDir, "update-config.json")
  const scriptPath = path.join(input.stageDir, "apply-update.ps1")

  await writeFile(
    configPath,
    JSON.stringify(
      {
        appPid: process.pid,
        sourceDir,
        targetDir,
        stageDir: input.stageDir,
        userDataCliDir: path.join(app.getPath("userData"), "cli"),
        userHome: app.getPath("home"),
        expectedVersion: input.latestVersion.replace(/^v/i, ""),
        elevated: needsElevation,
        createDesktopShortcut: installTarget.relocatedFromTemp,
        failureTitle: "Pigu 更新失败",
        failureMessage: "无法覆盖写入应用目录，请完全退出 Pigu 并检查目录权限或杀毒软件拦截后手动解压更新：",
      },
      null,
      2,
    ),
    "utf8",
  )

  const script = [
    "param([string]$ConfigPath)",
    "$ErrorActionPreference = 'SilentlyContinue'",
    "$ProgressPreference = 'SilentlyContinue'",
    "",
    "if (-not $ConfigPath -or -not [System.IO.File]::Exists($ConfigPath)) { exit 1 }",
    "$cfg = [System.IO.File]::ReadAllText($ConfigPath, [System.Text.Encoding]::UTF8) | ConvertFrom-Json",
    "$srcDir = [string]$cfg.sourceDir",
    "$targetDir = [string]$cfg.targetDir",
    "$stageDir = [string]$cfg.stageDir",
    "$cliCacheDir = [string]$cfg.userDataCliDir",
    "$userHome = [string]$cfg.userHome",
    "$expectedVer = [string]$cfg.expectedVersion",
    "$appPid = [int]$cfg.appPid",
    "",
    "if ($appPid -gt 0) {",
    "  Wait-Process -Id $appPid -Timeout 20 -ErrorAction SilentlyContinue",
    "}",
    "",
    "$cliCandidates = @(",
    "  (Join-Path $targetDir 'resources\\opencode-cli.exe'),",
    "  (Join-Path $userHome '.opencode\\bin\\opencode.exe'),",
    "  (Join-Path $srcDir 'resources\\opencode-cli.exe')",
    ")",
    "foreach ($cli in $cliCandidates) {",
    "  if ([System.IO.File]::Exists($cli)) {",
    "    & $cli service stop *> $null",
    "    break",
    "  }",
    "}",
    "",
    "$normTarget = $targetDir.TrimEnd('\\') + '\\'",
    "$normCliCache = if ($cliCacheDir) { $cliCacheDir.TrimEnd('\\') + '\\' } else { '' }",
    "",
    "function Get-LockingProcesses {",
    "  Get-Process -ErrorAction SilentlyContinue | Where-Object {",
    "    if ($_.Id -eq $PID) { return $false }",
    "    $p = $_.Path",
    "    if (-not $p) { return $false }",
    "    $inTarget = $p.StartsWith($normTarget, [System.StringComparison]::OrdinalIgnoreCase)",
    "    $inCache = $normCliCache -and $p.StartsWith($normCliCache, [System.StringComparison]::OrdinalIgnoreCase)",
    "    return ($inTarget -or $inCache)",
    "  }",
    "}",
    "",
    "for ($w = 0; $w -lt 12; $w++) {",
    "  if (@(Get-LockingProcesses).Count -eq 0) { break }",
    "  Start-Sleep -Milliseconds 250",
    "}",
    "foreach ($proc in @(Get-LockingProcesses)) {",
    "  Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue",
    "}",
    "for ($w = 0; $w -lt 20; $w++) {",
    "  if (@(Get-LockingProcesses).Count -eq 0) { break }",
    "  Start-Sleep -Milliseconds 250",
    "}",
    "",
    "[System.IO.Directory]::CreateDirectory($targetDir) | Out-Null",
    "Get-ChildItem -LiteralPath $targetDir -Recurse -Filter '*.pigu-old.*' -Force -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue",
    "",
    "$robocopy = Join-Path $env:SystemRoot 'System32\\robocopy.exe'",
    "if ([System.IO.File]::Exists($robocopy)) {",
    "  & $robocopy $srcDir $targetDir /E /IS /IT /IM /R:6 /W:1 /NP /NFL /NDL /NJH /NJS *> $null",
    "}",
    "",
    "function Test-UpdateApplied {",
    "  $dstExe = Join-Path $targetDir 'Pigu.exe'",
    "  if (-not [System.IO.File]::Exists($dstExe)) { return $false }",
    "  $srcAsar = Join-Path $srcDir 'resources\\app.asar'",
    "  $dstAsar = Join-Path $targetDir 'resources\\app.asar'",
    "  if ([System.IO.File]::Exists($srcAsar)) {",
    "    if (-not [System.IO.File]::Exists($dstAsar)) { return $false }",
    "    $srcHash = (Get-FileHash -LiteralPath $srcAsar -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash",
    "    $dstHash = (Get-FileHash -LiteralPath $dstAsar -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash",
    "    if ($srcHash -and $dstHash -and ($srcHash -ne $dstHash)) { return $false }",
    "  }",
    "  $srcVerFile = Join-Path $srcDir 'resources\\opencode-cli.version'",
    "  $dstVerFile = Join-Path $targetDir 'resources\\opencode-cli.version'",
    "  if ($expectedVer -and [System.IO.File]::Exists($srcVerFile)) {",
    "    if (-not [System.IO.File]::Exists($dstVerFile)) { return $false }",
    "    $actualVer = [System.IO.File]::ReadAllText($dstVerFile, [System.Text.Encoding]::UTF8).Trim()",
    "    if ($actualVer -ne $expectedVer) { return $false }",
    "  }",
    "  return $true",
    "}",
    "",
    "function Copy-FileResilient([string]$srcFile, [string]$dstFile, [long]$stamp) {",
    "  $parent = [System.IO.Path]::GetDirectoryName($dstFile)",
    "  if ($parent -and -not [System.IO.Directory]::Exists($parent)) {",
    "    [System.IO.Directory]::CreateDirectory($parent) | Out-Null",
    "  }",
    "  for ($attempt = 0; $attempt -lt 6; $attempt++) {",
    "    try {",
    "      if ([System.IO.File]::Exists($dstFile)) {",
    "        [System.IO.File]::SetAttributes($dstFile, [System.IO.FileAttributes]::Normal)",
    "      }",
    "      [System.IO.File]::Copy($srcFile, $dstFile, $true)",
    "      return $true",
    "    } catch {",
    "      if ([System.IO.File]::Exists($dstFile)) {",
    "        $oldFile = \"$dstFile.pigu-old.$stamp.$attempt\"",
    "        try { [System.IO.File]::Move($dstFile, $oldFile) } catch {}",
    "      }",
    "      Start-Sleep -Milliseconds 400",
    "    }",
    "  }",
    "  return $false",
    "}",
    "",
    "$ts = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()",
    "if (-not (Test-UpdateApplied)) {",
    "  $srcRoot = $srcDir.TrimEnd('\\')",
    "  foreach ($item in (Get-ChildItem -LiteralPath $srcRoot -Recurse -File -Force -ErrorAction SilentlyContinue)) {",
    "    $rel = $item.FullName.Substring($srcRoot.Length).TrimStart('\\')",
    "    $dst = Join-Path $targetDir $rel",
    "    Copy-FileResilient $item.FullName $dst $ts | Out-Null",
    "  }",
    "}",
    "",
    "$bundledCli = Join-Path $targetDir 'resources\\opencode-cli.exe'",
    "if ([System.IO.File]::Exists($bundledCli) -and $userHome) {",
    "  $binDir = Join-Path $userHome '.opencode\\bin'",
    "  [System.IO.Directory]::CreateDirectory($binDir) | Out-Null",
    "  Copy-FileResilient $bundledCli (Join-Path $binDir 'opencode.exe') $ts | Out-Null",
    "  Copy-FileResilient $bundledCli (Join-Path $binDir 'pigu.exe') $ts | Out-Null",
    "  $piguLibexec = Join-Path $userHome '.pigu\\libexec\\pigu-bin.exe'",
    "  if ([System.IO.File]::Exists($piguLibexec)) {",
    "    Copy-FileResilient $bundledCli $piguLibexec $ts | Out-Null",
    "  }",
    "}",
    "",
    "Get-ChildItem -LiteralPath $targetDir -Recurse -Filter '*.pigu-old.*' -Force -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue",
    "",
    "if (Test-UpdateApplied) {",
    "  $finalExe = Join-Path $targetDir 'Pigu.exe'",
    "  if ($cfg.createDesktopShortcut) {",
    "    try {",
    "      $desktopDir = [Environment]::GetFolderPath('Desktop')",
    "      if ($desktopDir) {",
    "        $wsh = New-Object -ComObject WScript.Shell",
    "        $lnk = $wsh.CreateShortcut((Join-Path $desktopDir 'Pigu.lnk'))",
    "        $lnk.TargetPath = $finalExe",
    "        $lnk.WorkingDirectory = $targetDir",
    "        $lnk.Save()",
    "      }",
    "    } catch {}",
    "  }",
    "  if ($cfg.elevated) {",
    "    Start-Process -FilePath 'explorer.exe' -ArgumentList @($finalExe)",
    "  } else {",
    "    Start-Process -FilePath $finalExe -WorkingDirectory $targetDir",
    "  }",
    "  Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue",
    "} else {",
    "  try {",
    "    Add-Type -AssemblyName System.Windows.Forms",
    "    [void][System.Windows.Forms.MessageBox]::Show(([string]$cfg.failureMessage + \"`r`n\" + $targetDir), [string]$cfg.failureTitle, [System.Windows.Forms.MessageBoxButtons]::OK, [System.Windows.Forms.MessageBoxIcon]::Warning)",
    "  } catch {}",
    "}",
    "",
  ].join("\r\n")

  await writeFile(scriptPath, `\uFEFF${script}`, "utf8")

  const escapedScript = scriptPath.replaceAll("'", "''")
  const escapedConfig = configPath.replaceAll("'", "''")
  const psArgs = needsElevation
    ? [
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        `Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -ArgumentList @('-NoProfile','-NonInteractive','-WindowStyle','Hidden','-ExecutionPolicy','Bypass','-File','${escapedScript}','${escapedConfig}')`,
      ]
    : [
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        scriptPath,
        configPath,
      ]

  const child = spawn("powershell.exe", psArgs, {
    detached: true,
    stdio: "ignore",
    windowsHide: true,
  })
  child.unref()
  setTimeout(() => app.quit(), 150)
}

async function stageLinuxUpdate(input: {
  archivePath: string
  extractDir: string
  stageDir: string
  onLinuxRelaunch?: () => void
}) {
  await mkdir(input.extractDir, { recursive: true })
  await execFileAsync("tar", ["-xzf", input.archivePath, "-C", input.extractDir], { timeout: 120_000 })
  const candidates = [
    path.join(input.extractDir, "opencode"),
    path.join(input.extractDir, "pigu"),
    path.join(input.extractDir, "bin", "opencode"),
  ]
  const found = await findFirstFile(candidates)

  if (!found) throw new Error("更新包内未找到可执行文件")
  const homeDir = app.getPath("home")
  const installDir = path.join(homeDir, ".opencode", "bin")
  const targetBin = path.join(installDir, "opencode")
  const tempBin = path.join(installDir, `.opencode.tmp.${process.pid}`)

  await mkdir(installDir, { recursive: true })
  await copyFile(found, tempBin)
  await chmod(tempBin, 0o755)
  await rename(tempBin, targetBin)
  await execFileAsync("ln", ["-sf", targetBin, path.join(installDir, "pigu")]).catch(() => undefined)
  const localBinDir = path.join(homeDir, ".local", "bin")
  await mkdir(localBinDir, { recursive: true }).catch(() => undefined)
  await execFileAsync("ln", ["-sf", targetBin, path.join(localBinDir, "pigu")]).catch(() => undefined)
  await execFileAsync(targetBin, ["service", "stop"], { timeout: 5_000 }).catch(() => undefined)
  await rm(input.stageDir, { recursive: true, force: true }).catch(() => undefined)
  input.onLinuxRelaunch?.()
}

async function findFirstFile(paths: string[]): Promise<string | undefined> {
  for (const item of paths) {
    const ok = await stat(item)
      .then((s) => s.isFile())
      .catch(() => false)

    if (ok) return item
  }

  return undefined
}
