from dataclasses import replace
from unittest.mock import AsyncMock

import pytest

from src.infrastructure.plugins.v2.legacy_session_archive import capture_legacy_session_archive
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.session_event_log_types import (
    SessionEventCursorV2,
    SessionEventRecordV2,
)


def _record(event_id: str, *, counter: int = 2, conversation: str = "c1") -> SessionEventRecordV2:
    return SessionEventRecordV2(
        event_id=event_id,
        conversation_id=conversation,
        message_id="message-1",
        event_type="user_message",
        event_data={"content": "prompt"},
        cursor=SessionEventCursorV2(event_time_us=1000, event_counter=counter),
    )


@pytest.mark.parametrize(
    "rows",
    [
        [_record("first", counter=2), _record("later", counter=1)],
        [_record("first"), _record("first", counter=3)],
        [_record("first"), _record("later", counter=2)],
        [_record("first", conversation="another")],
    ],
)
async def test_refuses_ambiguous_archive_source(rows: list[SessionEventRecordV2]) -> None:
    store = AsyncMock()
    store.read_events.return_value = rows
    with pytest.raises(RuntimeV2Error, match="unique IDs and strictly ordered cursors"):
        await capture_legacy_session_archive(store, authorized_conversation_id="c1")
    store.read_events.assert_awaited_once_with(conversation_id="c1", after=None, limit=2049)


async def test_refuses_partial_capture_instead_of_requesting_more_pages() -> None:
    store = AsyncMock()
    store.read_events.return_value = [_record("unused")] * 2049
    with pytest.raises(RuntimeV2Error, match="truncate"):
        await capture_legacy_session_archive(store, authorized_conversation_id="c1")
    store.read_events.assert_awaited_once()


@pytest.mark.parametrize(
    ("fields", "reason"),
    [
        ({"role": "assistant", "content": "", "tool_calls": ["bad"]}, "unsupported tool call"),
        ({"role": "assistant", "content": "", "name": "named-role"}, "unsupported fields"),
        (
            {"role": "user", "content": [{"type": "text", "text": "still a list"}]},
            "text content only",
        ),
    ],
)
async def test_does_not_silently_remove_unsupported_model_fields(fields, reason) -> None:
    store = AsyncMock()
    store.read_events.return_value = [
        replace(
            _record("one"),
            event_type="model_message_committed",
            event_data={"model_message": fields},
        )
    ]
    with pytest.raises(RuntimeV2Error, match=reason):
        await capture_legacy_session_archive(store, authorized_conversation_id="c1")
