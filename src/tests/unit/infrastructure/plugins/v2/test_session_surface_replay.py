"""Offline Python/Rust exact-span Replace fixture."""

from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path
from typing import Any

import pytest

from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.session_event_log_types import (
    SessionEventCursorV2,
    SessionEventRecordV2,
)
from src.infrastructure.plugins.v2.session_surface_replay import (
    AppendSurface,
    ReplaceSurface,
    SurfaceInput,
    replay_surface,
)


def _fixture() -> tuple[dict[str, Any], list[SurfaceInput]]:
    path = (
        Path(__file__).resolve().parents[6]
        / "agi-stack/docs/contracts/session-replace-replay-v1.json"
    )
    data = json.loads(path.read_text(encoding="utf-8"))
    records: list[SurfaceInput] = []
    for item in data["events"]:
        op = item["surface_op"]
        operation = (
            AppendSurface()
            if op["op"] == "append"
            else ReplaceSurface(op["start_seq"], op["end_seq"], tuple(op["shadowed_seqs"]))
        )
        records.append(
            SurfaceInput(
                item["rust_seq"],
                SessionEventRecordV2(
                    event_id=item["event_id"],
                    conversation_id="conversation-a",
                    message_id="fixture",
                    event_type=item["python_type"],
                    event_data=item["python_data"],
                    cursor=SessionEventCursorV2(
                        event_time_us=item["event_time_us"],
                        event_counter=item["event_counter"],
                    ),
                ),
                operation,
            )
        )
    return data, records


@pytest.mark.unit
def test_exact_span_replace_keeps_transcript_and_replays_through_checkpoint() -> None:
    data, records = _fixture()
    through = next(
        item.record.cursor
        for item in records
        if item.record.event_id == data["checkpoint_event_id"]
    )
    snapshot = replay_surface(records, through=through)
    assert [node.event_id for node in snapshot.active] == data["expected_checkpoint"]
    assert (
        snapshot.active[1].message["tool_calls"][0]["id"]
        == snapshot.active[2].message["tool_call_id"]
    )

    final = replay_surface(records)
    assert [node.event_id for node in final.active] == data["expected_active"]
    assert final.active[1].message == {"role": "user", "content": "Colors listed: blue and green."}
    assert [node.event_id for node in final.transcript] == data["expected_transcript"]
    with pytest.raises(RuntimeV2Error, match="prefix from sequence zero"):
        replay_surface([item for item in records if item.record.cursor > through])


@pytest.mark.unit
def test_invalid_shadowing_and_mixed_origins_are_rejected() -> None:
    _, records = _fixture()
    malformed = [
        replace(item, operation=ReplaceSurface(1, 2, (2, 1))) if item.seq == 3 else item
        for item in records
    ]
    with pytest.raises(RuntimeV2Error, match="exact active span"):
        replay_surface(malformed)
    crossed = [
        replace(item, record=replace(item.record, conversation_id="foreign"))
        if item.seq == 1
        else item
        for item in records
    ]
    with pytest.raises(RuntimeV2Error, match="mix conversations"):
        replay_surface(crossed)
