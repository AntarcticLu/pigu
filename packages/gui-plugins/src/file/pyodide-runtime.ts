/** Browser/WebView on-demand Pyodide WASM Python kernel manager (works offline on Android & desktop). */

import type { NotebookExecuteResult, NotebookKernelStatus, PythonInterpreter } from "./notebook-client"
import {
  buildPyodideWorkerScript,
  DEFAULT_PYODIDE_INDEX_URL,
  DEFAULT_PYODIDE_VERSION,
  extractPipInstallMagics,
} from "./pyodide-worker-source"

export const PYODIDE_KERNEL_ID = "pigu:pyodide"

export const PYODIDE_INTERPRETER: PythonInterpreter = {
  path: PYODIDE_KERNEL_ID,
  label: "Python 3 (WASM · Pyodide)",
  version: `Pyodide ${DEFAULT_PYODIDE_VERSION}`,
  source: "wasm",
}

export function isPyodideKernel(pythonPath: string | undefined | null): boolean {
  return pythonPath === PYODIDE_KERNEL_ID
}

type PendingExecution = {
  readonly id: number
  readonly resolve: (value: NotebookExecuteResult) => void
  readonly reject: (reason: Error) => void
  readonly onProgress?: (stage: string) => void
}

type WorkerSession = {
  worker: Worker
  blobUrl: string
  status: "idle" | "busy"
  version: string
  executionCount: number
  pending?: PendingExecution
}

export interface PyodideManager {
  status(key: string): NotebookKernelStatus
  execute(key: string, code: string, onProgress?: (stage: string) => void): Promise<NotebookExecuteResult>
  interrupt(key: string): boolean
  restart(key: string): NotebookKernelStatus
  shutdown(key: string): void
  dispose(): void
}

export function createPyodideManager(): PyodideManager {
  const sessions = new Map<string, WorkerSession>()
  let nextExecId = 1

  const terminateSession = (key: string) => {
    const existing = sessions.get(key)

    if (!existing) return
    sessions.delete(key)
    existing.worker.terminate()
    URL.revokeObjectURL(existing.blobUrl)
  }

  const createWorkerSession = (key: string): WorkerSession => {
    const script = buildPyodideWorkerScript(DEFAULT_PYODIDE_INDEX_URL)
    const blobUrl = URL.createObjectURL(new Blob([script], { type: "text/javascript" }))
    const worker = new Worker(blobUrl)

    const session: WorkerSession = {
      worker,
      blobUrl,
      status: "idle",
      version: `Pyodide ${DEFAULT_PYODIDE_VERSION}`,
      executionCount: 0,
    }

    worker.onmessage = (event: MessageEvent) => {
      const data = event.data as Record<string, unknown> | undefined

      if (!data || typeof data.type !== "string") return

      if (data.type === "ready" && typeof data.version === "string") {
        session.version = `Pyodide ${data.version}`

        return
      }

      if (data.type === "progress" && typeof data.stage === "string") {
        session.pending?.onProgress?.(data.stage)

        return
      }

      if (data.type === "result" && session.pending && data.id === session.pending.id) {
        const pending = session.pending
        session.pending = undefined
        session.status = "idle"
        const result = data.result as NotebookExecuteResult
        session.executionCount = result.execution_count
        pending.resolve(result)

        return
      }

      if (data.type === "error" && session.pending && data.id === session.pending.id) {
        const pending = session.pending
        session.pending = undefined
        session.status = "idle"
        pending.reject(new Error(typeof data.error === "string" ? data.error : "Pyodide execution failed"))
      }
    }

    worker.onerror = (event: ErrorEvent) => {
      const pending = session.pending
      session.pending = undefined
      session.status = "idle"
      terminateSession(key)

      if (pending) {
        pending.reject(new Error(event.message || "Pyodide worker crashed"))
      }
    }

    sessions.set(key, session)

    return session
  }

  return {
    status(key) {
      const existing = sessions.get(key)

      if (!existing) {
        return {
          status: "stopped",
          python_path: PYODIDE_KERNEL_ID,
          python_version: PYODIDE_INTERPRETER.version,
          execution_count: 0,
        }
      }

      return {
        status: existing.status,
        python_path: PYODIDE_KERNEL_ID,
        python_version: existing.version,
        execution_count: existing.executionCount,
      }
    },
    execute(key, code, onProgress) {
      if (typeof Worker === "undefined") {
        return Promise.reject(new Error("Web Worker is unavailable in this environment"))
      }

      const session = sessions.get(key) ?? createWorkerSession(key)

      if (session.pending) {
        return Promise.reject(new Error("Pyodide kernel is already running a cell"))
      }

      const { packages, cleanedCode } = extractPipInstallMagics(code)
      const id = nextExecId++
      session.status = "busy"

      return new Promise<NotebookExecuteResult>((resolve, reject) => {
        session.pending = { id, resolve, reject, onProgress }
        session.worker.postMessage({
          type: "execute",
          id,
          code: cleanedCode,
          pipPackages: packages,
        })
      })
    },
    interrupt(key) {
      const existing = sessions.get(key)

      if (!existing) return false

      const pending = existing.pending
      existing.pending = undefined
      terminateSession(key)

      if (pending) {
        pending.resolve({
          status: "error",
          execution_count: existing.executionCount + 1,
          outputs: [
            {
              output_type: "error",
              ename: "KeyboardInterrupt",
              evalue: "Execution interrupted (Pyodide kernel reset)",
              traceback: ["KeyboardInterrupt: Execution interrupted by user. Pyodide worker restarted cleanly."],
            },
          ],
          duration_ms: 0,
          python_path: PYODIDE_KERNEL_ID,
        })
      }

      return true
    },
    restart(key) {
      const existing = sessions.get(key)

      if (existing?.pending) {
        existing.pending.reject(new Error("Kernel restarted"))
        existing.pending = undefined
      }

      terminateSession(key)

      return {
        status: "stopped",
        python_path: PYODIDE_KERNEL_ID,
        python_version: PYODIDE_INTERPRETER.version,
        execution_count: 0,
      }
    },
    shutdown(key) {
      terminateSession(key)
    },
    dispose() {
      for (const key of Array.from(sessions.keys())) {
        terminateSession(key)
      }
    },
  }
}
