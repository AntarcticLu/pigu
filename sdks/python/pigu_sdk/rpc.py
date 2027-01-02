"""Zero-port stdio JSON-RPC 2.0 client for `pigu rpc` (Python stdlib only)."""

from __future__ import annotations

import json
import os
import queue
import subprocess
import threading
from typing import Any, Callable, Dict, Iterator, List, Optional, Sequence, Union

from .binary import resolve_pigu_binary
from .client import _add_usage, _empty_usage, _map_stream_event, _try_parse_json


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
        namespace: Optional[str] = None,
        tool_profile: Optional[str] = None,
        allowed_tools: Optional[Sequence[str]] = None,
        disabled_tools: Optional[Sequence[str]] = None,
        response_format: Optional[Dict[str, Any]] = None,
        directory: Optional[str] = None,
        title: Optional[str] = None,
        agent: Optional[str] = None,
        model: Optional[Dict[str, Any]] = None,
        system: Optional[str] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {}
        if id is not None:
            params["id"] = id
        if namespace is not None:
            params["namespace"] = namespace
        if tool_profile is not None:
            params["toolProfile"] = tool_profile
        if allowed_tools is not None:
            params["allowedTools"] = list(allowed_tools)
        if disabled_tools is not None:
            params["disabledTools"] = list(disabled_tools)
        if response_format is not None:
            params["responseFormat"] = response_format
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
        if metadata is not None:
            params["metadata"] = metadata
        return self._rpc.call("session.create", params)["session"]

    def get(self, session_id: str) -> Dict[str, Any]:
        return self._rpc.call("session.get", {"sessionID": session_id})["session"]

    def list(
        self,
        *,
        limit: int = 100,
        namespace: Optional[str] = None,
        search: Optional[str] = None,
        directory: Optional[str] = None,
    ) -> List[Dict[str, Any]]:
        params: Dict[str, Any] = {"limit": limit}
        if namespace is not None:
            params["namespace"] = namespace
        if search is not None:
            params["search"] = search
        if directory is not None:
            params["directory"] = directory
        return self._rpc.call("session.list", params)["sessions"]

    def messages(self, session_id: str, *, limit: int = 200) -> List[Dict[str, Any]]:
        return self._rpc.call("session.messages", {"sessionID": session_id, "limit": limit})["messages"]

    def prompt(
        self,
        session_id: str,
        text: str,
        *,
        files: Optional[List[Dict[str, Any]]] = None,
        skills: Optional[List[Dict[str, Any]]] = None,
        reasoning_effort: Optional[str] = None,
        response_format: Optional[Dict[str, Any]] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {"sessionID": session_id, "text": text}
        if files:
            params["files"] = files
        if skills:
            params["skills"] = skills
        if reasoning_effort is not None:
            params["reasoningEffort"] = reasoning_effort
        if response_format is not None:
            params["responseFormat"] = response_format
        if metadata is not None:
            params["metadata"] = metadata
        if self._rpc._before_prompt is not None:
            modified = self._rpc._before_prompt(session_id, params)
            if isinstance(modified, dict):
                params = modified
                params["sessionID"] = session_id
        return self._rpc.call("session.prompt", params)

    def wait(self, session_id: str) -> None:
        self._rpc.call("session.wait", {"sessionID": session_id})

    def interrupt(self, session_id: str) -> None:
        self._rpc.call("session.interrupt", {"sessionID": session_id})

    def fork(self, session_id: str, *, before: Optional[str] = None) -> Dict[str, Any]:
        params: Dict[str, Any] = {"sessionID": session_id}
        if before:
            params["before"] = before
        return self._rpc.call("session.fork", params)["session"]

    def revert_stage(self, session_id: str, message_id: str, *, files: bool = True) -> Dict[str, Any]:
        return self._rpc.call("session.revert_stage", {"sessionID": session_id, "messageID": message_id, "files": files})["revert"]

    def revert_clear(self, session_id: str) -> None:
        self._rpc.call("session.revert_clear", {"sessionID": session_id})

    def revert_commit(self, session_id: str) -> None:
        self._rpc.call("session.revert_commit", {"sessionID": session_id})

    def generate(self, session_id: str, prompt: str, *, system: Optional[str] = None) -> str:
        params: Dict[str, Any] = {"sessionID": session_id, "prompt": prompt}
        if system is not None:
            params["system"] = system
        return str(self._rpc.call("session.generate", params).get("text", ""))

    def move(self, session_id: str, directory: str) -> Dict[str, Any]:
        return self._rpc.call("session.move", {"sessionID": session_id, "directory": directory})["session"]

    def stream(
        self,
        session_id: str,
        text: str,
        *,
        files: Optional[List[Dict[str, Any]]] = None,
        skills: Optional[List[Dict[str, Any]]] = None,
        reasoning_effort: Optional[str] = None,
        response_format: Optional[Dict[str, Any]] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ) -> Iterator[Dict[str, Any]]:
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
            self.prompt(
                session_id,
                text,
                files=files,
                skills=skills,
                reasoning_effort=reasoning_effort,
                response_format=response_format,
                metadata=metadata,
            )
            while True:
                item = ev_queue.get()
                if item is None:
                    break
                yield item
        finally:
            with self._rpc._lock:
                if listener in self._rpc._event_listeners:
                    self._rpc._event_listeners.remove(listener)

    def ask(
        self,
        session_id: str,
        text: str,
        *,
        files: Optional[List[Dict[str, Any]]] = None,
        skills: Optional[List[Dict[str, Any]]] = None,
        reasoning_effort: Optional[str] = None,
        response_format: Optional[Dict[str, Any]] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        chunks: List[str] = []
        reasoning_chunks: List[str] = []
        tool_calls: Dict[str, Dict[str, Any]] = {}
        anon_tools: List[Dict[str, Any]] = []
        usage = _empty_usage()
        outcome = "succeeded"
        error_msg: Optional[str] = None

        for item in self.stream(
            session_id,
            text,
            files=files,
            skills=skills,
            reasoning_effort=reasoning_effort,
            response_format=response_format,
            metadata=metadata,
        ):
            kind = item["type"]
            if kind == "text":
                chunks.append(item["delta"])
            elif kind == "reasoning":
                reasoning_chunks.append(item["delta"])
            elif kind == "usage" and isinstance(item.get("usage"), dict):
                usage = _add_usage(usage, item["usage"])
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
            elif kind == "completed":
                u = item.get("usage")
                if isinstance(u, dict) and u.get("total", 0) > 0:
                    usage = u
            elif kind == "failed":
                outcome = "failed"
                error_msg = item.get("message")
                u = item.get("usage")
                if isinstance(u, dict) and u.get("total", 0) > 0:
                    usage = u
            elif kind == "interrupted":
                outcome = "interrupted"
                u = item.get("usage")
                if isinstance(u, dict) and u.get("total", 0) > 0:
                    usage = u

        final_text = "".join(chunks)
        result: Dict[str, Any] = {
            "sessionID": session_id,
            "text": final_text,
            "reasoning": "".join(reasoning_chunks),
            "toolCalls": list(tool_calls.values()) + anon_tools,
            "usage": usage,
            "json": _try_parse_json(final_text),
            "outcome": outcome,
            "error": error_msg,
        }
        if self._rpc._after_turn is not None:
            self._rpc._after_turn(result)
        return result


class _RpcMemoryNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def snapshot(
        self,
        *,
        scope: Optional[str] = None,
        directory: Optional[str] = None,
        namespace: Optional[str] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {}
        if scope is not None:
            params["scope"] = scope
        if directory is not None:
            params["directory"] = directory
        if namespace is not None:
            params["namespace"] = namespace
        return self._rpc.call("memory.snapshot", params)

    def upsert(
        self,
        *,
        scope: str,
        title: str,
        content: str,
        id: Optional[str] = None,
        directory: Optional[str] = None,
        category: Optional[str] = None,
        tags: Optional[List[str]] = None,
        enabled: Optional[bool] = None,
        pinned: Optional[bool] = None,
        namespace: Optional[str] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {"scope": scope, "title": title, "content": content}
        if id is not None:
            params["id"] = id
        if directory is not None:
            params["directory"] = directory
        if category is not None:
            params["category"] = category
        if tags is not None:
            params["tags"] = tags
        if enabled is not None:
            params["enabled"] = enabled
        if pinned is not None:
            params["pinned"] = pinned
        if namespace is not None:
            params["namespace"] = namespace
        return self._rpc.call("memory.upsert", params)

    def toggle(
        self,
        id: str,
        *,
        enabled: Optional[bool] = None,
        pinned: Optional[bool] = None,
        namespace: Optional[str] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {"id": id}
        if enabled is not None:
            params["enabled"] = enabled
        if pinned is not None:
            params["pinned"] = pinned
        if namespace is not None:
            params["namespace"] = namespace
        return self._rpc.call("memory.toggle", params)

    def remove(self, id: str, *, namespace: Optional[str] = None) -> bool:
        params: Dict[str, Any] = {"id": id}
        if namespace is not None:
            params["namespace"] = namespace
        return bool(self._rpc.call("memory.remove", params).get("removed"))


class _RpcMcpNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def list(self) -> List[Dict[str, Any]]:
        return self._rpc.call("mcp.list", {})["servers"]

    def add(self, name: str, config: Dict[str, Any]) -> Dict[str, Any]:
        return self._rpc.call("mcp.add", {"name": name, "config": config})

    def remove(self, name: str) -> None:
        self._rpc.call("mcp.remove", {"name": name})

    def connect(self, name: str) -> None:
        self._rpc.call("mcp.connect", {"name": name})

    def disconnect(self, name: str) -> None:
        self._rpc.call("mcp.disconnect", {"name": name})

    def resources(self) -> Dict[str, Any]:
        return self._rpc.call("mcp.resources", {})


class _RpcConfigNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def get(self) -> Dict[str, Any]:
        return self._rpc.call("config.get", {})

    def update(self, patch: Dict[str, Any]) -> Dict[str, Any]:
        return self._rpc.call("config.update", {"patch": patch})


class _RpcFsNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def list(self, path: Optional[str] = None) -> List[Dict[str, Any]]:
        return self._rpc.call("fs.list", {"path": path} if path else {})["entries"]

    def find(self, query: str, kind: Optional[str] = None) -> List[Dict[str, Any]]:
        params: Dict[str, Any] = {"query": query}
        if kind:
            params["type"] = kind
        return self._rpc.call("fs.find", params)["entries"]

    def read(self, path: str) -> str:
        return str(self._rpc.call("fs.read", {"path": path})["content"])

    def write(self, path: str, content: str) -> Dict[str, Any]:
        return self._rpc.call("fs.write", {"path": path, "content": content})


class _RpcVcsNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def status(self) -> List[Dict[str, Any]]:
        return self._rpc.call("vcs.status", {})["files"]

    def branches(self) -> List[str]:
        return self._rpc.call("vcs.branches", {})["branches"]

    def diff(self) -> List[Dict[str, Any]]:
        return self._rpc.call("vcs.diff", {})["files"]


class _RpcWebsearchNamespace:
    def __init__(self, rpc: "PiguRpc") -> None:
        self._rpc = rpc

    def providers(self) -> List[Dict[str, Any]]:
        return self._rpc.call("websearch.providers", {})["providers"]

    def search(self, query: str, *, limit: Optional[int] = None) -> Dict[str, Any]:
        params: Dict[str, Any] = {"query": query}
        if limit is not None:
            params["limit"] = limit
        return self._rpc.call("websearch.search", params)


class PiguRpc:
    """Zero-port stdio JSON-RPC 2.0 client communicating directly with `pigu rpc`."""

    def __init__(
        self,
        proc: subprocess.Popen[str],
        request_timeout: float = 120.0,
        *,
        before_prompt: Optional[Callable[[str, Dict[str, Any]], Optional[Dict[str, Any]]]] = None,
        after_turn: Optional[Callable[[Dict[str, Any]], None]] = None,
        on_tool_call: Optional[Callable[[Dict[str, Any]], None]] = None,
    ) -> None:
        self._proc = proc
        self._request_timeout = request_timeout
        self._before_prompt = before_prompt
        self._after_turn = after_turn
        self._on_tool_call = on_tool_call
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()
        self._next_id = 1
        self._pending: Dict[int, tuple[threading.Event, List[Any]]] = {}
        self._tool_handlers: Dict[str, Callable[[Any], Any]] = {}
        self._event_listeners: List[Callable[[Dict[str, Any]], None]] = []
        self._subscribed = False
        self._closed = False
        self._stderr_lines: List[str] = []

        self.config = _RpcConfigNamespace(self)
        self.agents = _RpcAgentsNamespace(self)
        self.tools = _RpcToolsNamespace(self)
        self.sessions = _RpcSessionsNamespace(self)
        self.memory = _RpcMemoryNamespace(self)
        self.mcp = _RpcMcpNamespace(self)
        self.fs = _RpcFsNamespace(self)
        self.vcs = _RpcVcsNamespace(self)
        self.websearch = _RpcWebsearchNamespace(self)

        threading.Thread(target=self._read_stdout, daemon=True).start()
        threading.Thread(target=self._drain_stderr, daemon=True).start()

    @classmethod
    def spawn(
        cls,
        *,
        bin: Optional[str] = None,
        auto_download: bool = False,
        download_base_url: Optional[str] = None,
        version: Optional[str] = None,
        directory: Optional[str] = None,
        data_dir: Optional[str] = None,
        config_dir: Optional[str] = None,
        tool_profile: Optional[str] = None,
        namespace: Optional[str] = None,
        providers: Optional[Sequence[Dict[str, Any]]] = None,
        before_prompt: Optional[Callable[[str, Dict[str, Any]], Optional[Dict[str, Any]]]] = None,
        after_turn: Optional[Callable[[Dict[str, Any]], None]] = None,
        on_tool_call: Optional[Callable[[Dict[str, Any]], None]] = None,
        auto_approve: bool = False,
        env: Optional[Dict[str, str]] = None,
        request_timeout: float = 120.0,
    ) -> "PiguRpc":
        executable = resolve_pigu_binary(
            bin=bin,
            auto_download=auto_download,
            version=version,
            download_base_url=download_base_url,
        )
        args = [executable, "rpc"]
        if directory:
            args.extend(["--dir", directory])
        if data_dir:
            args.extend(["--data-dir", data_dir])
        if config_dir:
            args.extend(["--config-dir", config_dir])
        if auto_approve:
            args.append("--auto-approve")
        if tool_profile:
            args.extend(["--tool-profile", tool_profile])
        if namespace:
            args.extend(["--namespace", namespace])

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
        client = cls(
            proc,
            request_timeout=request_timeout,
            before_prompt=before_prompt,
            after_turn=after_turn,
            on_tool_call=on_tool_call,
        )
        client.initialize()
        if providers:
            try:
                for prov in providers:
                    client.call("provider.configure", prov)
            except Exception:
                client.close()
                raise
        return client

    def configure_provider(
        self,
        *,
        id: str,
        api_key: str,
        base_url: Optional[str] = None,
        protocol: Optional[str] = None,
        name: Optional[str] = None,
        proxy: Optional[str] = None,
        models: Optional[Sequence[str]] = None,
        default_model: Optional[str] = None,
    ) -> Dict[str, Any]:
        params: Dict[str, Any] = {"id": id, "apiKey": api_key}
        if base_url is not None:
            params["baseUrl"] = base_url
        if protocol is not None:
            params["protocol"] = protocol
        if name is not None:
            params["name"] = name
        if proxy is not None:
            params["proxy"] = proxy
        if models is not None:
            params["models"] = list(models)
        if default_model is not None:
            params["defaultModel"] = default_model
        return self.call("provider.configure", params)["provider"]

    def remove_provider(self, provider_id: str) -> bool:
        return bool(self.call("provider.remove", {"id": provider_id}).get("removed"))

    def list_skills(self, directory: Optional[str] = None) -> List[Dict[str, Any]]:
        return self.call("skill.list", {"directory": directory} if directory else {})["skills"]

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
            if self._on_tool_call is not None:
                self._on_tool_call(data)
            result = handler(data.get("input"))
            self.call("tool.reply", {"callID": call_id, "output": "OK" if result is None else result})
        except Exception as exc:
            try:
                self.call("tool.reply", {"callID": call_id, "error": str(exc)})
            except Exception:
                pass
