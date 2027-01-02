"""HTTP + SSE client for Pigu (`pigu serve` / `pigu service`), using Python stdlib only."""

from __future__ import annotations

import base64
import http.client
import json
import os
import re
import secrets
import socket
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, Callable, Dict, Iterator, List, Optional, Sequence, Union

from .binary import attachment_from_file, ensure_pigu_binary, resolve_pigu_binary


class PiguApiError(RuntimeError):
    """Raised when the Pigu HTTP server returns a non-2xx status."""

    def __init__(self, status: int, message: str, body: Any = None) -> None:
        super().__init__(message)
        self.status = status
        self.body = body


def _default_state_dir() -> Path:
    xdg = os.environ.get("XDG_STATE_HOME", "").strip()
    if xdg:
        return Path(xdg) / "pigu"
    return Path.home() / ".local" / "state" / "pigu"


def _read_service_registration(state_dir: Optional[Union[str, Path]] = None) -> Optional[Dict[str, Any]]:
    base = Path(state_dir) if state_dir is not None else _default_state_dir()
    reg_file = base / "service.json"
    if not reg_file.is_file():
        return None
    try:
        parsed = json.loads(reg_file.read_text(encoding="utf-8"))
        if isinstance(parsed, dict) and isinstance(parsed.get("url"), str) and parsed["url"].strip():
            return parsed
    except Exception:
        return None
    return None


def _empty_usage() -> Dict[str, Any]:
    return {
        "input": 0,
        "output": 0,
        "reasoning": 0,
        "cacheRead": 0,
        "cacheWrite": 0,
        "total": 0,
        "cost": 0.0,
    }


def _extract_turn_usage(data: Dict[str, Any]) -> Optional[Dict[str, Any]]:
    tokens = data.get("tokens")
    if not isinstance(tokens, dict):
        return None
    inp = int(tokens.get("input", 0) or 0)
    out = int(tokens.get("output", 0) or 0)
    reas = int(tokens.get("reasoning", 0) or 0)
    cache = tokens.get("cache") if isinstance(tokens.get("cache"), dict) else {}
    cr = int(cache.get("read", 0) or 0)
    cw = int(cache.get("write", 0) or 0)
    cost = float(data.get("cost", 0.0) or 0.0)
    return {
        "input": inp,
        "output": out,
        "reasoning": reas,
        "cacheRead": cr,
        "cacheWrite": cw,
        "total": inp + out + reas + cr + cw,
        "cost": cost,
    }


def _add_usage(a: Dict[str, Any], b: Dict[str, Any]) -> Dict[str, Any]:
    return {
        "input": a["input"] + b["input"],
        "output": a["output"] + b["output"],
        "reasoning": a["reasoning"] + b["reasoning"],
        "cacheRead": a["cacheRead"] + b["cacheRead"],
        "cacheWrite": a["cacheWrite"] + b["cacheWrite"],
        "total": a["total"] + b["total"],
        "cost": a["cost"] + b["cost"],
    }


def _try_parse_json(text: str) -> Any:
    trimmed = text.strip()
    if not trimmed:
        return None
    candidate = trimmed
    if candidate.startswith("```") and candidate.endswith("```"):
        candidate = re.sub(r"^```(?:json)?\s*", "", candidate, flags=re.IGNORECASE)
        candidate = re.sub(r"\s*```$", "", candidate).strip()
    if not (candidate.startswith("{") or candidate.startswith("[")):
        return None
    try:
        return json.loads(candidate)
    except Exception:
        return None


def _map_stream_event(session_id: str, event: Dict[str, Any]) -> Dict[str, Any]:
    ev_type = event.get("type", "")
    data = event.get("data") if isinstance(event.get("data"), dict) else {}
    if ev_type == "session.text.delta":
        return {"type": "text", "delta": str(data.get("delta", "")), "event": event}
    if ev_type == "session.reasoning.delta":
        return {"type": "reasoning", "delta": str(data.get("delta", "")), "event": event}
    if ev_type == "session.tool.called":
        return {
            "type": "tool_called",
            "name": str(data.get("name", "")),
            "callID": data.get("callID") or data.get("id"),
            "input": data.get("input"),
            "event": event,
        }
    if ev_type == "session.tool.success":
        return {
            "type": "tool_success",
            "name": str(data.get("name", "")),
            "callID": data.get("callID") or data.get("id"),
            "output": data.get("output") if "output" in data else data.get("content"),
            "event": event,
        }
    if ev_type == "session.tool.failed":
        err = data.get("error")
        msg = err.get("message") if isinstance(err, dict) else (str(err) if err else None)
        return {
            "type": "tool_failed",
            "name": str(data.get("name", "")),
            "callID": data.get("callID") or data.get("id"),
            "error": msg,
            "event": event,
        }
    if ev_type == "session.step.ended":
        usage = _extract_turn_usage(data)
        if usage is not None:
            return {"type": "usage", "usage": usage, "event": event}
        return {"type": "event", "event": event}
    if ev_type == "permission.asked":
        return {"type": "permission_asked", "request": data, "event": event}
    if ev_type == "session.execution.succeeded":
        return {"type": "completed", "sessionID": session_id, "usage": _extract_turn_usage(data), "event": event}
    if ev_type == "session.execution.failed":
        err = data.get("error")
        msg = err.get("message", "Session execution failed") if isinstance(err, dict) else "Session execution failed"
        return {
            "type": "failed",
            "sessionID": session_id,
            "message": str(msg),
            "usage": _extract_turn_usage(data),
            "event": event,
        }
    if ev_type == "session.execution.interrupted":
        return {"type": "interrupted", "sessionID": session_id, "usage": _extract_turn_usage(data), "event": event}
    return {"type": "event", "event": event}


