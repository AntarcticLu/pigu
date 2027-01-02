/** Pure `nbformat` v4 Jupyter Notebook parser, serializer, and immutable cell operations. */

export type NotebookCellType = "code" | "markdown" | "raw"

export type NotebookMimeBundle = Readonly<Record<string, string | readonly string[]>>

export type NotebookOutput =
  | {
      readonly output_type: "stream"
      readonly name: "stdout" | "stderr" | string
      readonly text: string | readonly string[]
    }
  | {
      readonly output_type: "display_data" | "execute_result"
      readonly execution_count?: number | null
      readonly data: NotebookMimeBundle
      readonly metadata?: Readonly<Record<string, unknown>>
    }
  | {
      readonly output_type: "error"
      readonly ename: string
      readonly evalue: string
      readonly traceback: readonly string[]
    }
  | {
      readonly output_type: string
      readonly [key: string]: unknown
    }

export type NotebookCell = {
  readonly id: string
  readonly cell_type: NotebookCellType
  readonly source: string
  readonly execution_count: number | null
  readonly outputs: readonly NotebookOutput[]
  readonly metadata: Readonly<Record<string, unknown>>
  /** Extra non-standard cell fields preserved on roundtrip (e.g. `attachments`). */
  readonly extra: Readonly<Record<string, unknown>>
}

export type NotebookDocument = {
  readonly nbformat: number
  readonly nbformat_minor: number
  readonly metadata: Readonly<Record<string, unknown>>
  readonly cells: readonly NotebookCell[]
  /** Extra top-level notebook keys preserved on roundtrip. */
  readonly extra: Readonly<Record<string, unknown>>
}

export type ParsedNotebook =
  | { readonly ok: true; readonly document: NotebookDocument }
  | { readonly ok: false; readonly error: string }

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** Joins `nbformat` `string | string[]` multiline values into a single string. */
export function joinMultiline(value: unknown): string {
  if (typeof value === "string") return value

  if (Array.isArray(value)) return value.filter((item): item is string => typeof item === "string").join("")

  return ""
}

/** Splits a string into standard `nbformat` line-delimited `string[]` (keeping `\n` on each line). */
export function splitMultiline(text: string): string[] {
  if (!text) return []

  const lines = text.split("\n")

  return lines.map((line, index) => (index < lines.length - 1 ? `${line}\n` : line))
}

