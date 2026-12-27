"""End-to-end tests for zero-dependency Python pigu-sdk driving the real Rust `pigu` binary."""

from __future__ import annotations

import http.server
import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any, Dict, List

SDK_ROOT = Path(__file__).resolve().parents[1]
REPO_ROOT = Path(__file__).resolve().parents[3]
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from pigu_sdk import Pigu, PiguRpc  # noqa: E402


def _default_pigu_bin() -> str:
    env_bin = os.environ.get("PIGU_BIN")
    if env_bin:
        return env_bin
    exe = "pigu.exe" if os.name == "nt" else "pigu"
    return str(REPO_ROOT / "target" / "debug" / exe)


class _MockOpenAiServer:
    def __init__(self) -> None:
        self.captured: List[Dict[str, Any]] = []
        captured_ref = self.captured

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:
                return

            def do_POST(self) -> None:
                if self.path != "/v1/chat/completions":
                    self.send_response(404)
                    self.end_headers()
                    return
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length).decode("utf-8")
                body = json.loads(raw)
                captured_ref.append(body)

                messages = body.get("messages", [])
                tools = body.get("tools", [])
                tool_msg = next((m for m in messages if m.get("role") == "tool"), None)
                has_py_tool = any(
                    isinstance(t, dict)
                    and isinstance(t.get("function"), dict)
                    and t["function"].get("name") == "py_lookup"
                    for t in tools
                )

                if tool_msg is None and has_py_tool:
                    chunks = [
                        {
                            "id": "cmpl-py-tool",
                            "object": "chat.completion.chunk",
                            "choices": [
                                {
                                    "index": 0,
                                    "delta": {
                                        "role": "assistant",
                                        "tool_calls": [
                                            {
                                                "index": 0,
                                                "id": "call_py_1",
                                                "type": "function",
                                                "function": {
                                                    "name": "py_lookup",
                                                    "arguments": json.dumps({"sku": "SKU-900"}),
                                                },
                                            }
                                        ],
                                    },
                                    "finish_reason": None,
                                }
                            ],
                        },
                        {
                            "id": "cmpl-py-tool",
                            "object": "chat.completion.chunk",
                            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
                        },
                    ]
                else:
                    sys_text = "\n".join(
                        str(m.get("content", "")) for m in messages if m.get("role") == "system"
                    )
                    tool_out = str(tool_msg.get("content", "")) if tool_msg else "no-tool"
                    reply = f"PY-KERNEL-OK | tool={tool_out} | hasPersona={'Python Persona' in sys_text}"
                    chunks = [
                        {
                            "id": "cmpl-py-final",
                            "object": "chat.completion.chunk",
                            "choices": [
                                {
                                    "index": 0,
                                    "delta": {"role": "assistant", "content": reply},
                                    "finish_reason": None,
                                }
                            ],
                        },
                        {
                            "id": "cmpl-py-final",
                            "object": "chat.completion.chunk",
                            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                        },
                    ]

                payload = "".join(f"data: {json.dumps(c)}\n\n" for c in chunks) + "data: [DONE]\n\n"
                encoded = payload.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base_url = f"http://127.0.0.1:{self._server.server_port}/v1"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._server.shutdown()
        self._server.server_close()