class _AgentsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/agent")["data"]

    def get(self, agent_id: str) -> Dict[str, Any]:
        return self._client._request("GET", f"/api/agent/{urllib.parse.quote(agent_id, safe='')}")["data"]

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
        temperature: Optional[float] = None,
        steps: Optional[int] = None,
        permissions: Optional[List[Dict[str, Any]]] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {
            "id": id,
            "name": name,
            "mode": mode,
            "hidden": hidden,
        }
        if prompt is not None:
            payload["prompt"] = prompt
        if description is not None:
            payload["description"] = description
        if model is not None:
            payload["model"] = model
        if temperature is not None:
            payload["temperature"] = temperature
        if steps is not None:
            payload["steps"] = steps
        if permissions is not None:
            payload["permissions"] = permissions
        return self._client._request("POST", "/api/agent", payload)["data"]

    def remove(self, agent_id: str) -> None:
        self._client._request("DELETE", f"/api/agent/{urllib.parse.quote(agent_id, safe='')}")


class _ToolsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/sdk/tool")["data"]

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
        self._client._ensure_callback_thread()
        spec: Dict[str, Any] = {
            "name": name,
            "description": description,
            "parameters": parameters or {"type": "object", "properties": {}},
            "ownerID": self._client.owner_id,
        }
        if session_id is not None:
            spec["sessionID"] = session_id
        if timeout_ms is not None:
            spec["timeoutMs"] = timeout_ms
        with self._client._lock:
            self._client._tool_handlers[name] = handler
            self._client._tool_specs[name] = spec
        return self._client._request("POST", "/api/sdk/tool", spec)["data"]

    def unregister(self, name: str) -> None:
        with self._client._lock:
            self._client._tool_handlers.pop(name, None)
            self._client._tool_specs.pop(name, None)
        self._client._request("DELETE", f"/api/sdk/tool/{urllib.parse.quote(name, safe='')}")

    def unregister_all(self) -> List[str]:
        with self._client._lock:
            self._client._tool_handlers.clear()
            self._client._tool_specs.clear()
        q = urllib.parse.urlencode({"ownerID": self._client.owner_id})
        res = self._client._request("DELETE", f"/api/sdk/tool?{q}")
        return res["data"]["removed"]

    def reply(
        self,
        call_id: str,
        *,
        output: Any = None,
        error: Optional[str] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ) -> None:
        payload: Dict[str, Any] = {}
        if output is not None:
            payload["output"] = output
        if error is not None:
            payload["error"] = error
        if metadata is not None:
            payload["metadata"] = metadata
        self._client._request("POST", f"/api/sdk/tool/call/{urllib.parse.quote(call_id, safe='')}/reply", payload)


