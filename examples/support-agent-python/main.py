"""Customer-support Agent starter built on zero-dependency `pigu_sdk` (Python 3.9+).

Demonstrates:
- `tool_profile="chat"` sandbox (blocks host filesystem/bash tools)
- `namespace="tenant_acme"` multi-tenant session & memory isolation
- Host-side Python `@client.tool` callback querying an in-memory order database
- `response_format` JSON Schema structured output + `usage` accounting
- `before_prompt` & `after_turn` hooks

Run:
    PYTHONPATH=sdks/python python3 examples/support-agent-python/main.py
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path

# Allow running directly from repo root without pip install
REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "sdks" / "python"))

from pigu_sdk import Pigu  # noqa: E402

ORDERS = {
    "ORD-1001": {"status": "shipped", "carrier": "SF Express", "eta": "2026-12-29", "total_usd": 149.0},
    "ORD-1002": {"status": "processing", "carrier": "Pending", "eta": "2026-12-31", "total_usd": 59.5},
}


def parse_model(raw: str | None) -> dict[str, str] | None:
    if not raw or "/" not in raw:
        return None
    pid, mid = raw.split("/", 1)
    return {"providerID": pid, "id": mid}


def main() -> None:
    model = parse_model(os.environ.get("PIGU_MODEL"))
    prompt = os.environ.get("PROMPT", "Check status of order ORD-1001 and return a structured summary.")

    def after_turn(result: dict) -> None:
        usage = result.get("usage") or {}
        print(f"[after_turn] outcome={result['outcome']} total_tokens={usage.get('total', 0)}")

    with tempfile.TemporaryDirectory(prefix="pigu-support-py-") as tmp:
        with Pigu.spawn(
            data_dir=tmp,
            tool_profile="chat",
            namespace="tenant_acme",
            auto_approve=True,
            after_turn=after_turn,
        ) as client:
            @client.tool(
                name="lookup_order",
                description="Look up an e-commerce order by ID (e.g. ORD-1001).",
                parameters={
                    "type": "object",
                    "properties": {"order_id": {"type": "string"}},
                    "required": ["order_id"],
                },
            )
            def lookup_order(args: dict) -> dict:
                oid = str((args or {}).get("order_id", "")).upper()
                return ORDERS.get(oid, {"error": f"Order {oid} not found"})

            client.memory.upsert(
                scope="global",
                namespace="tenant_acme",
                title="Tone Policy",
                content="Always greet Acme customers politely and include ETA when available.",
            )

            session = client.sessions.create(
                namespace="tenant_acme",
                tool_profile="chat",
                model=model,
                system="You are Acme Customer Support. Always use lookup_order before answering order inquiries.",
            )

            if os.environ.get("DRY_RUN") == "1":
                print(json.dumps({"dry_run": True, "session_id": session["id"], "namespace": session.get("namespace")}))
                return

            reply = client.sessions.ask(
                session["id"],
                prompt,
                response_format={
                    "type": "json_schema",
                    "name": "order_summary",
                    "strict": True,
                    "schema": {
                        "type": "object",
                        "properties": {
                            "order_id": {"type": "string"},
                            "status": {"type": "string"},
                            "eta": {"type": "string"},
                            "customer_reply": {"type": "string"},
                        },
                        "required": ["order_id", "status", "eta", "customer_reply"],
                        "additionalProperties": False,
                    },
                },
            )
            print("=== Structured Output ===")
            print(json.dumps(reply["json"] if reply.get("json") is not None else reply["text"], indent=2, ensure_ascii=False))
            print("=== Usage ===")
            print(json.dumps(reply["usage"], indent=2))


if __name__ == "__main__":
    main()
