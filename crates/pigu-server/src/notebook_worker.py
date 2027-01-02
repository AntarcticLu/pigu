#!/usr/bin/env python3
"""Lightweight persistent JSON-lines Python execution kernel for Pigu Notebooks.

Uses only the Python standard library so it works in any system Python, venv, uv,
or conda environment (locally or over SSH) without requiring jupyter/ipykernel.
Automatically captures stdout/stderr, last-expression rich representations
(_repr_html_, _repr_png_, _repr_svg_, _repr_markdown_, _repr_latex_), matplotlib
figures as PNG display_data, and nbformat-v4-compatible tracebacks.
"""

import ast
import base64
import io
import json
import os
import subprocess
import sys
import traceback

# Force non-interactive matplotlib backend so plt.show() never blocks on a GUI window.
os.environ.setdefault("MPLBACKEND", "Agg")

_PROTO_OUT = sys.stdout
_PROTO_IN = sys.stdin

_NAMESPACE = {
    "__name__": "__main__",
    "__doc__": None,
    "__package__": None,
    "__builtins__": __builtins__,
}

_EXECUTION_COUNT = 0
_CURRENT_OUTPUTS = []


def _to_base64_str(raw):
    if isinstance(raw, bytes):
        return base64.b64encode(raw).decode("ascii")
    if isinstance(raw, bytearray):
        return base64.b64encode(bytes(raw)).decode("ascii")
    if isinstance(raw, str):
        return raw
    return None


def _extract_mime_bundle(obj):
    data = {}
    if obj is None:
        return data

    # Support IPython.display objects or any object implementing rich repr hooks.
    for attr, mime, is_binary in (
        ("_repr_html_", "text/html", False),
        ("_repr_svg_", "image/svg+xml", False),
        ("_repr_markdown_", "text/markdown", False),
        ("_repr_latex_", "text/latex", False),
        ("_repr_png_", "image/png", True),
        ("_repr_jpeg_", "image/jpeg", True),
    ):
        fn = getattr(obj, attr, None)
        if callable(fn):
            try:
                val = fn()
            except Exception:
                val = None
            if isinstance(val, tuple) and val:
                val = val[0]
            if val is not None:
                if is_binary:
                    encoded = _to_base64_str(val)
                    if encoded:
                        data[mime] = encoded
                elif isinstance(val, str):
                    data[mime] = val

    # Support _repr_mimebundle_ if implemented.
    bundle_fn = getattr(obj, "_repr_mimebundle_", None)
    if callable(bundle_fn):
        try:
            bundle = bundle_fn()
            if isinstance(bundle, tuple) and bundle:
                bundle = bundle[0]
            if isinstance(bundle, dict):
                for mime, val in bundle.items():
                    if mime in data or val is None:
                        continue
                    if isinstance(val, (bytes, bytearray)):
                        encoded = _to_base64_str(val)
                        if encoded:
                            data[mime] = encoded
                    elif isinstance(val, str):
                        data[mime] = val
        except Exception:
            pass

    if "text/plain" not in data:
        try:
            data["text/plain"] = repr(obj)
        except Exception:
            data["text/plain"] = f"<{type(obj).__name__}>"

    return data


def _display(*objs, **kwargs):
    for obj in objs:
        data = _extract_mime_bundle(obj)
        if data:
            _CURRENT_OUTPUTS.append({
                "output_type": "display_data",
                "data": data,
                "metadata": {},
            })


_NAMESPACE["display"] = _display


def _capture_matplotlib_figures():
    pyplot = sys.modules.get("matplotlib.pyplot")
    if pyplot is None:
        return
    try:
        fig_nums = list(pyplot.get_fignums())
    except Exception:
        return
    for num in fig_nums:
        try:
            fig = pyplot.figure(num)
            buf = io.BytesIO()
            fig.savefig(buf, format="png", bbox_inches="tight", dpi=144)
            encoded = base64.b64encode(buf.getvalue()).decode("ascii")
            _CURRENT_OUTPUTS.append({
                "output_type": "display_data",
                "data": {
                    "image/png": encoded,
                    "text/plain": f"<Figure size {fig.get_figwidth():.1f}x{fig.get_figheight():.1f}>",
                },
                "metadata": {},
            })
            pyplot.close(fig)
        except Exception:
            pass


def _install_matplotlib_hook():
    pyplot = sys.modules.get("matplotlib.pyplot")
    if pyplot is None:
        return
    if getattr(pyplot, "_pigu_patched_show", False):
        return

    def _pigu_show(*args, **kwargs):
        _capture_matplotlib_figures()

    pyplot.show = _pigu_show
    pyplot._pigu_patched_show = True


