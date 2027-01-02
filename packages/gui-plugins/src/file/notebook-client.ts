/** HTTP client for Pigu's persistent per-notebook Python kernel endpoints. */

import type { MountedSession } from "@opencode/plugin/gui"
import type { NotebookOutput } from "./notebook-model"

export type PythonInterpreter = {
  readonly path: string
  readonly label: string
  readonly version: string
  readonly source: string
}

export type NotebookKernelState = "stopped" | "idle" | "busy"

export type NotebookKernelStatus = {
  readonly status: NotebookKernelState
  readonly python_path: string | null
  readonly python_version: string | null
  readonly execution_count: number
}

export type NotebookKernelsResponse = {
  readonly interpreters: readonly PythonInterpreter[]
  readonly kernel: NotebookKernelStatus | null
}

export type NotebookExecuteResult = {
  readonly status: "ok" | "error" | string
  readonly execution_count: number
  readonly outputs: readonly NotebookOutput[]
  readonly duration_ms: number
  readonly python_path: string
}

function buildHeaders(session: MountedSession, directory: string, jsonBody: boolean): Record<string, string> {
  const headers: Record<string, string> = {}

  if (jsonBody) headers["content-type"] = "application/json"

  if (directory) headers["x-pigu-directory"] = encodeURIComponent(directory)

  const password = session.server.password

  if (password) headers.authorization = `Basic ${btoa(`opencode:${password}`)}`

  return headers
}

function buildUrl(session: MountedSession, route: string, params: Record<string, string | undefined>): string {
  const base = session.server.url.replace(/\/+$/, "")
  const query = new URLSearchParams()

  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value.length > 0) query.set(key, value)
  }

  const qs = query.toString()

  return qs ? `${base}${route}?${qs}` : `${base}${route}`
}

async function parseErrorMessage(response: Response): Promise<string> {
  const text = await response.text().catch(() => "")

  if (!text) return `HTTP ${response.status} ${response.statusText}`.trim()

  const parsed = safeJson(text)

  if (parsed && typeof parsed === "object") {
    const record = parsed as Record<string, unknown>
    const errObj = record.error

    if (errObj && typeof errObj === "object") {
      const msg = (errObj as Record<string, unknown>).message

      if (typeof msg === "string" && msg.trim()) return msg
    }

    if (typeof record.message === "string" && record.message.trim()) return record.message
  }

  return text.slice(0, 300)
}

function safeJson(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    return undefined
  }
}

export async function fetchNotebookKernels(
  session: MountedSession,
  directory: string,
  path: string,
  signal?: AbortSignal,
): Promise<NotebookKernelsResponse> {
  const url = buildUrl(session, "/api/experimental/notebook/kernels", {
    "location[directory]": directory,
    path,
  })
  const response = await fetch(url, {
    method: "GET",
    headers: buildHeaders(session, directory, false),
    signal,
  })

  if (!response.ok) throw new Error(await parseErrorMessage(response))

  return (await response.json()) as NotebookKernelsResponse
}

export async function executeNotebookCell(
  session: MountedSession,
  directory: string,
  input: {
    readonly path: string
    readonly code: string
    readonly pythonPath?: string
  },
  signal?: AbortSignal,
): Promise<NotebookExecuteResult> {
  const url = buildUrl(session, "/api/experimental/notebook/execute", {
    "location[directory]": directory,
  })
  const response = await fetch(url, {
    method: "POST",
    headers: buildHeaders(session, directory, true),
    body: JSON.stringify({
      path: input.path,
      code: input.code,
      python_path: input.pythonPath || undefined,
    }),
    signal,
  })

  if (!response.ok) throw new Error(await parseErrorMessage(response))

  return (await response.json()) as NotebookExecuteResult
}

export async function interruptNotebookKernel(
  session: MountedSession,
  directory: string,
  path: string,
): Promise<{ readonly interrupted: boolean }> {
  const url = buildUrl(session, "/api/experimental/notebook/interrupt", {
    "location[directory]": directory,
  })
  const response = await fetch(url, {
    method: "POST",
    headers: buildHeaders(session, directory, true),
    body: JSON.stringify({ path }),
  })

  if (!response.ok) throw new Error(await parseErrorMessage(response))

  return (await response.json()) as { readonly interrupted: boolean }
}

export async function restartNotebookKernel(
  session: MountedSession,
  directory: string,
  path: string,
  pythonPath?: string,
): Promise<NotebookKernelStatus> {
  const url = buildUrl(session, "/api/experimental/notebook/restart", {
    "location[directory]": directory,
  })
  const response = await fetch(url, {
    method: "POST",
    headers: buildHeaders(session, directory, true),
    body: JSON.stringify({
      path,
      python_path: pythonPath || undefined,
    }),
  })

  if (!response.ok) throw new Error(await parseErrorMessage(response))

  return (await response.json()) as NotebookKernelStatus
}

export async function shutdownNotebookKernel(
  session: MountedSession,
  directory: string,
  path: string,
): Promise<void> {
  const url = buildUrl(session, "/api/experimental/notebook/kernel", {
    "location[directory]": directory,
    path,
  })
  const response = await fetch(url, {
    method: "DELETE",
    headers: buildHeaders(session, directory, false),
  })

  if (!response.ok && response.status !== 204) throw new Error(await parseErrorMessage(response))
}
