"""End-to-end tests for zero-dependency Python pigu-sdk driving the real Rust `pigu` binary."""

from __future__ import annotations

import hashlib
import http.server
import json
import os
import platform
import shutil
import sys
import tarfile
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any, Dict, List

SDK_ROOT = Path(__file__).resolve().parents[1]
REPO_ROOT = Path(__file__).resolve().parents[3]
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from pigu_sdk import (  # noqa: E402
    Pigu,
    PiguRpc,
    PiguRpcError,
    attachment_from_file,
    ensure_pigu_binary,
)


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
                    resp_fmt = body.get("response_format")
                    is_json_fmt = isinstance(resp_fmt, dict) and resp_fmt.get("type") in ("json_object", "json_schema")
                    tool_names = [
                        t["function"].get("name", "")
                        for t in tools
                        if isinstance(t, dict) and isinstance(t.get("function"), dict)
                    ]
                    has_image = any(
                        m.get("role") == "user"
                        and isinstance(m.get("content"), list)
                        and any(isinstance(p, dict) and p.get("type") == "image_url" for p in m["content"])
                        for m in messages
                    )
                    if is_json_fmt:
                        reply = json.dumps(
                            {
                                "ok": True,
                                "hasBash": "bash" in tool_names,
                                "hasImage": has_image,
                                "hasAliceMem": "PY-ALICE-MEM" in sys_text,
                                "hasBobMem": "PY-BOB-MEM" in sys_text,
                            }
                        )
                    else:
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
                            "usage": {"prompt_tokens": 90, "completion_tokens": 25, "total_tokens": 115},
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

    def test_v13_inline_providers_sandbox_namespaces_hooks_usage_and_binary_download(self) -> None:
        empty_cfg = self.tmp_dir / "v13-empty-cfg"
        data_dir = self.tmp_dir / "v13-data"
        ws_dir = self.tmp_dir / "v13-ws"
        for d in (empty_cfg, data_dir, ws_dir):
            d.mkdir(parents=True, exist_ok=True)

        hook_log: List[str] = []

        def before_prompt(sid: str, payload: Dict[str, Any]) -> Dict[str, Any]:
            if "BLOCK_ME" in str(payload.get("text", "")):
                raise ValueError("Blocked by Python before_prompt hook")
            hook_log.append("before")
            return payload

        def after_turn(result: Dict[str, Any]) -> None:
            hook_log.append(f"after:{result['usage']['total']}")

        with Pigu.spawn(
            bin=self.pigu_bin,
            directory=str(ws_dir),
            data_dir=str(data_dir),
            config_dir=str(empty_cfg),
            tool_profile="chat",
            auto_approve=True,
            providers=[
                {
                    "id": "py-inline",
                    "protocol": "openai-chat",
                    "apiKey": "py-inline-key",
                    "baseUrl": self.mock.base_url,
                    "models": ["py-chat"],
                    "defaultModel": "py-chat",
                }
            ],
            before_prompt=before_prompt,
            after_turn=after_turn,
        ) as pigu:
            self.assertTrue(any(p["id"] == "py-inline" for p in pigu.providers()))
            pigu.memory.upsert(scope="global", namespace="py_alice", title="Alice", content="PY-ALICE-MEM")
            pigu.memory.upsert(scope="global", namespace="py_bob", title="Bob", content="PY-BOB-MEM")

            s_alice = pigu.sessions.create(
                namespace="py_alice",
                tool_profile="full",
                model={"providerID": "py-inline", "id": "py-chat"},
            )
            s_bob = pigu.sessions.create(
                namespace="py_bob",
                model={"providerID": "py-inline", "id": "py-chat"},
            )
            self.assertEqual([s["id"] for s in pigu.sessions.list(namespace="py_alice")], [s_alice["id"]])
            self.assertEqual([s["id"] for s in pigu.sessions.list(namespace="py_bob")], [s_bob["id"]])

            with self.assertRaises(ValueError):
                pigu.sessions.ask(s_alice["id"], "Please BLOCK_ME now")

            png_path = ws_dir / "tiny.png"
            png_path.write_bytes(
                b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89"
                b"\x00\x00\x00\nIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82"
            )
            att = attachment_from_file(png_path)
            self.assertEqual(att["mime"], "image/png")

            res = pigu.sessions.ask(
                s_alice["id"],
                "Return JSON audit",
                files=[att],
                reasoning_effort="low",
                response_format={"type": "json_object"},
            )
            self.assertEqual(res["outcome"], "succeeded")
            self.assertEqual(res["usage"]["input"], 90)
            self.assertEqual(res["usage"]["output"], 25)
            self.assertEqual(res["usage"]["total"], 115)
            parsed = res["json"]
            self.assertIsInstance(parsed, dict)
            self.assertTrue(parsed["ok"])
            self.assertFalse(parsed["hasBash"])
            self.assertTrue(parsed["hasImage"])
            self.assertTrue(parsed["hasAliceMem"])
            self.assertFalse(parsed["hasBobMem"])
            self.assertEqual(hook_log, ["before", "after:115"])

        # RPC parity under chat sandbox
        rpc_data = self.tmp_dir / "v13-rpc-data"
        rpc_data.mkdir(parents=True, exist_ok=True)
        with PiguRpc.spawn(
            bin=self.pigu_bin,
            directory=str(ws_dir),
            data_dir=str(rpc_data),
            config_dir=str(empty_cfg),
            tool_profile="chat",
            namespace="py_rpc_ns",
            auto_approve=True,
            providers=[
                {
                    "id": "rpc-py-inline",
                    "protocol": "openai-chat",
                    "apiKey": "k",
                    "baseUrl": self.mock.base_url,
                    "models": ["m"],
                }
            ],
        ) as rpc:
            rpc.memory.upsert(scope="global", namespace="py_rpc_ns", title="RPC", content="isolated")
            snap = rpc.memory.snapshot(namespace="py_rpc_ns")
            self.assertEqual(len(snap["items"]), 1)
            with self.assertRaises(PiguRpcError):
                rpc.fs.list()

        # Verify ensure_pigu_binary SHA-256 validation (POSIX tar.gz)
        if os.name != "nt":
            dl_dir = self.tmp_dir / "dl"
            stage_bin = dl_dir / "stage" / "bin"
            cache_dir = dl_dir / "cache"
            stage_bin.mkdir(parents=True, exist_ok=True)
            cache_dir.mkdir(parents=True, exist_ok=True)
            (stage_bin / "pigu").write_text("#!/bin/sh\necho py-dl-ok\n", encoding="utf-8")
            arch = "arm64" if platform.machine().lower() in ("arm64", "aarch64") else "x64"
            os_slug = "darwin" if platform.system().lower() == "darwin" else "linux"
            asset_name = f"pigu-cli-{os_slug}-{arch}.tar.gz"
            archive_path = dl_dir / asset_name
            with tarfile.open(archive_path, "w:gz") as tf:
                tf.add(stage_bin / "pigu", arcname="bin/pigu")
            archive_bytes = archive_path.read_bytes()
            sha = hashlib.sha256(archive_bytes).hexdigest()
            serve_bad = [False]

            class DlHandler(http.server.BaseHTTPRequestHandler):
                def log_message(self, format: str, *args: Any) -> None:
                    return

                def do_GET(self) -> None:
                    if self.path == f"/{asset_name}":
                        self.send_response(200)
                        self.end_headers()
                        self.wfile.write(archive_bytes)
                    elif self.path == "/SHA256SUMS.txt":
                        digest = ("0" * 64) if serve_bad[0] else sha
                        self.send_response(200)
                        self.end_headers()
                        self.wfile.write(f"{digest}  {asset_name}\n".encode("utf-8"))
                    else:
                        self.send_response(404)
                        self.end_headers()

            dl_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), DlHandler)
            threading.Thread(target=dl_srv.serve_forever, daemon=True).start()
            try:
                base = f"http://127.0.0.1:{dl_srv.server_port}"
                bin_path = ensure_pigu_binary(version="1.3.0-py", download_base_url=base, cache_dir=cache_dir)
                self.assertTrue(Path(bin_path).is_file())
                self.assertIn("py-dl-ok", Path(bin_path).read_text(encoding="utf-8"))

                serve_bad[0] = True
                with self.assertRaises(RuntimeError):
                    ensure_pigu_binary(version="1.3.0-bad", download_base_url=base, cache_dir=cache_dir)
            finally:
                dl_srv.shutdown()
                dl_srv.server_close()


if __name__ == "__main__":
    unittest.main()
