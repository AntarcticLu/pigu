import { describe, expect, test } from "bun:test"
import {
  clearAllOutputs,
  createEmptyCell,
  detectNotebookLanguage,
  formatErrorForComposer,
  insertCellAt,
  joinMultiline,
  moveCellByDelta,
  parseNotebookJson,
  removeCellById,
  serializeNotebookJson,
  splitMultiline,
  stripAnsi,
  toggleCellType,
  updateCellExecution,
  updateCellSource,
} from "./notebook-model"

const SAMPLE_IPYNB = JSON.stringify({
  nbformat: 4,
  nbformat_minor: 5,
  metadata: {
    kernelspec: { display_name: "Python 3 (.venv)", language: "python", name: "python3" },
    language_info: { name: "python", version: "3.12.0" },
    custom_top: "keep-me",
  },
  cells: [
    {
      id: "md-1",
      cell_type: "markdown",
      metadata: { collapsed: false },
      source: ["# Hello Notebook\n", "$$E = mc^2$$"],
    },
    {
      id: "code-1",
      cell_type: "code",
      execution_count: 1,
      metadata: { tags: ["demo"] },
      source: ["x = 21\n", "x * 2"],
      outputs: [
        {
          output_type: "execute_result",
          execution_count: 1,
          data: { "text/plain": ["42"] },
          metadata: {},
        },
      ],
    },
  ],
})

describe("notebook-model nbformat v4", () => {
  test("parses, edits, and round-trips metadata and cells cleanly", () => {
    const parsed = parseNotebookJson(SAMPLE_IPYNB)
    expect(parsed.ok).toBe(true)
    if (!parsed.ok) return

    expect(detectNotebookLanguage(parsed.document)).toBe("python")
    expect(parsed.document.cells.length).toBe(2)
    expect(parsed.document.cells[0]?.source).toBe("# Hello Notebook\n$$E = mc^2$$")
    expect(parsed.document.cells[1]?.execution_count).toBe(1)

    const updated = updateCellSource(parsed.document, "code-1", "x = 100\nx + 1")
    const serialized = serializeNotebookJson(updated)
    const reparsed = parseNotebookJson(serialized)
    expect(reparsed.ok).toBe(true)
    if (!reparsed.ok) return

    expect(reparsed.document.metadata.custom_top).toBe("keep-me")
    expect(reparsed.document.cells[1]?.source).toBe("x = 100\nx + 1")
    expect(reparsed.document.cells[1]?.metadata.tags).toEqual(["demo"])
  })

  test("handles empty file as valid starter notebook and rejects malformed JSON", () => {
    const empty = parseNotebookJson("")
    expect(empty.ok).toBe(true)
    if (empty.ok) expect(empty.document.cells.length).toBe(1)

    const bad = parseNotebookJson("{not json")
    expect(bad.ok).toBe(false)

    const noCells = parseNotebookJson(JSON.stringify({ nbformat: 4 }))
    expect(noCells.ok).toBe(false)
  })

  test("supports insert, move, toggle, execution update, clear outputs, and remove", () => {
    const parsed = parseNotebookJson(SAMPLE_IPYNB)
    if (!parsed.ok) throw new Error("expected valid sample")

    const inserted = insertCellAt(parsed.document, 1, createEmptyCell("code", "print('mid')"))
    expect(inserted.cells.length).toBe(3)

    const midId = inserted.cells[1]!.id
    const moved = moveCellByDelta(inserted, midId, 1)
    expect(moved.cells[2]?.id).toBe(midId)

    const executed = updateCellExecution(moved, midId, 2, [
      { output_type: "stream", name: "stdout", text: ["mid\n"] },
    ])
    expect(executed.cells[2]?.execution_count).toBe(2)
    expect(executed.cells[2]?.outputs.length).toBe(1)

    const cleared = clearAllOutputs(executed)
    expect(cleared.cells[1]?.outputs.length).toBe(0)
    expect(cleared.cells[2]?.execution_count).toBeNull()

    const toggled = toggleCellType(cleared, midId)
    expect(toggled.cells[2]?.cell_type).toBe("markdown")

    const removed = removeCellById(toggled, midId)
    expect(removed.cells.length).toBe(2)
  })

  test("strips ANSI escape codes and formats composer error quotes cleanly", () => {
    expect(stripAnsi("\u001b[1;31mZeroDivisionError\u001b[0m: division by zero")).toBe(
      "ZeroDivisionError: division by zero",
    )
    expect(splitMultiline("a\nb")).toEqual(["a\n", "b"])
    expect(joinMultiline(["a\n", "b"])).toBe("a\nb")

    const quote = formatErrorForComposer("notebooks/train.ipynb", 2, "1/0", {
      output_type: "error",
      ename: "ZeroDivisionError",
      evalue: "division by zero",
      traceback: ["\u001b[31mZeroDivisionError: division by zero\u001b[0m"],
    })
    expect(quote).toContain("notebooks/train.ipynb · Cell #3")
    expect(quote).toContain("ZeroDivisionError: division by zero")
    expect(quote).not.toContain("\u001b")
  })
})
