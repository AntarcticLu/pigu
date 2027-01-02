import { execFile } from "node:child_process"
import { createHash } from "node:crypto"
import { access, chmod, mkdir, readFile, rename, rm, writeFile } from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { promisify } from "node:util"

import type { EnsureBinaryOptions, PromptFileAttachment } from "./types.js"

const execFileAsync = promisify(execFile)

const DEFAULT_RELEASE_BASE_URL = "https://github.com/AntarcticLu/pigu/releases"

function binaryFileName(): string {
  return process.platform === "win32" ? "pigu.exe" : "pigu"
}

function resolvePlatformAsset(): { readonly assetName: string; readonly archiveType: "tar.gz" | "zip" } {
  const arch = process.arch === "arm64" ? "arm64" : process.arch === "x64" ? "x64" : null
  if (!arch) {
    throw new Error(`Unsupported CPU architecture for Pigu CLI auto-download: ${process.arch}`)
  }
  if (process.platform === "darwin") {
    return { assetName: `pigu-cli-darwin-${arch}.tar.gz`, archiveType: "tar.gz" }
  }
  if (process.platform === "linux") {
    return { assetName: `pigu-cli-linux-${arch}.tar.gz`, archiveType: "tar.gz" }
  }
  if (process.platform === "win32" && arch === "x64") {
    return { assetName: "pigu-cli-windows-x64.zip", archiveType: "zip" }
  }
  throw new Error(
    `Unsupported platform/arch for Pigu CLI auto-download: ${process.platform}/${process.arch}`,
  )
}

async function isExecutableFile(filePath: string): Promise<boolean> {
  try {
    await access(filePath)
    return true
  } catch {
    return false
  }
}

async function findOnPath(exeName: string): Promise<string | null> {
  const pathEnv = process.env.PATH ?? ""
  const sep = process.platform === "win32" ? ";" : ":"
  for (const dir of pathEnv.split(sep)) {
    const trimmed = dir.trim()
    if (!trimmed) continue
    const candidate = path.join(trimmed, exeName)
    if (await isExecutableFile(candidate)) return candidate
  }
  return null
}

function defaultCacheDir(): string {
  return path.join(os.homedir(), ".pigu", "cache", "bin")
}

function buildDownloadUrl(assetName: string, options: EnsureBinaryOptions): string {
  const customBase = options.downloadBaseUrl?.trim().replace(/\/+$/, "")
  if (customBase) return `${customBase}/${assetName}`
  const ver = options.version?.trim()
  if (ver && ver !== "latest") {
    const tag = ver.startsWith("v") ? ver : `v${ver}`
    return `${DEFAULT_RELEASE_BASE_URL}/download/${encodeURIComponent(tag)}/${assetName}`
  }
  return `${DEFAULT_RELEASE_BASE_URL}/latest/download/${assetName}`
}

async function fetchExpectedSha256(
  assetName: string,
  options: EnsureBinaryOptions,
  fetchFn: typeof globalThis.fetch,
): Promise<string | null> {
  const checksumUrl = buildDownloadUrl("SHA256SUMS.txt", options)
  try {
    const resp = await fetchFn(checksumUrl, { redirect: "follow" })
    if (!resp.ok) return null
    const text = await resp.text()
    for (const line of text.split(/\r?\n/)) {
      const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line.trim())
      if (match && match[2].trim() === assetName) {
        return match[1].toLowerCase()
      }
    }
    return null
  } catch {
    return null
  }
}

/**
 * Downloads the standalone pure-Rust `< 6 MB` `pigu` CLI binary for the current OS/CPU into
 * `~/.pigu/cache/bin/<version>/` (idempotent when already cached) and returns its absolute path.
 */