class _SessionsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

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
        payload: Dict[str, Any] = {}
        if id is not None:
            payload["id"] = id
        if namespace is not None:
            payload["namespace"] = namespace
        if tool_profile is not None:
            payload["toolProfile"] = tool_profile
        if allowed_tools is not None:
            payload["allowedTools"] = list(allowed_tools)
        if disabled_tools is not None:
            payload["disabledTools"] = list(disabled_tools)
        if response_format is not None:
            payload["responseFormat"] = response_format
        if directory is not None:
            payload["location"] = {"directory": directory}
        if title is not None:
            payload["title"] = title
        if agent is not None:
            payload["agent"] = agent
        if model is not None:
            payload["model"] = model
        if system is not None:
            payload["system"] = system
        if metadata is not None:
            payload["metadata"] = metadata
        return self._client._request("POST", "/api/session", payload)["data"]

    def get(self, session_id: str) -> Dict[str, Any]:
        return self._client._request("GET", f"/api/session/{urllib.parse.quote(session_id, safe='')}")["data"]

    def list(
        self,
        *,
        limit: int = 100,
        namespace: Optional[str] = None,
        search: Optional[str] = None,
        directory: Optional[str] = None,
        roots: bool = False,
        archived: bool = False,
    ) -> List[Dict[str, Any]]:
        params: Dict[str, str] = {"limit": str(limit)}
        if namespace:
            params["namespace"] = namespace
        if search:
            params["search"] = search
        if directory:
            params["directory"] = directory
        if roots:
            params["roots"] = "true"
        if archived:
            params["archived"] = "true"
        return self._client._request("GET", f"/api/session?{urllib.parse.urlencode(params)}")["data"]

    def update(
        self,
        session_id: str,
        *,
        title: Optional[str] = None,
        metadata: Optional[Dict[str, Any]] = None,
        archived: Optional[bool] = None,
    ) -> None:
        payload: Dict[str, Any] = {}
        if title is not None:
            payload["title"] = title
        if metadata is not None:
            payload["metadata"] = metadata
        if archived is not None:
            payload["archived"] = archived
        self._client._request("PATCH", f"/api/session/{urllib.parse.quote(session_id, safe='')}", payload)

    def delete(self, session_id: str) -> None:
        self._client._request("DELETE", f"/api/session/{urllib.parse.quote(session_id, safe='')}")

    def messages(self, session_id: str, *, limit: int = 200) -> List[Dict[str, Any]]:
        q = urllib.parse.urlencode({"limit": str(limit)})
        return self._client._request(
            "GET",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/message?{q}",
        )["data"]

    def prompt(
        self,
        session_id: str,
        text: str,
        *,
        delivery: str = "steer",
        files: Optional[List[Dict[str, Any]]] = None,
        skills: Optional[List[Dict[str, Any]]] = None,
        reasoning_effort: Optional[str] = None,
        response_format: Optional[Dict[str, Any]] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"text": text, "delivery": delivery}
        if files:
            payload["files"] = files
        if skills:
            payload["skills"] = skills
        if reasoning_effort is not None:
            payload["reasoningEffort"] = reasoning_effort
        if response_format is not None:
            payload["responseFormat"] = response_format
        if metadata is not None:
            payload["metadata"] = metadata
        if self._client._before_prompt is not None:
            modified = self._client._before_prompt(session_id, payload)
            if isinstance(modified, dict):
                payload = modified
        return self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/prompt",
            payload,
        )["data"]

    def wait(self, session_id: str) -> None:
        self._client._request("POST", f"/api/session/{urllib.parse.quote(session_id, safe='')}/wait")

    def interrupt(self, session_id: str) -> Dict[str, Any]:
        res = self._client._request("POST", f"/api/session/{urllib.parse.quote(session_id, safe='')}/interrupt")
        return res if isinstance(res, dict) else {"interrupted": False}

    def compact(
        self,
        session_id: str,
        *,
        model: Optional[Dict[str, Any]] = None,
        prompt: Optional[str] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {}
        if model is not None:
            payload["model"] = model
        if prompt is not None:
            payload["prompt"] = prompt
        return self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/compact",
            payload,
        )

    def diff(self, session_id: str) -> List[Dict[str, Any]]:
        return self._client._request("GET", f"/api/session/{urllib.parse.quote(session_id, safe='')}/diff")["data"]

    def fork(self, session_id: str, *, before: Optional[str] = None) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"before": before} if before else {}
        return self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/fork",
            payload,
        )["data"]

    def revert_stage(self, session_id: str, message_id: str, *, files: bool = True) -> Dict[str, Any]:
        return self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/revert/stage",
            {"messageID": message_id, "files": files},
        )["data"]

    def revert_clear(self, session_id: str) -> None:
        self._client._request("DELETE", f"/api/session/{urllib.parse.quote(session_id, safe='')}/revert")

    def revert_commit(self, session_id: str) -> None:
        self._client._request("POST", f"/api/session/{urllib.parse.quote(session_id, safe='')}/revert/commit")

    def command(self, session_id: str, name: str, args: Optional[str] = None) -> None:
        payload: Dict[str, Any] = {"name": name}
        if args is not None:
            payload["arguments"] = args
        self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/command",
            payload,
        )

    def shell(self, session_id: str, command: str) -> Dict[str, Any]:
        return self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/shell",
            {"command": command},
        )

    def move(self, session_id: str, directory: str) -> None:
        self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/move",
            {"directory": directory},
        )

    def generate(self, session_id: str, prompt: str) -> Dict[str, Any]:
        return self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/generate",
            {"prompt": prompt},
        )["data"]

    def switch_agent(self, session_id: str, agent_id: str) -> None:
        self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/agent",
            {"agent": agent_id},
        )

    def switch_model(self, session_id: str, model: Dict[str, Any]) -> None:
        self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/model",
            {"model": model},
        )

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
        """Streams structured turn events until execution settles."""
        conn, resp = self._client._open_sse()
        try:
            # Wait for server.connected handshake before admitting prompt so zero deltas are missed.
            for first in self._client._iter_sse_events(resp):
                if first.get("type") == "server.connected":
                    break
            self.prompt(
                session_id,
                text,
                files=files,
                skills=skills,
                reasoning_effort=reasoning_effort,
                response_format=response_format,
                metadata=metadata,
            )
            for event in self._client._iter_sse_events(resp):
                data = event.get("data")
                if not isinstance(data, dict) or data.get("sessionID") != session_id:
                    continue
                mapped = _map_stream_event(session_id, event)
                yield mapped
                if mapped["type"] in ("completed", "failed", "interrupted"):
                    break
        finally:
            try:
                resp.close()
            except Exception:
                pass
            try:
                conn.close()
            except Exception:
                pass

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
        """Sends a prompt and waits for completion, returning text, reasoning, toolCalls, usage, and parsed json."""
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
                else:
                    anon_tools.append({"callID": cid, "name": item.get("name"), "output": item.get("output")})
            elif kind == "tool_failed":
                cid = item.get("callID")
                if cid and str(cid) in tool_calls:
                    tool_calls[str(cid)]["error"] = item.get("error")
                else:
                    anon_tools.append({"callID": cid, "name": item.get("name"), "error": item.get("error")})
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
        if self._client._after_turn is not None:
            self._client._after_turn(result)
        return result


