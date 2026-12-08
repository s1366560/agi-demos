"""Prepare a bounded, offline Append-only archive from the authorized legacy reader.

No database is written and synthetic Rust turn/step values are not resumable
execution state. Legacy event identities and exact cursors remain in the archive.
"""

from __future__ import annotations

import json
from typing import Any

from .runtime import RuntimeV2Error
from .session_event_log import decode_model_message_v2
from .session_event_log_types import SessionEventLogStoreV2, SessionEventRecordV2

_MAX_RECORDS = 2048
_MAX_BYTES = 8 * 1024 * 1024
_SUPPORTED_FIELDS = {
    "system": {"role", "content"},
    "user": {"role", "content"},
    "assistant": {"role", "content", "tool_calls"},
    "tool": {"role", "content", "tool_call_id"},
}


def _invalid(reason: str) -> RuntimeV2Error:
    return RuntimeV2Error("invalid_legacy_session_archive", reason)


def _read_calls(calls: object) -> list[dict[str, str]]:
    if not isinstance(calls, list):
        raise _invalid("tool calls must be a list")
    result: list[dict[str, str]] = []
    for call in calls:
        if not isinstance(call, dict) or set(call) != {"id", "type", "function"}:
            raise _invalid("unsupported tool call fields")
        function = call["function"]
        if (
            call["type"] != "function"
            or not isinstance(call["id"], str)
            or not call["id"].strip()
            or not isinstance(function, dict)
            or set(function) != {"name", "arguments"}
            or not isinstance(function["name"], str)
            or not function["name"].strip()
            or not isinstance(function["arguments"], str)
        ):
            raise _invalid("unsupported tool call format")
        result.append(
            {
                "call_id": call["id"],
                "name": function["name"],
                "raw_arguments": function["arguments"],
            }
        )
    return result


def _payload(record: SessionEventRecordV2, message: dict[str, Any]) -> dict[str, Any]:
    role = message["role"]
    if message.keys() - _SUPPORTED_FIELDS[role]:
        raise _invalid("model message contains unsupported fields")
    text = message.get("content")
    if not isinstance(text, str) and (role != "assistant" or text is not None):
        raise _invalid("archive v1 supports text content only")
    blocks = [{"kind": "text", "text": text}] if text else []
    if role == "user":
        return {
            "type": "user_message",
            "data": {
                "message_id": record.message_id or record.event_id,
                "source": {"kind": "user"},
                "content": blocks,
            },
        }
    data: dict[str, Any] = {"turn": 0, "step": 0, "content": blocks}
    if role == "system":
        data["source_id"] = record.event_id
    elif role == "assistant":
        data["tool_calls"] = _read_calls(message.get("tool_calls", []))
        if text is None and not data["tool_calls"]:
            raise _invalid("content-less assistant message requires tool calls")
    else:
        # Old replay represents this as a model-visible tool result. No result
        # is executed or settled by this archive, including failed tool calls.
        data.update(call_id=message["tool_call_id"], is_error=False)
        return {"type": "tool_result", "data": data}
    return {"type": f"{role}_message", "data": data}


async def capture_legacy_session_archive(
    store: SessionEventLogStoreV2,
    *,
    authorized_conversation_id: str,
) -> dict[str, Any]:
    """Use one existing reader query; caller must already authorize the conversation."""
    if not authorized_conversation_id.strip():
        raise _invalid("missing authorized conversation")
    records = await store.read_events(
        conversation_id=authorized_conversation_id, after=None, limit=_MAX_RECORDS + 1
    )
    if len(records) > _MAX_RECORDS:
        raise _invalid("archive would truncate a conversation prefix")
    ids: set[str] = set()
    previous = None
    rows: list[dict[str, Any]] = []
    seq = 0
    bytes_used = 0
    for record in records:
        if (
            record.conversation_id != authorized_conversation_id
            or not record.event_id
            or record.event_id in ids
            or (previous is not None and record.cursor <= previous)
        ):
            raise _invalid("legacy replay requires unique IDs and strictly ordered cursors")
        ids.add(record.event_id)
        previous = record.cursor
        message = decode_model_message_v2(record)
        envelope = None
        if message is not None:
            envelope = {
                "seq": seq,
                "timestamp_ms": record.cursor.event_time_us // 1000,
                "surface_op": {"op": "append"},
                "payload": _payload(record, message),
            }
            seq += 1
        row = {
            "event_id": record.event_id,
            "cursor": record.cursor.to_payload(),
            "legacy_type": record.event_type,
            "legacy_data": dict(record.event_data),
            "legacy_message_id": record.message_id,
            "rust_envelope": envelope,
        }
        bytes_used += len(json.dumps(row, ensure_ascii=False).encode("utf-8"))
        if bytes_used > _MAX_BYTES:
            raise _invalid("archive exceeds replay byte limit")
        rows.append(row)
    return {
        "format": "legacy-session-append-v1",
        "conversation_id": authorized_conversation_id,
        "records": rows,
    }