class TestPiguPythonSdk(unittest.TestCase):
    mock: _MockOpenAiServer
    tmp_dir: Path
    config_dir: Path
    pigu_bin: str

    @classmethod
    def setUpClass(cls) -> None:
        cls.pigu_bin = _default_pigu_bin()
        cls.mock = _MockOpenAiServer()
        cls.tmp_dir = Path(tempfile.mkdtemp(prefix="pigu-sdk-py-"))
        cls.config_dir = cls.tmp_dir / "config"
        cls.config_dir.mkdir(parents=True, exist_ok=True)
        (cls.config_dir / "pigu.json").write_text(
            json.dumps(
                {
                    "model": "mockllm/mock-chat",
                    "provider": {
                        "mockllm": {
                            "options": {"baseURL": cls.mock.base_url, "apiKey": "test-key"},
                            "models": {"mock-chat": {"name": "Mock Chat"}},
                        }
                    },
                }
            ),
            encoding="utf-8",
        )

    @classmethod
    def tearDownClass(cls) -> None:
        cls.mock.stop()
        shutil.rmtree(cls.tmp_dir, ignore_errors=True)

    def test_http_spawn_decorator_tool_and_openapi(self) -> None:
        data_dir = self.tmp_dir / "http-data"
        ws_dir = self.tmp_dir / "http-ws"
        data_dir.mkdir(parents=True, exist_ok=True)
        ws_dir.mkdir(parents=True, exist_ok=True)

        with Pigu.spawn(
            bin=self.pigu_bin,
            directory=str(ws_dir),
            data_dir=str(data_dir),
            config_dir=str(self.config_dir),
            auto_approve=True,
        ) as pigu:
            health = pigu.health()
            self.assertTrue(health["healthy"])
            self.assertEqual(health["engine"], "pigu-rust")
            self.assertIn("version", pigu.info())
            self.assertEqual(pigu.openapi()["openapi"], "3.1.0")

            agent = pigu.agents.register(
                id="py-agent",
                name="Python Agent",
                prompt="Python Persona: inspect inventory before answering.",
            )
            self.assertEqual(agent["id"], "py-agent")

            called_skus: List[str] = []

            @pigu.tool(
                name="py_lookup",
                description="Look up warehouse inventory by SKU",
                parameters={
                    "type": "object",
                    "properties": {"sku": {"type": "string"}},
                    "required": ["sku"],
                },
            )
            def py_lookup(args: Dict[str, Any]) -> Dict[str, Any]:
                sku = str(args.get("sku", ""))
                called_skus.append(sku)
                return {"sku": sku, "stock": 42, "warehouse": "SH-01"}

            session = pigu.sessions.create(
                agent="py-agent",
                directory=str(ws_dir),
                model={"providerID": "mockllm", "id": "mock-chat"},
            )
            res = pigu.sessions.ask(session["id"], "Check SKU-900 stock")
            self.assertEqual(res["outcome"], "succeeded")
            self.assertEqual(called_skus, ["SKU-900"])
            self.assertIn("PY-KERNEL-OK", res["text"])
            self.assertIn("SH-01", res["text"])
            self.assertIn("hasPersona=True", res["text"])

            # Verify full Python Harness namespaces: memory, skills, mcp, swarm, subagent, fs, vcs, websearch, fork, generate
            mem = pigu.memory.upsert(
                scope="project",
                directory=str(ws_dir),
                title="Python Policy",
                content="Prefer stdlib over heavy deps.",
                category="convention",
            )
            mem_id = str(mem.get("id", ""))
            self.assertTrue(mem_id.startswith("mem_"))
            snap = pigu.memory.snapshot(directory=str(ws_dir))
            self.assertIsInstance(snap.get("items"), list)
            pigu.memory.toggle(mem_id, enabled=False)
            self.assertTrue(pigu.memory.remove(mem_id))

            skill_dir = ws_dir / ".agents" / "skills" / "py-audit"
            skill_dir.mkdir(parents=True, exist_ok=True)
            (skill_dir / "SKILL.md").write_text(
                "---\nname: py-audit\ndescription: Audit Python packages\n---\nVerify all tests pass.\n",
                encoding="utf-8",
            )
            skills = pigu.skills.list(str(ws_dir))
            self.assertTrue(any(s.get("name") == "py-audit" for s in skills))
            pigu.skills.attach(session["id"], name="py-audit", text="Verify all tests pass.")

            mcp_res = pigu.mcp.resources()
            self.assertIn("resources", mcp_res)
            self.assertIn("templates", mcp_res)

            self.assertIsInstance(pigu.swarm.snapshot(session["id"]), dict)
            self.assertIsInstance(pigu.subagent.snapshot(), dict)

            pigu.fs.write("py_note.txt", "pigu-python-harness-ok")
            read_back = pigu.fs.read("py_note.txt")
            self.assertIn("pigu-python-harness-ok", read_back)
            self.assertTrue(any(f.get("path") == "py_note.txt" for f in pigu.fs.list()))

            pigu.vcs.init()
            self.assertIsInstance(pigu.vcs.status(), list)
            self.assertIsInstance(pigu.websearch.providers(), list)

            forked = pigu.sessions.fork(session["id"])
            self.assertNotEqual(forked["id"], session["id"])
            btw = pigu.sessions.generate(session["id"], "Say hello")
            self.assertIsInstance(btw.get("text"), str)

    def test_stdio_rpc_decorator_tool_roundtrip(self) -> None:
        data_dir = self.tmp_dir / "rpc-data"
        ws_dir = self.tmp_dir / "rpc-ws"
        data_dir.mkdir(parents=True, exist_ok=True)
        ws_dir.mkdir(parents=True, exist_ok=True)

        with PiguRpc.spawn(
            bin=self.pigu_bin,
            directory=str(ws_dir),
            data_dir=str(data_dir),
            config_dir=str(self.config_dir),
            auto_approve=True,
        ) as rpc:
            self.assertTrue(rpc.ping())
            rpc.agents.register(
                id="py-rpc-agent",
                name="Python RPC Agent",
                prompt="Python Persona over stdio RPC.",
            )

            called: List[str] = []

            @rpc.tool(
                name="py_lookup",
                description="Look up SKU over stdio JSON-RPC",
                parameters={
                    "type": "object",
                    "properties": {"sku": {"type": "string"}},
                    "required": ["sku"],
                },
            )
            def py_lookup_rpc(args: Dict[str, Any]) -> Dict[str, Any]:
                sku = str(args.get("sku", ""))
                called.append(sku)
                return {"sku": sku, "stock": 88, "transport": "py-stdio-rpc"}

            session = rpc.sessions.create(
                agent="py-rpc-agent",
                directory=str(ws_dir),
                model={"providerID": "mockllm", "id": "mock-chat"},
            )
            res = rpc.sessions.ask(session["id"], "Check SKU-900 via RPC")
            self.assertEqual(res["outcome"], "succeeded")
            self.assertEqual(called, ["SKU-900"])
            self.assertIn("py-stdio-rpc", res["text"])
            self.assertIn("hasPersona=True", res["text"])


if __name__ == "__main__":
    unittest.main()