def _preprocess_magics(code):
    """Translates common single-line Jupyter magics into runnable Python."""
    out_lines = []
    for raw_line in code.splitlines():
        stripped = raw_line.lstrip()
        indent = raw_line[: len(raw_line) - len(stripped)]
        if stripped.startswith("!"):
            cmd = stripped[1:].strip()
            out_lines.append(
                f"{indent}__pigu_run_shell__({cmd!r})"
            )
        elif stripped.startswith("%matplotlib"):
            out_lines.append(f"{indent}pass  # %matplotlib inline")
        elif stripped.startswith("%cd "):
            target = stripped[4:].strip()
            out_lines.append(f"{indent}__import__('os').chdir(__import__('os').path.expanduser({target!r}))")
        elif stripped.startswith("%pwd"):
            out_lines.append(f"{indent}print(__import__('os').getcwd())")
        else:
            out_lines.append(raw_line)
    return "\n".join(out_lines)


def _run_shell_magic(cmd):
    proc = subprocess.run(cmd, shell=True, capture_output=True, text=True)
    if proc.stdout:
        sys.stdout.write(proc.stdout)
    if proc.stderr:
        sys.stderr.write(proc.stderr)


_NAMESPACE["__pigu_run_shell__"] = _run_shell_magic


def _execute_cell(code):
    global _EXECUTION_COUNT, _CURRENT_OUTPUTS
    _EXECUTION_COUNT += 1
    _CURRENT_OUTPUTS = []

    stdout_buf = io.StringIO()
    stderr_buf = io.StringIO()
    prev_out, prev_err = sys.stdout, sys.stderr
    sys.stdout, sys.stderr = stdout_buf, stderr_buf
    status = "ok"

    try:
        _install_matplotlib_hook()
        transformed = _preprocess_magics(code)
        suppress_last = transformed.rstrip().endswith(";")
        tree = ast.parse(transformed, filename="<cell>", mode="exec")

        last_expr = None
        if tree.body and isinstance(tree.body[-1], ast.Expr) and not suppress_last:
            last_expr = tree.body.pop()

        if tree.body:
            exec(compile(tree, "<cell>", "exec"), _NAMESPACE, _NAMESPACE)
            _install_matplotlib_hook()

        if last_expr is not None:
            expr_mod = ast.Expression(body=last_expr.value)
            ast.fix_missing_locations(expr_mod)
            result = eval(compile(expr_mod, "<cell>", "eval"), _NAMESPACE, _NAMESPACE)
            _install_matplotlib_hook()
            if result is not None:
                data = _extract_mime_bundle(result)
                if data:
                    _CURRENT_OUTPUTS.append({
                        "output_type": "execute_result",
                        "execution_count": _EXECUTION_COUNT,
                        "data": data,
                        "metadata": {},
                    })

        _capture_matplotlib_figures()
    except BaseException as exc:
        status = "error"
        tb_lines = traceback.format_exception(type(exc), exc, exc.__traceback__)
        _CURRENT_OUTPUTS.append({
            "output_type": "error",
            "ename": type(exc).__name__,
            "evalue": str(exc),
            "traceback": [line.rstrip("\n") for line in tb_lines],
        })
    finally:
        sys.stdout, sys.stderr = prev_out, prev_err

    final_outputs = []
    out_text = stdout_buf.getvalue()
    err_text = stderr_buf.getvalue()
    if out_text:
        final_outputs.append({
            "output_type": "stream",
            "name": "stdout",
            "text": out_text.splitlines(keepends=True),
        })
    if err_text:
        final_outputs.append({
            "output_type": "stream",
            "name": "stderr",
            "text": err_text.splitlines(keepends=True),
        })
    final_outputs.extend(_CURRENT_OUTPUTS)

    return {
        "status": status,
        "execution_count": _EXECUTION_COUNT,
        "outputs": final_outputs,
    }


def _send(payload):
    _PROTO_OUT.write(json.dumps(payload, ensure_ascii=False) + "\n")
    _PROTO_OUT.flush()


def main():
    _send({"ready": True, "python": sys.executable, "version": sys.version.split()[0]})
    while True:
        try:
            line = _PROTO_IN.readline()
        except KeyboardInterrupt:
            continue
        if not line:
            break
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception as exc:
            _send({"status": "error", "execution_count": _EXECUTION_COUNT, "outputs": [{
                "output_type": "error",
                "ename": "ProtocolError",
                "evalue": str(exc),
                "traceback": [str(exc)],
            }]})
            continue
        op = req.get("op")
        if op == "ping":
            _send({"ok": True, "execution_count": _EXECUTION_COUNT})
        elif op == "execute":
            _send(_execute_cell(req.get("code", "")))
        elif op == "shutdown":
            _send({"ok": True})
            break


if __name__ == "__main__":
    main()