/** Strips ANSI CSI/OSC escape sequences so error tracebacks and stream logs render cleanly. */
export function stripAnsi(text: string): string {
  // eslint-disable-next-line no-control-regex
  return text.replace(/\u001b\[[0-9;?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g, "")
}

function makeCellId(index: number) {
  return `cell-${index}-${Math.random().toString(36).slice(2, 8)}`
}

function normalizeCellType(raw: unknown): NotebookCellType {
  if (raw === "code" || raw === "markdown" || raw === "raw") return raw

  return "code"
}

function parseCell(raw: unknown, index: number): NotebookCell | undefined {
  if (!isRecord(raw)) return undefined

  const cellType = normalizeCellType(raw.cell_type)
  const id = typeof raw.id === "string" && raw.id.trim() ? raw.id : makeCellId(index)
  const source = joinMultiline(raw.source)
  const executionCount =
    cellType === "code" && typeof raw.execution_count === "number" && Number.isFinite(raw.execution_count)
      ? raw.execution_count
      : null
  const outputs =
    cellType === "code" && Array.isArray(raw.outputs)
      ? raw.outputs.filter((item): item is NotebookOutput => isRecord(item) && typeof item.output_type === "string")
      : []
  const metadata = isRecord(raw.metadata) ? raw.metadata : {}
  const extra: Record<string, unknown> = {}

  for (const [key, value] of Object.entries(raw)) {
    if (
      key === "id" ||
      key === "cell_type" ||
      key === "source" ||
      key === "execution_count" ||
      key === "outputs" ||
      key === "metadata"
    ) {
      continue
    }
    extra[key] = value
  }

  return {
    id,
    cell_type: cellType,
    source,
    execution_count: executionCount,
    outputs,
    metadata,
    extra,
  }
}

export function parseNotebookJson(rawText: string): ParsedNotebook {
  const trimmed = rawText.trim()

  if (!trimmed) {
    return {
      ok: true,
      document: {
        nbformat: 4,
        nbformat_minor: 5,
        metadata: {
          kernelspec: { display_name: "Python 3", language: "python", name: "python3" },
          language_info: { name: "python" },
        },
        cells: [createEmptyCell("code")],
        extra: {},
      },
    }
  }

  let parsed: unknown

  try {
    parsed = JSON.parse(trimmed)
  } catch (err) {
    return { ok: false, error: err instanceof Error ? err.message : "Invalid JSON" }
  }

  if (!isRecord(parsed) || !Array.isArray(parsed.cells)) {
    return { ok: false, error: "Not a valid Jupyter Notebook (missing cells array)" }
  }

  const cells = parsed.cells.map(parseCell).filter((cell): cell is NotebookCell => cell !== undefined)
  const metadata = isRecord(parsed.metadata) ? parsed.metadata : {}
  const nbformat = typeof parsed.nbformat === "number" ? parsed.nbformat : 4
  const nbformatMinor = typeof parsed.nbformat_minor === "number" ? parsed.nbformat_minor : 5
  const extra: Record<string, unknown> = {}

  for (const [key, value] of Object.entries(parsed)) {
    if (key === "cells" || key === "metadata" || key === "nbformat" || key === "nbformat_minor") continue
    extra[key] = value
  }

  return {
    ok: true,
    document: {
      nbformat,
      nbformat_minor: nbformatMinor,
      metadata,
      cells,
      extra,
    },
  }
}

export function serializeNotebookJson(doc: NotebookDocument): string {
  const rawCells = doc.cells.map((cell) => {
    const base: Record<string, unknown> = {
      ...cell.extra,
      cell_type: cell.cell_type,
      id: cell.id,
      metadata: cell.metadata,
      source: splitMultiline(cell.source),
    }

    if (cell.cell_type === "code") {
      base.execution_count = cell.execution_count
      base.outputs = cell.outputs
    }

    return base
  })

  const payload: Record<string, unknown> = {
    ...doc.extra,
    cells: rawCells,
    metadata: doc.metadata,
    nbformat: doc.nbformat,
    nbformat_minor: doc.nbformat_minor,
  }

  return `${JSON.stringify(payload, null, 1)}\n`
}

export function detectNotebookLanguage(doc: NotebookDocument): string {
  const kernelspec = isRecord(doc.metadata.kernelspec) ? doc.metadata.kernelspec : undefined
  const langInfo = isRecord(doc.metadata.language_info) ? doc.metadata.language_info : undefined

  const lang =
    (typeof kernelspec?.language === "string" && kernelspec.language.trim()) ||
    (typeof langInfo?.name === "string" && langInfo.name.trim()) ||
    "python"

  return lang.toLowerCase()
}

export function detectNotebookKernelDisplayName(doc: NotebookDocument): string {
  const kernelspec = isRecord(doc.metadata.kernelspec) ? doc.metadata.kernelspec : undefined

  if (typeof kernelspec?.display_name === "string" && kernelspec.display_name.trim()) {
    return kernelspec.display_name.trim()
  }

  return detectNotebookLanguage(doc)
}

export function createEmptyCell(cellType: NotebookCellType, source = ""): NotebookCell {
  return {
    id: makeCellId(Date.now() % 10_000),
    cell_type: cellType,
    source,
    execution_count: null,
    outputs: [],
    metadata: {},
    extra: {},
  }
}

export function updateCellSource(doc: NotebookDocument, cellId: string, nextSource: string): NotebookDocument {
  return {
    ...doc,
    cells: doc.cells.map((cell) => (cell.id === cellId ? { ...cell, source: nextSource } : cell)),
  }
}

export function updateCellExecution(
  doc: NotebookDocument,
  cellId: string,
  executionCount: number | null,
  outputs: readonly NotebookOutput[],
): NotebookDocument {
  return {
    ...doc,
    cells: doc.cells.map((cell) =>
      cell.id === cellId ? { ...cell, execution_count: executionCount, outputs: [...outputs] } : cell,
    ),
  }
}

export function insertCellAt(doc: NotebookDocument, index: number, cell: NotebookCell): NotebookDocument {
  const clamped = Math.max(0, Math.min(index, doc.cells.length))
  const next = [...doc.cells]
  next.splice(clamped, 0, cell)

  return { ...doc, cells: next }
}

export function removeCellById(doc: NotebookDocument, cellId: string): NotebookDocument {
  return {
    ...doc,
    cells: doc.cells.filter((cell) => cell.id !== cellId),
  }
}

export function moveCellByDelta(doc: NotebookDocument, cellId: string, delta: -1 | 1): NotebookDocument {
  const index = doc.cells.findIndex((cell) => cell.id === cellId)

  if (index === -1) return doc
  const target = index + delta

  if (target < 0 || target >= doc.cells.length) return doc

  const next = [...doc.cells]
  const [moved] = next.splice(index, 1)

  if (!moved) return doc
  next.splice(target, 0, moved)

  return { ...doc, cells: next }
}

export function toggleCellType(doc: NotebookDocument, cellId: string): NotebookDocument {
  return {
    ...doc,
    cells: doc.cells.map((cell) => {
      if (cell.id !== cellId) return cell
      const nextType: NotebookCellType = cell.cell_type === "code" ? "markdown" : "code"

      return {
        ...cell,
        cell_type: nextType,
        execution_count: nextType === "code" ? cell.execution_count : null,
        outputs: nextType === "code" ? cell.outputs : [],
      }
    }),
  }
}

export function clearAllOutputs(doc: NotebookDocument): NotebookDocument {
  return {
    ...doc,
    cells: doc.cells.map((cell) =>
      cell.cell_type === "code" ? { ...cell, execution_count: null, outputs: [] } : cell,
    ),
  }
}

export function formatErrorForComposer(path: string, cellIndex: number, code: string, output: NotebookOutput): string {
  if (output.output_type !== "error") return ""

  const ename = typeof output.ename === "string" ? output.ename : "Error"
  const evalue = typeof output.evalue === "string" ? output.evalue : ""
  const trace = Array.isArray(output.traceback) ? output.traceback.map((line) => stripAnsi(String(line))).join("\n") : ""

  return `[${path} · Cell #${cellIndex + 1} 运行报错: ${ename}: ${evalue}]\n\`\`\`python\n${code}\n\`\`\`\n\`\`\`\n${trace.slice(0, 3500)}\n\`\`\``
}
