/** Pure helpers and Web Worker source builder for Pigu's on-demand Pyodide WASM Python runtime. */

export const DEFAULT_PYODIDE_VERSION = "0.27.4"
export const DEFAULT_PYODIDE_INDEX_URL = `https://cdn.jsdelivr.net/pyodide/v${DEFAULT_PYODIDE_VERSION}/full/`

export type ParsedPipMagics = {
  readonly packages: readonly string[]
  readonly cleanedCode: string
}

/**
 * Extracts `%pip install ...` and `!pip install ...` lines from a Python cell so the Pyodide worker
 * can install those packages via `micropip` before executing the remaining code.
 */
export function extractPipInstallMagics(code: string): ParsedPipMagics {
  const packages: string[] = []
  const keptLines: string[] = []

  for (const line of code.split(/\r?\n/)) {
    const match = /^\s*(?:%|!)pip3?\s+install\s+(.+)$/.exec(line)

    if (!match) {
      keptLines.push(line)
      continue
    }

    const tokens = match[1]
      .trim()
      .split(/\s+/)
      .filter((tok) => tok.length > 0 && !tok.startsWith("-"))

    for (const token of tokens) {
      const cleaned = token.replace(/^['"]|['"]$/g, "")

      if (cleaned) packages.push(cleaned)
    }

    keptLines.push(`# ${line.trim()}`)
  }

  return {
    packages,
    cleanedCode: keptLines.join("\n"),
  }
}

const PYODIDE_RUNNER_PYTHON = String.raw`
import ast
import base64
import io
import json
import os
import sys
import traceback

os.environ.setdefault("MPLBACKEND", "Agg")

_PIGU_NS = {"__name__": "__main__", "__doc__": None}
_PIGU_EXEC_COUNT = 0

def _pigu_normalize_mime(val):
    if isinstance(val, (bytes, bytearray)):
        return base64.b64encode(bytes(val)).decode("ascii")
    return str(val)

def _pigu_format_rich(obj):
    data = {}
    if hasattr(obj, "_repr_mimebundle_"):
        try:
            bundle = obj._repr_mimebundle_()
            if isinstance(bundle, tuple) and len(bundle) >= 1 and isinstance(bundle[0], dict):
                bundle = bundle[0]
            if isinstance(bundle, dict):
                for k, v in bundle.items():
                    if v is not None:
                        data[str(k)] = _pigu_normalize_mime(v)
        except Exception:
            pass

    for attr, mime in (
        ("_repr_png_", "image/png"),
        ("_repr_jpeg_", "image/jpeg"),
        ("_repr_svg_", "image/svg+xml"),
        ("_repr_html_", "text/html"),
        ("_repr_markdown_", "text/markdown"),
        ("_repr_latex_", "text/latex"),
    ):
        if mime not in data and hasattr(obj, attr):
            try:
                val = getattr(obj, attr)()
                if val is not None:
                    data[mime] = _pigu_normalize_mime(val)
            except Exception:
                pass

    if "text/plain" not in data:
        try:
            data["text/plain"] = repr(obj)
        except Exception:
            data["text/plain"] = str(type(obj))
    return data

def _pigu_collect_mpl_figures(outputs):
    if "matplotlib.pyplot" not in sys.modules:
        return
    try:
        plt = sys.modules["matplotlib.pyplot"]
        for num in list(plt.get_fignums()):
            fig = plt.figure(num)
            buf = io.BytesIO()
            fig.savefig(buf, format="png", bbox_inches="tight", dpi=144)
            encoded = base64.b64encode(buf.getvalue()).decode("ascii")
            outputs.append({
                "output_type": "display_data",
                "data": {"image/png": encoded},
                "metadata": {},
            })
            plt.close(fig)
    except Exception:
        pass

def _pigu_patch_mpl(outputs):
    if "matplotlib.pyplot" not in sys.modules:
        return
    try:
        plt = sys.modules["matplotlib.pyplot"]
        plt.show = lambda *args, **kwargs: _pigu_collect_mpl_figures(outputs)
    except Exception:
        pass

def _pigu_run_cell(raw_code):
    global _PIGU_EXEC_COUNT
    _PIGU_EXEC_COUNT += 1
    exec_count = _PIGU_EXEC_COUNT
    outputs = []

    def _display(*objs):
        for obj in objs:
            outputs.append({
                "output_type": "display_data",
                "data": _pigu_format_rich(obj),
                "metadata": {},
            })

    _PIGU_NS["display"] = _display

    # Strip Jupyter line magics that don't apply in WASM
    lines = []
    for line in raw_code.splitlines():
        stripped = line.strip()
        if stripped.startswith("%matplotlib"):
            lines.append("# " + stripped)
        elif stripped == "%pwd":
            lines.append("print(os.getcwd())")
        else:
            lines.append(line)
    code = "\n".join(lines)

    out_buf = io.StringIO()
    err_buf = io.StringIO()
    old_out, old_err = sys.stdout, sys.stderr
    sys.stdout, sys.stderr = out_buf, err_buf
    status = "ok"

    try:
        _pigu_patch_mpl(outputs)
        tree = ast.parse(code, filename=f"<cell-{exec_count}>", mode="exec")
        last_expr = None
        if tree.body and isinstance(tree.body[-1], ast.Expr):
            last_expr = ast.Expression(tree.body.pop().value)
            ast.fix_missing_locations(last_expr)

        if tree.body:
            exec(compile(tree, f"<cell-{exec_count}>", "exec"), _PIGU_NS, _PIGU_NS)
        _pigu_patch_mpl(outputs)

        if last_expr is not None:
            result = eval(compile(last_expr, f"<cell-{exec_count}>", "eval"), _PIGU_NS, _PIGU_NS)
            _PIGU_NS["_"] = result
            if result is not None:
                outputs.append({
                    "output_type": "execute_result",
                    "execution_count": exec_count,
                    "data": _pigu_format_rich(result),
                    "metadata": {},
                })

        _pigu_collect_mpl_figures(outputs)
    except BaseException as exc:
        status = "error"
        tb_lines = traceback.format_exception(type(exc), exc, exc.__traceback__)
        outputs.append({
            "output_type": "error",
            "ename": type(exc).__name__,
            "evalue": str(exc),
            "traceback": tb_lines,
        })
    finally:
        sys.stdout, sys.stderr = old_out, old_err

    stdout_text = out_buf.getvalue()
    stderr_text = err_buf.getvalue()
    stream_outputs = []
    if stdout_text:
        stream_outputs.append({"output_type": "stream", "name": "stdout", "text": stdout_text})
    if stderr_text:
        stream_outputs.append({"output_type": "stream", "name": "stderr", "text": stderr_text})

    return json.dumps({
        "status": status,
        "execution_count": exec_count,
        "outputs": stream_outputs + outputs,
    })
`

/**
 * Generates the Web Worker script that lazily loads Pyodide, installs `%pip` or imported scientific
 * WASM packages, and executes persistent Python cells returning `nbformat v4` outputs.
 */
export function buildPyodideWorkerScript(indexUrl = DEFAULT_PYODIDE_INDEX_URL): string {
  const safeIndexUrl = indexUrl.endsWith("/") ? indexUrl : `${indexUrl}/`

  return `
"use strict";
const PYODIDE_INDEX_URL = ${JSON.stringify(safeIndexUrl)};
const RUNNER_PYTHON = ${JSON.stringify(PYODIDE_RUNNER_PYTHON)};

let pyodide = null;
let micropipLoaded = false;

async function ensurePyodide() {
  if (pyodide) return pyodide;
  self.postMessage({ type: "progress", stage: "loading-runtime" });
  importScripts(PYODIDE_INDEX_URL + "pyodide.js");
  pyodide = await self.loadPyodide({ indexURL: PYODIDE_INDEX_URL });
  await pyodide.runPythonAsync(RUNNER_PYTHON);
  self.postMessage({ type: "ready", version: pyodide.version || "3.12" });
  return pyodide;
}

self.onmessage = async (event) => {
  const msg = event.data;
  if (!msg || msg.type !== "execute") return;
  const id = msg.id;
  const started = Date.now();
  try {
    const py = await ensurePyodide();
    const pipPackages = Array.isArray(msg.pipPackages) ? msg.pipPackages : [];
    const code = typeof msg.code === "string" ? msg.code : "";
    const installLogs = [];

    if (pipPackages.length > 0) {
      self.postMessage({ type: "progress", stage: "installing-packages", packages: pipPackages });
      if (!micropipLoaded) {
        await py.loadPackage("micropip");
        micropipLoaded = true;
      }
      const micropip = py.pyimport("micropip");
      await micropip.install(pipPackages);
      micropip.destroy();
      installLogs.push({
        output_type: "stream",
        name: "stdout",
        text: "Installed via micropip: " + pipPackages.join(", ") + "\\n",
      });
    }

    if (code.trim().length > 0) {
      self.postMessage({ type: "progress", stage: "loading-imports" });
      try {
        await py.loadPackagesFromImports(code);
      } catch {
        // Non-Pyodide imports are handled naturally during execution (raising ModuleNotFoundError if absent).
      }
    }

    self.postMessage({ type: "progress", stage: "running" });
    py.globals.set("_pigu_pending_code", code);
    const rawJson = await py.runPythonAsync("_pigu_run_cell(_pigu_pending_code)");
    const parsed = JSON.parse(String(rawJson));
    const outputs = installLogs.concat(Array.isArray(parsed.outputs) ? parsed.outputs : []);

    self.postMessage({
      type: "result",
      id,
      result: {
        status: parsed.status || "ok",
        execution_count: typeof parsed.execution_count === "number" ? parsed.execution_count : 1,
        outputs,
        duration_ms: Math.max(0, Date.now() - started),
        python_path: "pigu:pyodide",
      },
    });
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    self.postMessage({
      type: "error",
      id,
      error: message,
    });
  }
};
`
}
