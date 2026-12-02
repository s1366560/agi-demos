"""T1e-1: the host reflection read port keeps membership and repository reads."""

from __future__ import annotations

from datetime import UTC, datetime
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from src.host.operations.agent_package import bridge as bridge_module

pytestmark = pytest.mark.unit

_NOW = datetime(2026, 12, 2, 10, 0, tzinfo=UTC)


async def test_reflection_playbooks_rechecks_membership_and_reads_repository(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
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
    repository = SimpleNamespace(find_by_project=AsyncMock(return_value=[playbook]))
    monkeypatch.setattr(
        "src.infrastructure.adapters.secondary.persistence.sql_playbook_repository."
        "SqlPlaybookRepository",
        lambda _db: repository,
    )
    db = SimpleNamespace(scalar=AsyncMock(return_value="membership-a"))
    ctx = SimpleNamespace(
        user=SimpleNamespace(id="user-a"),
        scope=SimpleNamespace(tenant_id="tenant-a", project_id="project-a"),
        request=SimpleNamespace(app=None),
        db=db,
    )
    bridge = bridge_module.HostBridge(ctx, None, None)  # type: ignore[arg-type]
    monkeypatch.setattr(bridge, "_current", AsyncMock())

    items = await bridge.reflection_playbooks(project_id="project-a", limit=10)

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
    db.scalar.assert_awaited_once()
    repository.find_by_project.assert_awaited_once_with("project-a", limit=10)


async def test_reflection_playbooks_rejects_a_foreign_project(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ctx = SimpleNamespace(
        user=SimpleNamespace(id="user-a"),
        scope=SimpleNamespace(tenant_id="tenant-a", project_id="project-a"),
        request=SimpleNamespace(app=None),
        db=SimpleNamespace(scalar=AsyncMock(return_value=None)),
    )
    bridge = bridge_module.HostBridge(ctx, None, None)  # type: ignore[arg-type]
    monkeypatch.setattr(bridge, "_current", AsyncMock())

    with pytest.raises(bridge_module.OptionalBusinessError):
        await bridge.reflection_playbooks(project_id="project-b", limit=10)
