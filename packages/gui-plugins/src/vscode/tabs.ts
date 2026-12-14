import { sameLocalDirectory } from "./auto-follow"

export const MAIN_TAB_ID = "main"

const DEVICE_TAB_PREFIX = "device:"

export interface VsCodeDeviceTabSpec {
  readonly serverKey: string
  readonly directory: string
}

export function isSupportedVsCodeServer(server: { readonly local: boolean; readonly id: string }): boolean {
  return server.local || server.id.startsWith("ssh:")
}

export function serverKeyOf(server: { readonly local: boolean; readonly id: string }): string {
  return server.local ? "local" : server.id
}

export function normalizeRemotePosixDir(dir: string): string {
  const trimmed = dir.trim().replaceAll("\\", "/")

  if (!trimmed) return ""

  if (trimmed === "/" || trimmed === "~") return trimmed

  return trimmed.replace(/\/+$/, "")
}

export function sameWorkspaceTarget(
  a: { readonly serverKey: string; readonly directory: string },
  b: { readonly serverKey: string; readonly directory: string },
): boolean {
  if (a.serverKey !== b.serverKey) return false

  if (a.serverKey === "local") {
    return sameLocalDirectory(a.directory, b.directory)
  }

  return normalizeRemotePosixDir(a.directory) === normalizeRemotePosixDir(b.directory)
}

export function encodeDeviceTabId(spec: VsCodeDeviceTabSpec): string {
  return `${DEVICE_TAB_PREFIX}${encodeURIComponent(spec.serverKey)}:${encodeURIComponent(spec.directory)}`
}

export function parseDeviceTabId(tabId: string): VsCodeDeviceTabSpec | undefined {
  if (!tabId.startsWith(DEVICE_TAB_PREFIX)) return undefined

  const rest = tabId.slice(DEVICE_TAB_PREFIX.length)
  const sep = rest.indexOf(":")

  if (sep <= 0) return undefined

  const rawServer = rest.slice(0, sep)
  const rawDir = rest.slice(sep + 1)

  if (!rawServer || !rawDir) return undefined

  try {
    const serverKey = decodeURIComponent(rawServer)
    const directory = decodeURIComponent(rawDir)

    if (!serverKey || !directory) return undefined

    return { serverKey, directory }
  } catch {
    return undefined
  }
}

export function isVsCodeTabId(tabId: string): boolean {
  return tabId === MAIN_TAB_ID || parseDeviceTabId(tabId) !== undefined
}

export function compactDirectoryTail(directory: string): string {
  const trimmed = directory.trim().replaceAll("\\", "/")

  if (!trimmed || trimmed === "/" || trimmed === "~") return trimmed

  const clean = trimmed.replace(/\/+$/, "")

  if (!clean) return "/"

  const idx = clean.lastIndexOf("/")

  return idx >= 0 ? clean.slice(idx + 1) : clean
}
