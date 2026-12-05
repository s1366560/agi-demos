import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.session_surface_postgres import _project

_GOLDEN = json.loads(
    (
        Path(__file__).resolve().parents[6]
        / "agi-stack/docs/contracts/session-future-event-v1.json"
    ).read_text(encoding="utf-8")
)


def test_future_event_is_preserved_in_journal_only() -> None:
    replay = _project(_GOLDEN["events"])
    assert list(replay.journal) == _GOLDEN["events"]
    assert [event["seq"] for event in replay.active] == _GOLDEN["expected_positions"]
    assert [event["seq"] for event in replay.transcript] == _GOLDEN["expected_positions"]


@pytest.mark.parametrize("case", _GOLDEN["invalid_replacements"], ids=lambda case: case["name"])
def test_invalid_wire_event_is_not_skipped(case) -> None:
    events = [_GOLDEN["events"][0], case["replacement"], _GOLDEN["events"][2]]
    with pytest.raises(RuntimeV2Error):
        _project(events)
