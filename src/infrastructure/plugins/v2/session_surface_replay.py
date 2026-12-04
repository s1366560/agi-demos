"""Offline, full-prefix SessionSurface replay for explicit imported operations.

This projector is not used by the live Python Agent or paginated HTTP queries.
Each imported record carries the Rust-compatible ordinal assigned to its full
Python cursor order. UUIDs identify source records but are never used as positions.
"""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from typing import Any

from .runtime import RuntimeV2Error
from .session_event_log import decode_model_message_v2
from .session_event_log_types import SessionEventCursorV2, SessionEventRecordV2


@dataclass(frozen=True)
class AppendSurface:
    """Add a model-visible record at the tail."""


@dataclass(frozen=True)
class ReplaceSurface:
    """Replace exactly the named contiguous span in active surface order."""

    start_seq: int
    end_seq: int
    shadowed_seqs: tuple[int, ...]


@dataclass(frozen=True)
class SurfaceInput:
    """One ordered-ledger input, including non-model-visible records."""

    seq: int
    record: SessionEventRecordV2
    operation: AppendSurface | ReplaceSurface | None


@dataclass(frozen=True)
class SurfaceNode:
    """Model-visible message with its original source identity and position."""

    seq: int
    event_id: str
    message: dict[str, Any]


@dataclass(frozen=True)
class SurfaceReplay:
    """Separate model projection and append-only human transcript."""

    active: tuple[SurfaceNode, ...]
    transcript: tuple[SurfaceNode, ...]


def _invalid(reason: str) -> RuntimeV2Error:
    return RuntimeV2Error("invalid_surface_replay", reason)


def _replace(active: list[SurfaceNode], operation: ReplaceSurface, node: SurfaceNode) -> None:
    positions = {candidate.seq: i for i, candidate in enumerate(active)}
    start = positions.get(operation.start_seq)
    end = positions.get(operation.end_seq)
    if start is None or end is None or start > end:
        raise _invalid("replacement boundaries are not an ordered active span")
    if tuple(candidate.seq for candidate in active[start : end + 1]) != operation.shadowed_seqs:
        raise _invalid("replacement does not name the exact active span")
    active[start : end + 1] = [node]


def _model_node(item: SurfaceInput) -> SurfaceNode | None:
    record = item.record
    message = decode_model_message_v2(record)
    if message is None:
        return None
    return SurfaceNode(item.seq, record.event_id, message)


def replay_surface(
    events: Sequence[SurfaceInput], *, through: SessionEventCursorV2 | None = None
) -> SurfaceReplay:
    """Fold a complete conversation prefix through an inclusive cursor, or all records.

    To inspect a later checkpoint, replay the full prefix again. A suffix is
    insufficient: a replacement after a checkpoint can shadow earlier nodes.
    """
    active: list[SurfaceNode] = []
    transcript: list[SurfaceNode] = []
    ids: set[str] = set()
    after: SessionEventCursorV2 | None = None
    conversation: str | None = None
    for expected_seq, item in enumerate(sorted(events, key=lambda item: item.record.cursor)):
        record = item.record
        if through is not None and record.cursor > through:
            break
        if item.seq != expected_seq:
            raise _invalid("surface replay requires an ordered prefix from sequence zero")
        if after is not None and after >= record.cursor:
            raise _invalid("surface replay cursor is not strictly increasing")
        if record.event_id in ids or not record.event_id:
            raise _invalid("surface replay event IDs must be non-empty and unique")
        if conversation is not None and record.conversation_id != conversation:
            raise _invalid("surface replay cannot mix conversations")
        ids.add(record.event_id)
        after = record.cursor
        conversation = record.conversation_id

        node = _model_node(item)
        if node is None and item.operation is None:
            continue
        if node is None or item.operation is None:
            raise _invalid("surface operation requires exactly one model-visible record")
        if isinstance(item.operation, AppendSurface):
            active.append(node)
            transcript.append(node)
        else:
            _replace(active, item.operation, node)
    return SurfaceReplay(tuple(active), tuple(transcript))
