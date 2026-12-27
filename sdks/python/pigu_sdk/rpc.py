"""Zero-port stdio JSON-RPC 2.0 client for `pigu rpc` (Python stdlib only)."""

from __future__ import annotations

import json
import os
import queue
import subprocess
import threading
from typing import Any, Callable, Dict, Iterator, List, Optional, Union

from .client import _map_stream_event


class PiguRpcError(RuntimeError):
    """Raised when `pigu rpc` returns a JSON-RPC error object."""

    def __init__(self, code: int, message: str) -> None:
        super().__init__(message)
        self.code = code


class _RpcAgentsNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def list(self) -> List[Dict[str, Any]]:
        return self._rpc.call("agent.list")["agents"]

    def get(self, agent_id: str) -> Dict[str, Any]:
        return self._rpc.call("agent.get", {"id": agent_id})["agent"]

    def register(
        self,
        *,
        id: str,
        name: str,
        prompt: Optional[str] = None,
        description: Optional[str] = None,
        mode: str = "primary",
        hidden: bool = False,
        model: Optional[Dict[str, Any]] = None,
        steps: Optional[int] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {"id": id, "name": name, "mode": mode, "hidden": hidden}
        if prompt is not None:
            params["prompt"] = prompt
        if description is not None:
            params["description"] = description
        if model is not None:
            params["model"] = model
        if steps is not None:
            params["steps"] = steps
        return self._rpc.call("agent.register", params)["agent"]

    def remove(self, agent_id: str) -> None:
        self._rpc.call("agent.remove", {"id": agent_id})


class _RpcToolsNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def list(self) -> List[Dict[str, Any]]:
        return self._rpc.call("tool.list")["tools"]

    def register(
        self,
        *,
        name: str,
        description: str,
        handler: Callable[[Any], Any],
        parameters: Optional[Dict[str, Any]] = None,
        session_id: Optional[str] = None,
        timeout_ms: Optional[int] = None,
    ) -> Dict[str, Any]:
        self._rpc._ensure_subscribed()
        with self._rpc._lock:
            self._rpc._tool_handlers[name] = handler
        params: Dict[str, Any] = {
            "name": name,
            "description": description,
            "parameters": parameters or {"type": "object", "properties": {}},
        }
        if session_id is not None:
            params["sessionID"] = session_id
        if timeout_ms is not None:
            params["timeoutMs"] = timeout_ms
        return self._rpc.call("tool.register", params)["tool"]

    def unregister(self, name: str) -> None:
        with self._rpc._lock:
            self._rpc._tool_handlers.pop(name, None)
        self._rpc.call("tool.unregister", {"name": name})


class _RpcSessionsNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def create(
        self,
        *,
        id: Optional[str] = None,
        directory: Optional[str] = None,
        title: Optional[str] = None,
        agent: Optional[str] = None,
        model: Optional[Dict[str, Any]] = None,
        system: Optional[str] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {}
        if id is not None:
            params["id"] = id
        if directory is not None:
            params["location"] = {"directory": directory}
        if title is not None:
            params["title"] = title
        if agent is not None:
            params["agent"] = agent
        if model is not None:
            params["model"] = model
        if system is not None:
            params["system"] = system
        return self._rpc.call("session.create", params)["session"]

    def get(self, session_id: str) -> Dict[str, Any]:
        return self._rpc.call("session.get", {"sessionID": session_id})["session"]

    def list(self, *, limit: int = 100) -> List[Dict[str, Any]]:
        return self._rpc.call("session.list", {"limit": limit})["sessions"]

    def messages(self, session_id: str, *, limit: int = 200) -> List[Dict[str, Any]]:
        return self._rpc.call("session.messages", {"sessionID": session_id, "limit": limit})["messages"]

    def prompt(self, session_id: str, text: str) -> Dict[str, Any]:
        return self._rpc.call("session.prompt", {"sessionID": session_id, "text": text})

    def wait(self, session_id: str) -> None:
        self._rpc.call("session.wait", {"sessionID": session_id})

    def interrupt(self, session_id: str) -> None:
        self._rpc.call("session.interrupt", {"sessionID": session_id})

    def stream(self, session_id: str, text: str) -> Iterator[Dict[str, Any]]:
        self._rpc._ensure_subscribed()
        ev_queue: queue.Queue[Optional[Dict[str, Any]]] = queue.Queue()

        def listener(event: Dict[str, Any]) -> None:
            data = event.get("data")
            if not isinstance(data, dict) or data.get("sessionID") != session_id:
                return
            mapped = _map_stream_event(session_id, event)
            ev_queue.put(mapped)
            if mapped["type"] in ("completed", "failed", "interrupted"):
                ev_queue.put(None)

        with self._rpc._lock:
            self._rpc._event_listeners.append(listener)
        try:
            self.prompt(session_id, text)
            while True:
                item = ev_queue.get()
                if item is None:
                    break
                yield item
        finally:
            with self._rpc._lock:
                if listener in self._rpc._event_listeners:
                    self._rpc._event_listeners.remove(listener)

    def ask(self, session_id: str, text: str) -> Dict[str, Any]:
        chunks: List[str] = []
        reasoning_chunks: List[str] = []
        tool_calls: Dict[str, Dict[str, Any]] = {}
        anon_tools: List[Dict[str, Any]] = []
        outcome = "succeeded"
        error_msg: Optional[str] = None

        for item in self.stream(session_id, text):
            kind = item["type"]
            if kind == "text":
                chunks.append(item["delta"])
            elif kind == "reasoning":
                reasoning_chunks.append(item["delta"])
            elif kind == "tool_called":
                rec = {"callID": item.get("callID"), "name": item.get("name"), "input": item.get("input")}
                if rec["callID"]:
                    tool_calls[str(rec["callID"])] = rec
                else:
                    anon_tools.append(rec)
            elif kind == "tool_success":
                cid = item.get("callID")
                if cid and str(cid) in tool_calls:
                    tool_calls[str(cid)]["output"] = item.get("output")
            elif kind == "tool_failed":
                cid = item.get("callID")
                if cid and str(cid) in tool_calls:
                    tool_calls[str(cid)]["error"] = item.get("error")
            elif kind == "failed":
                outcome = "failed"
                error_msg = item.get("message")
            elif kind == "interrupted":
                outcome = "interrupted"

        return {
            "sessionID": session_id,
            "text": "".join(chunks),
            "reasoning": "".join(reasoning_chunks),
            "toolCalls": list(tool_calls.values()) + anon_tools,
            "outcome": outcome,
            "error": error_msg,
        }


class PiguRpc:
    """Zero-port stdio JSON-RPC 2.0 client communicating directly with `pigu rpc`."""

    def __init__(self, proc: subprocess.Popen[str], request_timeout: float = 120.0) -> None:
        self._proc = proc
        self._request_timeout = request_timeout
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()
        self._next_id = 1
        self._pending: Dict[int, tuple[threading.Event, List[Any]]] = {}
        self._tool_handlers: Dict[str, Callable[[Any], Any]] = {}
        self._event_listeners: List[Callable[[Dict[str, Any]], None]] = []
        self._subscribed = False
        self._closed = False
        self._stderr_lines: List[str] = []

        self.agents = _RpcAgentsNamespace(self)
        self.tools = _RpcToolsNamespace(self)
        self.sessions = _RpcSessionsNamespace(self)

        threading.Thread(target=self._read_stdout, daemon=True).start()
        threading.Thread(target=self._drain_stderr, daemon=True).start()

    @classmethod
    def spawn(
        cls,
        *,
        bin: Optional[str] = None,
        directory: Optional[str] = None,
        data_dir: Optional[str] = None,
        config_dir: Optional[str] = None,
        auto_approve: bool = False,
        env: Optional[Dict[str, str]] = None,
        request_timeout: float = 120.0,
    ) -> "PiguRpc":
        executable = bin or os.environ.get("PIGU_BIN") or "pigu"
        args = [executable, "rpc"]
        if directory:
            args.extend(["--dir", directory])
        if data_dir:
            args.extend(["--data-dir", data_dir])
        if auto_approve:
            args.append("--auto-approve")

        child_env = os.environ.copy()
        if config_dir:
            child_env["PIGU_CONFIG_DIR"] = config_dir
        if env:
            child_env.update(env)

        proc = subprocess.Popen(
            args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
            cwd=directory,
            env=child_env,
        )
        client = cls(proc, request_timeout=request_timeout)
        client.initialize()
        return client

    def __enter__(self) -> "PiguRpc":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()

    def tool(
        self,
        name: str,
        description: str,
        parameters: Optional[Dict[str, Any]] = None,
        *,
        session_id: Optional[str] = None,
        timeout_ms: Optional[int] = None,
    ) -> Callable[[Callable[[Any], Any]], Callable[[Any], Any]]:
        """Decorator registering a Python function as an RPC callback tool."""

        def decorator(fn: Callable[[Any], Any]) -> Callable[[Any], Any]:
            self.tools.register(
                name=name,
                description=description,
                handler=fn,
                parameters=parameters,
                session_id=session_id,
                timeout_ms=timeout_ms,
            )
            return fn

        return decorator

    def initialize(self) -> Dict[str, Any]:
        return self.call("initialize", {})

    def ping(self) -> bool:
        return bool(self.call("ping", {}).get("ok"))

    def call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        if self._closed or self._proc.stdin is None:
            raise RuntimeError("pigu rpc process is closed")
        with self._lock:
            req_id = self._next_id
            self._next_id += 1
            ev = threading.Event()
            slot: List[Any] = []
            self._pending[req_id] = (ev, slot)

        frame = json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params or {}})
        with self._write_lock:
            self._proc.stdin.write(frame + "\n")
            self._proc.stdin.flush()

        if not ev.wait(timeout=self._request_timeout):
            with self._lock:
                self._pending.pop(req_id, None)
            raise TimeoutError(f"pigu rpc request `{method}` timed out")

        outcome = slot[0]
        if isinstance(outcome, Exception):
            raise outcome
        return outcome

    def close(self) -> None:
        if self._closed:
            return
        try:
            self.call("shutdown", {})
        except Exception:
            pass
        self._closed = True
        if self._proc.stdin is not None:
            try:
                self._proc.stdin.close()
            except Exception:
                pass
        if self._proc.poll() is None:
            try:
                self._proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                self._proc.kill()
                self._proc.wait(timeout=2.0)
        for stream in (self._proc.stdout, self._proc.stderr):
            if stream is not None:
                try:
                    stream.close()
                except Exception:
                    pass

    def _ensure_subscribed(self) -> None:
        with self._lock:
            if self._subscribed:
                return
            self._subscribed = True
        self.call("events.subscribe", {})

    def _drain_stderr(self) -> None:
        if self._proc.stderr is None:
            return
        for line in self._proc.stderr:
            self._stderr_lines.append(line)
            if len(self._stderr_lines) > 50:
                del self._stderr_lines[0]

    def _read_stdout(self) -> None:
        assert self._proc.stdout is not None
        for line in self._proc.stdout:
            trimmed = line.strip()
            if not trimmed:
                continue
            try:
                msg = json.loads(trimmed)
            except Exception:
                continue
            if not isinstance(msg, dict):
                continue

            req_id = msg.get("id")
            if isinstance(req_id, int):
                with self._lock:
                    waiter = self._pending.pop(req_id, None)
                if waiter is not None:
                    ev, slot = waiter
                    if isinstance(msg.get("error"), dict):
                        err = msg["error"]
                        slot.append(PiguRpcError(int(err.get("code", -32000)), str(err.get("message", "RPC error"))))
                    else:
                        slot.append(msg.get("result"))
                    ev.set()
                continue

            if msg.get("method") == "event" and isinstance(msg.get("params"), dict):
                event = msg["params"]
                if event.get("type") == "sdk.tool.requested":
                    data = event.get("data")
                    if isinstance(data, dict):
                        threading.Thread(target=self._handle_tool_call, args=(data,), daemon=True).start()
                with self._lock:
                    listeners = list(self._event_listeners)
                for fn in listeners:
                    try:
                        fn(event)
                    except Exception:
                        pass

        # Unblock any pending requests when stdout closes unexpectedly.
        err_tail = "".join(self._stderr_lines).strip()
        exit_err = RuntimeError(f"pigu rpc stream closed unexpectedly: {err_tail}" if err_tail else "pigu rpc stream closed")
        with self._lock:
            pending_items = list(self._pending.values())
            self._pending.clear()
        for ev, slot in pending_items:
            slot.append(exit_err)
            ev.set()

    def _handle_tool_call(self, data: Dict[str, Any]) -> None:
        call_id = data.get("callID")
        name = data.get("name")
        if not isinstance(call_id, str) or not isinstance(name, str):
            return
        with self._lock:
            handler = self._tool_handlers.get(name)
        if handler is None:
            return
        try:
            result = handler(data.get("input"))
            self.call("tool.reply", {"callID": call_id, "output": "OK" if result is None else result})
        except Exception as exc:
            try:
                self.call("tool.reply", {"callID": call_id, "error": str(exc)})
            except Exception:
                pass
