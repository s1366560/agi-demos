"""T1e-1: the package application projects reflection repository records."""

from __future__ import annotations

from datetime import UTC, datetime
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from plugins.business.agent.backend.builtin.reflection_application import (
    playbooks_payload,
    verdicts_payload,
)

pytestmark = pytest.mark.unit

_NOW = datetime(2026, 12, 2, 10, 0, tzinfo=UTC)


def _services(*, playbooks: list[object], verdicts: list[object]) -> SimpleNamespace:
    return SimpleNamespace(
        playbooks=SimpleNamespace(find_by_project=AsyncMock(return_value=playbooks)),
        verdicts=SimpleNamespace(list_for_project=AsyncMock(return_value=verdicts)),
    )


async def test_playbooks_payload_projects_the_stored_record() -> None:
    playbook = SimpleNamespace(
        id="playbook-a",
        project_id="project-a",
        name="Retry loops",
        status=SimpleNamespace(value="active"),
        trigger=SimpleNamespace(
            description="Repeated failures",
            friction_kinds=("retry",),
            lane_transitions=(("backlog", "doing"),),
        ),
        steps=(SimpleNamespace(order=1, instruction="Inspect logs", rationale="Find the cause"),),
        hit_count=3,
        last_used_at=_NOW,
        created_at=_NOW,
        updated_at=_NOW,
    )
    services = _services(playbooks=[playbook], verdicts=[])

    items = await playbooks_payload(services, project_id="project-a", limit=10)  # type: ignore[arg-type]

    assert items == [
        {
            "id": "playbook-a",
            "project_id": "project-a",
            "name": "Retry loops",
            "status": "active",
            "trigger": {
                "description": "Repeated failures",
                "friction_kinds": ["retry"],
                "lane_transitions": [["backlog", "doing"]],
            },
            "steps": [{"order": 1, "instruction": "Inspect logs", "rationale": "Find the cause"}],
            "hit_count": 3,
            "last_used_at": "2026-12-02T10:00:00+00:00",
            "created_at": "2026-12-02T10:00:00+00:00",
            "updated_at": "2026-12-02T10:00:00+00:00",
        }
    ]
    services.playbooks.find_by_project.assert_awaited_once_with("project-a", limit=10)


async def test_verdicts_payload_projects_the_stored_record() -> None:
    row = SimpleNamespace(
        id="verdict-a",
        project_id="project-a",
        verdict=SimpleNamespace(
            action=SimpleNamespace(value="apply"),
            playbook_id="playbook-a",
            rationale="Matched the trigger",
            proposed_playbook={"name": "Retry loops"},
        ),
        created_at=_NOW,
    )
    services = _services(playbooks=[], verdicts=[row])

    items = await verdicts_payload(services, project_id="project-a", limit=10)  # type: ignore[arg-type]

    assert items == [
        {
            "id": "verdict-a",
            "project_id": "project-a",
            "action": "apply",
            "playbook_id": "playbook-a",
            "rationale": "Matched the trigger",
            "proposed_payload": {"name": "Retry loops"},
            "created_at": "2026-12-02T10:00:00+00:00",
        }
    ]
    services.verdicts.list_for_project.assert_awaited_once_with("project-a", limit=10)