export async function ensurePiguBinary(options: EnsureBinaryOptions = {}): Promise<string> {
  const fetchFn = options.fetch ?? globalThis.fetch
  const versionKey = options.version?.trim() || "latest"
  const cacheRoot = options.cacheDir?.trim() || defaultCacheDir()
  const targetDir = path.join(cacheRoot, versionKey)
  const exeName = binaryFileName()
  const targetBin = path.join(targetDir, exeName)

  if (await isExecutableFile(targetBin)) return targetBin

  const { assetName, archiveType } = resolvePlatformAsset()
  const url = buildDownloadUrl(assetName, options)

  const resp = await fetchFn(url, { redirect: "follow" })
  if (!resp.ok) {
    throw new Error(`Failed to download Pigu CLI from ${url} (HTTP ${resp.status})`)
  }
  const bytes = Buffer.from(await resp.arrayBuffer())

  if (options.verifySha256 !== false) {
    const expected = await fetchExpectedSha256(assetName, options, fetchFn)
    if (expected) {
      const actual = createHash("sha256").update(bytes).digest("hex")
      if (actual !== expected) {
        throw new Error(
          `SHA-256 mismatch for ${assetName}: expected ${expected}, got ${actual}`,
        )
      }
    }
  }

  await mkdir(targetDir, { recursive: true })
  const stageDir = path.join(targetDir, `.extract-${Date.now()}-${process.pid}`)
  const archivePath = path.join(stageDir, assetName)
  await mkdir(stageDir, { recursive: true })
  try {
    await writeFile(archivePath, bytes)
    if (archiveType === "tar.gz") {
      await execFileAsync("tar", ["-xzf", archivePath, "-C", stageDir])
    }
    if (archiveType === "zip") {
      await execFileAsync("powershell", [
        "-NoProfile",
        "-Command",
        `Expand-Archive -Path '${archivePath.replaceAll("'", "''")}' -DestinationPath '${stageDir.replaceAll("'", "''")}' -Force`,
      ])
    }

    const candidates = [
      path.join(stageDir, "bin", exeName),
      path.join(stageDir, exeName),
    ]
    let extracted: string | null = null
    for (const candidate of candidates) {
      if (await isExecutableFile(candidate)) {
        extracted = candidate
        break
      }
    }
    if (!extracted) {
      throw new Error(`Downloaded archive ${assetName} did not contain ${exeName}`)
    }

    const tmpTarget = `${targetBin}.tmp.${process.pid}`
    await rename(extracted, tmpTarget)
    if (process.platform !== "win32") {
      await chmod(tmpTarget, 0o755)
    }
    await rename(tmpTarget, targetBin)
    return targetBin
  } finally {
    await rm(stageDir, { recursive: true, force: true }).catch(() => undefined)
  }
}

/**
 * Resolves the `pigu` executable path in deterministic order:
 * 1. Explicit `options.bin` or `PIGU_BIN` environment variable
 * 2. Local install locations (`~/.pigu/bin/pigu`, `~/.local/bin/pigu`)
 * 3. Active `PATH`
 * 4. Automatic `< 6 MB` pure-CLI download when `options.autoDownload === true`
 */
export async function resolvePiguBinary(options: EnsureBinaryOptions = {}): Promise<string> {
  const explicit = options.bin?.trim() || process.env.PIGU_BIN?.trim()
  if (explicit) return explicit

  const exeName = binaryFileName()
  const home = os.homedir()
  for (const candidate of [
    path.join(home, ".pigu", "bin", exeName),
    path.join(home, ".local", "bin", exeName),
  ]) {
    if (await isExecutableFile(candidate)) return candidate
  }

  const onPath = await findOnPath(exeName)
  if (onPath) return onPath

  if (options.autoDownload) {
    return ensurePiguBinary(options)
  }
  return exeName
}

const MIME_BY_EXT: Readonly<Record<string, string>> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
  ".svg": "image/svg+xml",
  ".pdf": "application/pdf",
  ".txt": "text/plain",
  ".md": "text/markdown",
  ".json": "application/json",
  ".csv": "text/csv",
}

/**
 * Convenience helper that loads a local image or file as an inline `data:` URI attachment
 * ready to pass into `sessions.prompt` / `sessions.ask` (`files: [...]`).
 */
export async function attachmentFromFile(
  filePath: string,
  mimeOverride?: string,
): Promise<PromptFileAttachment> {
  const bytes = await readFile(filePath)
  const ext = path.extname(filePath).toLowerCase()
  const mime = mimeOverride?.trim() || MIME_BY_EXT[ext] || "application/octet-stream"
  const b64 = bytes.toString("base64")
  return {
    name: path.basename(filePath),
    mime,
    uri: `data:${mime};base64,${b64}`,
  }
}
