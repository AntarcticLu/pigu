export * as RemoteServer from "./remote-server.js"

export interface Target {
  readonly key: string
  readonly name: string
  readonly url: string
  readonly password?: string
}

const targets = new Map<string, Target>()

export function replaceAll(remotes: readonly Target[]): void {
  targets.clear()

  for (const remote of remotes) {
    if (remote.key && remote.url) {
      targets.set(remote.key, remote)
    }
  }
}

export function register(remote: Target): void {
  if (!remote.key || !remote.url) return
  targets.set(remote.key, remote)
}

export function remove(key: string): void {
  targets.delete(key)
}

export function get(key: string): Target | undefined {
  return targets.get(key)
}

export function list(): readonly Target[] {
  return Array.from(targets.values())
}

export function clear(): void {
  targets.clear()
}

export function headers(remote: Target, hasBody: boolean): Record<string, string> {
  const result: Record<string, string> = hasBody ? { "Content-Type": "application/json" } : {}

  if (remote.password) {
    const basic = Buffer.from(`opencode:${remote.password}`, "utf8").toString("base64")
    result.Authorization = `Basic ${basic}`
  }

  return result
}

export function ensureLoopbackNoProxy(): void {
  const hasProxy = Boolean(
    process.env.HTTP_PROXY || process.env.HTTPS_PROXY || process.env.http_proxy || process.env.https_proxy,
  )

  if (!hasProxy) return
  const raw = process.env.NO_PROXY || process.env.no_proxy || ""
  const parts = raw
    .split(",")
    .map((entry) => entry.trim())
    .filter(Boolean)

  for (const host of ["127.0.0.1", "localhost", "::1"]) {
    if (!parts.includes(host)) parts.push(host)
  }

  const joined = parts.join(",")
  process.env.NO_PROXY = joined
  process.env.no_proxy = joined
}

export async function fetchJson<T>(
  remote: Target,
  urlPath: string,
  init?: RequestInit,
  timeoutMs = 30_000,
): Promise<T> {
  ensureLoopbackNoProxy()
  const base = remote.url.replace(/\/+$/, "")
  const timeoutSignal = AbortSignal.timeout(timeoutMs)
  const signal = init?.signal ? AbortSignal.any([init.signal, timeoutSignal]) : timeoutSignal

  const resp = await fetch(`${base}${urlPath}`, {
    ...init,
    headers: {
      ...headers(remote, init?.body !== undefined),
      ...(init?.headers as Record<string, string> | undefined),
    },
    signal,
  })

  if (!resp.ok) {
    const errText = await resp.text()
    throw new Error(`Remote server (${remote.name}) HTTP ${resp.status}: ${errText.slice(0, 200)}`)
  }

  if (resp.status === 204) return undefined as T

  return (await resp.json()) as T
}