class _PermissionsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self, session_id: Optional[str] = None) -> List[Dict[str, Any]]:
        path = (
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/permission"
            if session_id
            else "/api/permission/request"
        )
        return self._client._request("GET", path)["data"]

    def reply(self, session_id: str, request_id: str, decision: str, message: Optional[str] = None) -> None:
        payload: Dict[str, Any] = {"decision": decision}
        if message is not None:
            payload["message"] = message
        self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/permission/{urllib.parse.quote(request_id, safe='')}/reply",
            payload,
        )

    def on_request(self, handler: Callable[[Dict[str, Any]], Union[str, Dict[str, Any]]]) -> None:
        with self._client._lock:
            self._client._permission_handler = handler
        self._client._ensure_callback_thread()


class _FormsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self, session_id: Optional[str] = None) -> List[Dict[str, Any]]:
        path = f"/api/session/{urllib.parse.quote(session_id, safe='')}/form" if session_id else "/api/form"
        return self._client._request("GET", path)["data"]

    def reply(self, session_id: str, form_id: str, answers: Any) -> None:
        self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/form/{urllib.parse.quote(form_id, safe='')}/reply",
            {"answers": answers},
        )

    def cancel(self, session_id: str, form_id: str) -> None:
        self._client._request(
            "POST",
            f"/api/session/{urllib.parse.quote(session_id, safe='')}/form/{urllib.parse.quote(form_id, safe='')}/cancel",
        )


class _McpNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self) -> Dict[str, Any]:
        return self._client._request("GET", "/api/mcp")["data"]

    def add(self, name: str, config: Dict[str, Any]) -> Dict[str, Any]:
        return self._client._request("PUT", f"/api/mcp/{urllib.parse.quote(name, safe='')}", config)

    def remove(self, name: str) -> None:
        self._client._request("DELETE", f"/api/mcp/{urllib.parse.quote(name, safe='')}")

    def connect(self, name: str) -> None:
        self._client._request("POST", f"/api/mcp/{urllib.parse.quote(name, safe='')}/connect")

    def disconnect(self, name: str) -> None:
        self._client._request("POST", f"/api/mcp/{urllib.parse.quote(name, safe='')}/disconnect")

    def resources(self) -> Dict[str, Any]:
        return self._client._request("GET", "/api/mcp/resource")["data"]


class _SkillsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self, directory: Optional[str] = None) -> List[Dict[str, Any]]:
        path = f"/api/skill?{urllib.parse.urlencode({'directory': directory})}" if directory else "/api/skill"
        return self._client._request("GET", path)["data"]

    def attach(
        self,
        session_id: str,
        *,
        name: str,
        text: Optional[str] = None,
        id: Optional[str] = None,
    ) -> None:
        payload: Dict[str, Any] = {"name": name}
        if text is not None:
            payload["text"] = text
        if id is not None:
            payload["id"] = id
        self._client._request(
            "POST",
            f"/api/experimental/session/{urllib.parse.quote(session_id, safe='')}/skill",
            payload,
        )


