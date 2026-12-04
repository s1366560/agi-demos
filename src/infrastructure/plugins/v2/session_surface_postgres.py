"""Opt-in readback of Rust SessionSurface membership from a scoped PostgreSQL prefix.

Not a live Agent event store or a model-message converter. The caller supplies
a trusted, already-authorized scope. Raw content and tool IDs are preserved;
the old Python event log and its authorization/projection are not involved.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from typing import Any

import asyncpg

from .runtime import RuntimeV2Error

_MAX_EVENTS = 2048
_MAX_WIRE_BYTES = 8 * 1024 * 1024

# One MVCC statement sees a committed head and rows together, including under
# READ COMMITTED. Do not paginate a projection whose Replace can touch its prefix.
_PREFIX = """
WITH scoped AS (
    SELECT next_seq
    FROM public.agistack_session_surface_heads_v1
    WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4
), bounded AS (
    SELECT seq, envelope_json::text AS wire
    FROM public.agistack_session_surface_events_v1
    WHERE tenant_id=$1 AND project_id=$2 AND account_id=$3 AND session_id=$4
      AND (SELECT next_seq FROM scoped) <= $5
    ORDER BY seq
    LIMIT $5 + 1
), prefix AS (
    SELECT seq, wire, sum(octet_length(wire)) OVER () AS wire_bytes FROM bounded
)
SELECT next_seq, seq,
       CASE WHEN wire_bytes <= $6 THEN wire END AS wire
FROM scoped LEFT JOIN prefix ON true
ORDER BY seq
"""

_SURFACE = frozenset({"system_message", "user_message", "assistant_message", "tool_result"})
_NON_SURFACE = frozenset(
    {
        "turn_start",
        "turn_end",
        "step_start",
        "step_end",
        "request_header",
        "assistant_attempt",
        "tool_call",
        "tool_ptc_dispatch",
        "inbox_spliced",
        "compaction_start",
        "compaction_summary",
        "compaction_end",
        "image_offload",
        "subagent_catalog_added",
        "team_task_updated",
        "session_end_seed",
    }
)


@dataclass(frozen=True)
class AuthorizedSurfaceScope:
    tenant_id: str
    project_id: str
    account_id: str


@dataclass(frozen=True)
class PostgresSurfaceMembership:
    active: tuple[dict[str, Any], ...]
    transcript: tuple[dict[str, Any], ...]
    # Raw journal includes optional unknown events. They are never model history.
    journal: tuple[dict[str, Any], ...]


def _invalid(reason: str) -> RuntimeV2Error:
    return RuntimeV2Error("invalid_postgres_surface", reason)


def _replace(active: list[int], operation: dict[str, Any], seq: int) -> None:
    start, end = operation.get("start_seq"), operation.get("end_seq")
    span = operation.get("shadowed_seqs")
    if (
        type(start) is not int
        or type(end) is not int
        or not isinstance(span, list)
        or any(type(item) is not int for item in span)
        or start not in active
        or end not in active
    ):
        raise _invalid("replacement requires active integer boundaries")
    left, right = active.index(start), active.index(end) + 1
    if left >= right or span != active[left:right]:
        raise _invalid("replacement must name the exact active span")
    active[left:right] = [seq]


def _envelope_kind(event: dict[str, Any], seq: int) -> tuple[str, dict[str, Any]]:
    payload = event.get("payload")
    if (
        type(event.get("seq")) is not int
        or event["seq"] != seq
        or not isinstance(payload, dict)
        or not isinstance(payload.get("type"), str)
        or not payload["type"].strip()
    ):
        raise _invalid("invalid envelope in ordered prefix")
    sources = event.get("source_event_seqs", [])
    if not isinstance(sources, list) or any(
        type(source) is not int or not 0 <= source < seq for source in sources
    ):
        raise _invalid("event sources must precede their envelope")
    kind = payload["type"]
    if kind == "assistant_message" and sources:
        raise _invalid("assistant message cannot cite source envelopes")
    return kind, payload


def _check_non_surface(
    kind: str, payload: dict[str, Any], event: dict[str, Any], active: list[int]
) -> None:
    if event.get("surface_op") is not None:
        raise _invalid("non-surface event cannot carry a surface operation")
    data = payload.get("data")
    if kind == "unknown":
        if (
            not isinstance(data, dict)
            or not isinstance(data.get("event_type"), str)
            or "raw" not in data
        ):
            raise _invalid("invalid explicit unknown event")
    elif kind in _NON_SURFACE:
        if not isinstance(data, dict):
            raise _invalid("known non-surface event requires an object body")
        if kind == "image_offload":
            target = data.get("target_seq")
            if type(target) is not int or target not in active:
                raise _invalid("image offload target must be active")
        return
    if event.get("ignorable") is not True:
        raise _invalid("unknown required event")


def _project(events: list[dict[str, Any]]) -> PostgresSurfaceMembership:
    active: list[int] = []
    transcript: list[int] = []
    for seq, event in enumerate(events):
        kind, payload = _envelope_kind(event, seq)
        if kind not in _SURFACE:
            _check_non_surface(kind, payload, event, active)
            continue
        data = payload.get("data")
        if not isinstance(data, dict) or not isinstance(data.get("content"), list):
            raise _invalid("known surface event requires a content list")
        operation = event.get("surface_op")
        if not isinstance(operation, dict):
            raise _invalid("surface event requires an operation")
        if operation.get("op") == "append":
            active.append(seq)
            transcript.append(seq)
        elif operation.get("op") == "replace":
            _replace(active, operation, seq)
        else:
            raise _invalid("unsupported surface operation")

    return PostgresSurfaceMembership(
        tuple(events[seq] for seq in active),
        tuple(events[seq] for seq in transcript),
        tuple(events),
    )


async def read_postgres_surface_membership(
    connection: asyncpg.Connection,
    *,
    scope: AuthorizedSurfaceScope,
    session_id: str,
) -> PostgresSurfaceMembership:
    """Read a complete bounded prefix, never a truncated or cross-scope result."""
    rows = await connection.fetch(
        _PREFIX,
        scope.tenant_id,
        scope.project_id,
        scope.account_id,
        session_id,
        _MAX_EVENTS,
        _MAX_WIRE_BYTES,
    )
    if not rows:
        return PostgresSurfaceMembership((), (), ())
    head = rows[0]["next_seq"]
    if head > _MAX_EVENTS:
        raise _invalid("session exceeds the offline replay event limit")
    if head == 0 and len(rows) == 1 and rows[0]["seq"] is None:
        return PostgresSurfaceMembership((), (), ())
    if len(rows) != head:
        raise _invalid("persisted head does not match the complete prefix")
    events: list[dict[str, Any]] = []
    for expected, row in enumerate(rows):
        if row["seq"] != expected:
            raise _invalid("persisted rows are not a contiguous prefix")
        if row["wire"] is None:
            raise _invalid("session exceeds the offline replay byte limit")
        event = json.loads(row["wire"])
        if not isinstance(event, dict):
            raise _invalid("envelope must be a JSON object")
        events.append(event)
    return _project(events)
