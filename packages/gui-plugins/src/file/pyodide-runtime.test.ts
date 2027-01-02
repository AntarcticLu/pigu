import { describe, expect, test } from "bun:test"
import { buildPyodideWorkerScript, extractPipInstallMagics } from "./pyodide-worker-source"

describe("pyodide-worker-source", () => {
  test("extracts %pip and !pip install lines while preserving remaining Python code", () => {
    const input = [
      "%pip install -q sympy rich==13.7.0",
      "!pip3 install 'beautifulsoup4' --upgrade",
      "import sympy",
      "print(sympy.sqrt(16))",
    ].join("\n")

    const parsed = extractPipInstallMagics(input)
    expect(parsed.packages).toEqual(["sympy", "rich==13.7.0", "beautifulsoup4"])
    expect(parsed.cleanedCode).toContain("# %pip install -q sympy rich==13.7.0")
    expect(parsed.cleanedCode).toContain("# !pip3 install 'beautifulsoup4' --upgrade")
    expect(parsed.cleanedCode).toContain("import sympy\nprint(sympy.sqrt(16))")
  })

  test("returns empty packages when cell has no pip magics", () => {
    const code = "x = 42\nprint(x * 2)"
    const parsed = extractPipInstallMagics(code)
    expect(parsed.packages).toEqual([])
    expect(parsed.cleanedCode).toBe(code)
  })

  test("builds valid worker bootstrap script containing nbformat v4 runner and index URL", () => {
    const script = buildPyodideWorkerScript("https://cdn.jsdelivr.net/pyodide/v0.27.4/full")
    expect(script).toContain('const PYODIDE_INDEX_URL = "https://cdn.jsdelivr.net/pyodide/v0.27.4/full/";')
    expect(script).toContain("loadPackagesFromImports")
    expect(script).toContain("micropip")
    expect(script).toContain("_pigu_run_cell")
    expect(script).toContain("execute_result")
    expect(script).toContain("display_data")
  })
})