class _MemoryNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def rpc(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        return self._client._call_rpc("pigu.memory", method, params)

    def snapshot(
        self,
        *,
        scope: Optional[str] = None,
        directory: Optional[str] = None,
        include_all_projects: Optional[bool] = None,
        namespace: Optional[str] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {}
        if scope is not None:
            payload["scope"] = scope
        if directory is not None:
            payload["directory"] = directory
        if include_all_projects is not None:
            payload["includeAllProjects"] = include_all_projects
        if namespace is not None:
            payload["namespace"] = namespace
        return self.rpc("snapshot", payload) or {}

    def upsert(
        self,
        *,
        scope: str,
        title: str,
        content: str,
        id: Optional[str] = None,
        directory: Optional[str] = None,
        file_name: Optional[str] = None,
        description: Optional[str] = None,
        category: Optional[str] = None,
        tags: Optional[List[str]] = None,
        enabled: Optional[bool] = None,
        pinned: Optional[bool] = None,
        namespace: Optional[str] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"scope": scope, "title": title, "content": content}
        if id is not None:
            payload["id"] = id
        if directory is not None:
            payload["directory"] = directory
        if file_name is not None:
            payload["fileName"] = file_name
        if description is not None:
            payload["description"] = description
        if category is not None:
            payload["category"] = category
        if tags is not None:
            payload["tags"] = tags
        if enabled is not None:
            payload["enabled"] = enabled
        if pinned is not None:
            payload["pinned"] = pinned
        if namespace is not None:
            payload["namespace"] = namespace
        return self.rpc("upsert", payload) or {}

    def toggle(
        self,
        id: str,
        *,
        enabled: Optional[bool] = None,
        pinned: Optional[bool] = None,
        namespace: Optional[str] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"id": id}
        if enabled is not None:
            payload["enabled"] = enabled
        if pinned is not None:
            payload["pinned"] = pinned
        if namespace is not None:
            payload["namespace"] = namespace
        return self.rpc("toggle", payload) or {}

    def remove(self, id: str, *, namespace: Optional[str] = None) -> bool:
        payload: Dict[str, Any] = {"id": id}
        if namespace is not None:
            payload["namespace"] = namespace
        return bool(self.rpc("remove", payload))


class _SwarmNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def rpc(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        return self._client._call_rpc("pigu.swarm", method, params)

    def snapshot(self, session_id: Optional[str] = None) -> Dict[str, Any]:
        payload = {"sessionID": session_id} if session_id else {}
        return self.rpc("snapshot", payload) or {}

    def post(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        return self.rpc("post", payload) or {}

    def add_member(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        return self.rpc("addMember", payload) or {}

    def remove_member(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        return self.rpc("removeMember", payload) or {}

    def stop_all(self, session_id: str) -> Any:
        return self.rpc("stopAll", {"sessionID": session_id})


class _SubagentNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def rpc(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        return self._client._call_rpc("pigu.subagent", method, params)

    def snapshot(self) -> Dict[str, Any]:
        return self.rpc("snapshot", {}) or {}

    def set_model(self, payload: Dict[str, Any]) -> Any:
        return self.rpc("setModel", payload)

    def set_enabled(self, payload: Dict[str, Any]) -> Any:
        return self.rpc("setEnabled", payload)


class _FsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self, path: Optional[str] = None) -> List[Dict[str, Any]]:
        q = f"?{urllib.parse.urlencode({'path': path or '.'})}"
        return self._client._request("GET", f"/api/fs/list{q}")["data"]

    def find(self, query: str, kind: Optional[str] = None) -> List[Dict[str, Any]]:
        params: Dict[str, str] = {"query": query}
        if kind:
            params["type"] = kind
        return self._client._request("GET", f"/api/fs/find?{urllib.parse.urlencode(params)}")["data"]

    def read(self, path: str) -> str:
        clean = "/".join(urllib.parse.quote(seg, safe="") for seg in path.lstrip("/").split("/"))
        return self._client._request_raw("GET", f"/api/fs/read/{clean}").decode("utf-8", errors="replace")

    def write(self, path: str, content: str) -> Dict[str, Any]:
        q = urllib.parse.urlencode({"path": path})
        raw = self._client._request_raw(
            "POST",
            f"/api/experimental/fs/write?{q}",
            body=content.encode("utf-8"),
            content_type="application/octet-stream",
        )
        parsed = json.loads(raw.decode("utf-8")) if raw.strip() else {}
        return parsed.get("data", parsed) if isinstance(parsed, dict) else {}


class _VcsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def status(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/vcs/status")["data"]

    def branches(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/vcs/branch")["data"]

    def diff(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/vcs/diff")["data"]

    def init(self) -> Dict[str, Any]:
        return self._client._request("POST", "/api/vcs/init")


class _MobileNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list_robots(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/experimental/mobile/robots")["data"]

    def import_robot(self, code: str) -> Dict[str, Any]:
        return self._client._request("POST", "/api/experimental/mobile/import", {"code": code})

    def settings(self) -> Dict[str, Any]:
        return self._client._request("GET", "/api/experimental/mobile/settings")["data"]


class _WebsearchNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def providers(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/websearch/provider")["data"]

    def search(self, query: str, **kwargs: Any) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"query": query, **kwargs}
        return self._client._request("POST", "/api/websearch", payload)["data"]


class _ConfigNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def get(self) -> Any:
        return self._client._request("GET", "/api/config")

    def update(self, patch: Dict[str, Any]) -> None:
        self._client._request("PATCH", "/api/experimental/config", patch)


class _CredentialsNamespace:
    def __init__(self, client: "PiguClient") -> None:
        self._client = client

    def list(self) -> List[Dict[str, Any]]:
        return self._client._request("GET", "/api/credential")["data"]

    def create(
        self,
        *,
        integration_id: str,
        value: Dict[str, Any],
        label: Optional[str] = None,
        id: Optional[str] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"integrationID": integration_id, "value": value}
        if label is not None:
            payload["label"] = label
        if id is not None:
            payload["id"] = id
        return self._client._request("POST", "/api/credential", payload)["data"]

    def connect_key(
        self,
        integration_id: str,
        key: str,
        *,
        label: Optional[str] = None,
        metadata: Optional[Dict[str, Any]] = None,
    ) -> None:
        payload: Dict[str, Any] = {"key": key}
        if label is not None:
            payload["label"] = label
        if metadata is not None:
            payload["metadata"] = metadata
        self._client._request(
            "POST",
            f"/api/integration/{urllib.parse.quote(integration_id, safe='')}/connect/key",
            payload,
        )

    def remove(self, credential_id: str) -> None:
        self._client._request("DELETE", f"/api/credential/{urllib.parse.quote(credential_id, safe='')}")


class PiguClient:
    """Zero-dependency HTTP + SSE client for the Pigu Rust agent kernel."""

    def __init__(
        self,
        base_url: str,
        *,
        password: Optional[str] = None,
        directory: Optional[str] = None,
        owner_id: Optional[str] = None,
        process: Optional[subprocess.Popen[str]] = None,
        before_prompt: Optional[Callable[[str, Dict[str, Any]], Optional[Dict[str, Any]]]] = None,
        after_turn: Optional[Callable[[Dict[str, Any]], None]] = None,
        on_tool_call: Optional[Callable[[Dict[str, Any]], None]] = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.owner_id = owner_id or f"pigu-py-{secrets.token_hex(8)}"
        self._password = password
        self._directory = directory
        self._process = process
        self._before_prompt = before_prompt
        self._after_turn = after_turn
        self._on_tool_call = on_tool_call
        self._auth_header = (
            "Basic " + base64.b64encode(f"pigu:{password}".encode("utf-8")).decode("ascii")
            if password
            else None
        )
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self._lock = threading.Lock()
        self._tool_handlers: Dict[str, Callable[[Any], Any]] = {}
        self._tool_specs: Dict[str, Dict[str, Any]] = {}
        self._permission_handler: Optional[Callable[[Dict[str, Any]], Union[str, Dict[str, Any]]]] = None
        self._stop_event = threading.Event()
        self._callback_ready = threading.Event()
        self._callback_thread: Optional[threading.Thread] = None
        self._callback_sock: Optional[socket.socket] = None
        self._closed = False

        self.config = _ConfigNamespace(self)
        self.credentials = _CredentialsNamespace(self)
        self.agents = _AgentsNamespace(self)
        self.tools = _ToolsNamespace(self)
        self.sessions = _SessionsNamespace(self)
        self.permissions = _PermissionsNamespace(self)
        self.forms = _FormsNamespace(self)
        self.mcp = _McpNamespace(self)
        self.skills = _SkillsNamespace(self)
        self.memory = _MemoryNamespace(self)
        self.swarm = _SwarmNamespace(self)
        self.subagent = _SubagentNamespace(self)
        self.fs = _FsNamespace(self)
        self.vcs = _VcsNamespace(self)
        self.mobile = _MobileNamespace(self)
        self.websearch = _WebsearchNamespace(self)

    def __enter__(self) -> "PiguClient":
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
        """Decorator registering a Python function as a model-callable Pigu SDK tool."""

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

    def health(self) -> Dict[str, Any]:
        return self._request("GET", "/global/health")

    def info(self) -> Dict[str, Any]:
        return self._request("GET", "/api/info")

    def openapi(self) -> Dict[str, Any]:
        return self._request("GET", "/api/openapi.json")

    def providers(self) -> List[Dict[str, Any]]:
        return self._request("GET", "/api/provider")["data"]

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
        persist: bool = False,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"id": id, "apiKey": api_key, "persist": persist}
        if base_url is not None:
            payload["baseUrl"] = base_url
        if protocol is not None:
            payload["protocol"] = protocol
        if name is not None:
            payload["name"] = name
        if proxy is not None:
            payload["proxy"] = proxy
        if models is not None:
            payload["models"] = list(models)
        if default_model is not None:
            payload["defaultModel"] = default_model
        return self._request("POST", "/api/sdk/provider", payload)["data"]

    def remove_provider(self, provider_id: str) -> None:
        self._request("DELETE", f"/api/sdk/provider/{urllib.parse.quote(provider_id, safe='')}")

    def models(self) -> List[Dict[str, Any]]:
        return self._request("GET", "/api/model")["data"]

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        self._stop_event.set()
        sock = self._callback_sock
        self._callback_sock = None
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except Exception:
                pass
            try:
                sock.close()
            except Exception:
                pass
        with self._lock:
            has_tools = bool(self._tool_handlers)
            self._tool_handlers.clear()
            self._permission_handler = None
        if has_tools:
            try:
                q = urllib.parse.urlencode({"ownerID": self.owner_id})
                self._request("DELETE", f"/api/sdk/tool?{q}")
            except Exception:
                pass
        if self._process is not None:
            if self._process.poll() is None:
                self._process.terminate()
                try:
                    self._process.wait(timeout=3.0)
                except subprocess.TimeoutExpired:
                    self._process.kill()
                    self._process.wait(timeout=2.0)
            for stream in (self._process.stdout, self._process.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except Exception:
                        pass

    def _headers(self, extra: Optional[Dict[str, str]] = None) -> Dict[str, str]:
        headers: Dict[str, str] = {}
        if extra:
            headers.update(extra)
        if self._auth_header:
            headers["Authorization"] = self._auth_header
        if self._directory:
            headers["x-pigu-directory"] = urllib.parse.quote(self._directory, safe="")
        return headers

    def _request_raw(
        self,
        method: str,
        path: str,
        body: Optional[bytes] = None,
        content_type: Optional[str] = None,
        timeout: float = 120.0,
    ) -> bytes:
        extra = {"Content-Type": content_type} if content_type else None
        req = urllib.request.Request(
            f"{self.base_url}{path}",
            data=body,
            headers=self._headers(extra),
            method=method,
        )
        try:
            with self._opener.open(req, timeout=timeout) as resp:
                return resp.read()
        except urllib.error.HTTPError as err:
            raw = err.read().decode("utf-8", errors="replace")
            parsed: Any = None
            try:
                parsed = json.loads(raw)
            except Exception:
                pass
            msg = (
                parsed.get("message")
                if isinstance(parsed, dict) and isinstance(parsed.get("message"), str)
                else (raw.strip() or f"HTTP {err.code}")
            )
            raise PiguApiError(err.code, msg, parsed) from None

    def _call_rpc(self, namespace: str, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        res = self._request(
            "POST",
            f"/api/rpc/{urllib.parse.quote(namespace, safe='')}/{urllib.parse.quote(method, safe='')}",
            {"input": params or {}},
        )
        return res.get("output") if isinstance(res, dict) else res

    def _request(self, method: str, path: str, body: Any = None, timeout: float = 120.0) -> Any:
        data_bytes = json.dumps(body).encode("utf-8") if body is not None else None
        headers = self._headers({"Content-Type": "application/json"} if body is not None else None)
        req = urllib.request.Request(f"{self.base_url}{path}", data=data_bytes, headers=headers, method=method)
        try:
            with self._opener.open(req, timeout=timeout) as resp:
                if resp.status == 204:
                    return None
                raw = resp.read().decode("utf-8")
                return json.loads(raw) if raw.strip() else None
        except urllib.error.HTTPError as err:
            raw = err.read().decode("utf-8", errors="replace")
            parsed: Any = None
            try:
                parsed = json.loads(raw)
            except Exception:
                pass
            msg = (
                parsed.get("message")
                if isinstance(parsed, dict) and isinstance(parsed.get("message"), str)
                else (raw.strip() or f"HTTP {err.code}")
            )
            raise PiguApiError(err.code, msg, parsed) from None

    def _open_sse(self, types: Optional[Sequence[str]] = None) -> tuple[http.client.HTTPConnection, http.client.HTTPResponse]:
        parsed = urllib.parse.urlparse(self.base_url)
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or (443 if parsed.scheme == "https" else 80)
        conn: http.client.HTTPConnection = (
            http.client.HTTPSConnection(host, port, timeout=None)
            if parsed.scheme == "https"
            else http.client.HTTPConnection(host, port, timeout=None)
        )
        path = "/api/event"
        if types:
            path += "?" + urllib.parse.urlencode({"types": ",".join(types)})
        conn.request("GET", path, headers=self._headers({"Accept": "text/event-stream"}))
        resp = conn.getresponse()
        if resp.status >= 400:
            body = resp.read().decode("utf-8", errors="replace")
            conn.close()
            raise PiguApiError(resp.status, body or f"HTTP {resp.status}")
        return conn, resp

    def _iter_sse_events(self, resp: http.client.HTTPResponse) -> Iterator[Dict[str, Any]]:
        buf = ""
        data_lines: List[str] = []
        while not self._stop_event.is_set():
            chunk = resp.read1(4096)
            if not chunk:
                break
            buf += chunk.decode("utf-8", errors="replace")
            while "\n" in buf:
                raw_line, buf = buf.split("\n", 1)
                line = raw_line.rstrip("\r")
                if line == "":
                    if data_lines:
                        payload = "\n".join(data_lines)
                        data_lines.clear()
                        try:
                            parsed = json.loads(payload)
                            if isinstance(parsed, dict) and isinstance(parsed.get("type"), str):
                                yield parsed
                        except Exception:
                            pass
                    continue
                if line.startswith("data:"):
                    data_lines.append(line[5:].lstrip(" "))

    def _ensure_callback_thread(self) -> None:
        with self._lock:
            if self._callback_thread is not None:
                thread_started = True
            else:
                thread_started = False
                self._callback_thread = threading.Thread(target=self._callback_loop, daemon=True)
                self._callback_thread.start()
        if not thread_started:
            self._callback_ready.wait(timeout=5.0)
        else:
            self._callback_ready.wait(timeout=5.0)

    def _callback_loop(self) -> None:
        was_connected = False
        backoff = 0.3
        while not self._stop_event.is_set():
            conn: Optional[http.client.HTTPConnection] = None
            try:
                conn, resp = self._open_sse(["sdk.tool.requested", "permission.asked"])
                self._callback_sock = conn.sock
                for event in self._iter_sse_events(resp):
                    ev_type = event.get("type")
                    if ev_type == "server.connected":
                        backoff = 0.3
                        if was_connected:
                            with self._lock:
                                specs = list(self._tool_specs.values())
                            for spec in specs:
                                try:
                                    self._request("POST", "/api/sdk/tool", spec)
                                except Exception:
                                    pass
                        was_connected = True
                        self._callback_ready.set()
                        continue
                    if ev_type == "sdk.tool.requested":
                        data = event.get("data")
                        if isinstance(data, dict):
                            threading.Thread(target=self._dispatch_tool_call, args=(data,), daemon=True).start()
                    elif ev_type == "permission.asked":
                        data = event.get("data")
                        if isinstance(data, dict):
                            threading.Thread(target=self._dispatch_permission, args=(data,), daemon=True).start()
                if not self._stop_event.is_set():
                    time.sleep(backoff)
                    backoff = min(backoff * 2.0, 5.0)
            except Exception:
                self._callback_ready.set()
                if self._stop_event.is_set():
                    break
                time.sleep(backoff)
                backoff = min(backoff * 2.0, 5.0)
            finally:
                if conn is not None:
                    try:
                        conn.close()
                    except Exception:
                        pass
                self._callback_sock = None
        self._callback_ready.set()

    def _dispatch_tool_call(self, data: Dict[str, Any]) -> None:
        call_id = data.get("callID")
        name = data.get("name")
        owner = data.get("ownerID")
        if not isinstance(call_id, str) or not isinstance(name, str):
            return
        if owner and owner != self.owner_id:
            return
        with self._lock:
            handler = self._tool_handlers.get(name)
        if handler is None:
            return
        try:
            if self._on_tool_call is not None:
                self._on_tool_call(data)
            result = handler(data.get("input"))
            self.tools.reply(call_id, output="OK" if result is None else result)
        except Exception as exc:
            try:
                self.tools.reply(call_id, error=str(exc))
            except Exception:
                pass

    def _dispatch_permission(self, data: Dict[str, Any]) -> None:
        req_id = data.get("id")
        session_id = data.get("sessionID")
        if not isinstance(req_id, str) or not isinstance(session_id, str):
            return
        with self._lock:
            handler = self._permission_handler
        if handler is None:
            return
        try:
            res = handler(data)
            if isinstance(res, str):
                self.permissions.reply(session_id, req_id, res)
            elif isinstance(res, dict) and isinstance(res.get("decision"), str):
                self.permissions.reply(session_id, req_id, res["decision"], res.get("message"))
        except Exception:
            pass


class Pigu:
    """Entrypoint factory for connecting to or spawning the pure-Rust Pigu kernel."""

    ensure_binary = staticmethod(ensure_pigu_binary)
    resolve_binary = staticmethod(resolve_pigu_binary)
    attachment_from_file = staticmethod(attachment_from_file)

    @staticmethod
    def connect(
        *,
        url: Optional[str] = None,
        password: Optional[str] = None,
        directory: Optional[str] = None,
        state_dir: Optional[Union[str, Path]] = None,
        before_prompt: Optional[Callable[[str, Dict[str, Any]], Optional[Dict[str, Any]]]] = None,
        after_turn: Optional[Callable[[Dict[str, Any]], None]] = None,
        on_tool_call: Optional[Callable[[Dict[str, Any]], None]] = None,
    ) -> PiguClient:
        explicit_url = (url or os.environ.get("PIGU_SERVER_URL", "")).strip()
        reg = None if explicit_url else _read_service_registration(state_dir)
        base_url = explicit_url or (reg["url"] if reg else "http://127.0.0.1:4096")
        resolved_pw = (
            password
            if password is not None
            else (os.environ.get("PIGU_SERVER_PASSWORD") or (reg.get("password") if reg else None))
        )
        client = PiguClient(
            base_url,
            password=resolved_pw,
            directory=directory,
            before_prompt=before_prompt,
            after_turn=after_turn,
            on_tool_call=on_tool_call,
        )
        client.health()
        return client

    @staticmethod
    def spawn(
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
        hostname: str = "127.0.0.1",
        port: int = 0,
        password: Optional[str] = None,
        auto_approve: bool = False,
        env: Optional[Dict[str, str]] = None,
        startup_timeout: float = 15.0,
    ) -> PiguClient:
        executable = resolve_pigu_binary(
            bin=bin,
            auto_download=auto_download,
            version=version,
            download_base_url=download_base_url,
        )
        resolved_pw = password if password is not None else secrets.token_hex(24)
        args = [
            executable,
            "serve",
            "--hostname",
            hostname,
            "--port",
            str(port),
            "--password",
            resolved_pw,
        ]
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
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            cwd=directory,
            env=child_env,
        )

        listen_url: Optional[str] = None
        url_ready = threading.Event()
        stderr_lines: List[str] = []

        def _drain_stderr() -> None:
            assert proc.stderr is not None
            for line in proc.stderr:
                stderr_lines.append(line)
                if len(stderr_lines) > 50:
                    del stderr_lines[0]

        def _read_stdout() -> None:
            nonlocal listen_url
            assert proc.stdout is not None
            for line in proc.stdout:
                match = re.search(r"pigu server listening on (https?://\S+)", line)
                if match:
                    listen_url = match.group(1)
                    url_ready.set()
                    break

        threading.Thread(target=_drain_stderr, daemon=True).start()
        threading.Thread(target=_read_stdout, daemon=True).start()

        if not url_ready.wait(timeout=startup_timeout) or not listen_url:
            proc.terminate()
            raise RuntimeError(
                f"Timed out waiting for `{executable} serve`: {''.join(stderr_lines).strip()}"
            )

        client = PiguClient(
            listen_url,
            password=resolved_pw,
            directory=directory,
            process=proc,
            before_prompt=before_prompt,
            after_turn=after_turn,
            on_tool_call=on_tool_call,
        )
        deadline = time.monotonic() + startup_timeout
        while time.monotonic() < deadline:
            try:
                client.health()
                if providers:
                    for prov in providers:
                        client._request("POST", "/api/sdk/provider", prov)
                return client
            except Exception as exc:
                if providers and isinstance(exc, PiguApiError):
                    client.close()
                    raise
                time.sleep(0.04)
        client.close()
        raise RuntimeError(f"Pigu server at {listen_url} failed health check")
