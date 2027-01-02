"""Project final CLI reports into Harbor counters without summing stream snapshots."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any


def load_final_payload(output_dir: Path) -> dict[str, Any] | None:
    result_path = output_dir / "result.json"
    if result_path.exists():
        raw = result_path.read_text()
        if raw.strip():
            result = json.loads(raw)
            return result if isinstance(result, dict) else None

    events_path = output_dir / "events.ndjson"
    if not events_path.exists():
        return None

    done = None
    with events_path.open() as events:
        for line in events:
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(event, dict) and event.get("type") == "done":
                done = event
    if done is None:
        return None

    payload = {
        "session_id": done.get("session_id"),
        "provider": done.get("provider"),
        "model": done.get("model"),
        "text": done.get("text", ""),
        "usage": done.get("usage") or {},
    }
    if "run_usage" in done:
        payload["run_usage"] = done["run_usage"]
    result_path.write_text(json.dumps(payload, indent=2) + "\n")
    return payload


def _count(value: Any) -> int | None:
    # JSON booleans are not counters, despite bool being a subclass of int.
    return value if type(value) is int and value >= 0 else None


def usage_counts(payload: dict[str, Any]) -> tuple[int | None, int | None, int | None]:
    # Only older CLIs omit run_usage. An explicit null means no reliable total.
    usage = payload.get("run_usage", payload.get("usage"))
    if not isinstance(usage, dict) or usage.get("partial"):
        return None, None, None

    # Preserve raw provider input. It may already include cache reads.
    inputs = _count(usage.get("input_tokens"))
    outputs = _count(usage.get("output_tokens"))
    if "run_usage" in payload and (inputs is None or outputs is None):
        return None, None, None

    # TTLs subdivide creation. Either cache count may be reported alone,
    # and an explicit zero differs from an unknown count.
    reads = _count(usage.get("cache_read_input_tokens"))
    writes = _count(usage.get("cache_creation_input_tokens"))
    known = [count for count in (reads, writes) if count is not None]
    return inputs, outputs, sum(known) if known else None
