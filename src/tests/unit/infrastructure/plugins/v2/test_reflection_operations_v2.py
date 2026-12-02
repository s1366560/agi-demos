"""T1e-1: reflection guest handlers read through the host port."""

from __future__ import annotations

from typing import Any

import pytest

from plugins.business.agent.backend import reflection_operations
from plugins.business.agent.guest.binding import bind, reset

pytestmark = pytest.mark.unit


class _Port:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, int]] = []

    async def reflection_playbooks(self, *, project_id: str, limit: int) -> list[dict[str, Any]]:
        self.calls.append(("playbooks", project_id, limit))
        return [{"id": "playbook-a"}]

    async def reflection_verdicts(self, *, project_id: str, limit: int) -> list[dict[str, Any]]:
        self.calls.append(("verdicts", project_id, limit))
        return [{"id": "verdict-a"}]


async def test_reflection_playbooks_handler_reads_through_the_port() -> None:
    port = _Port()
    token = bind(port)  # type: ignore[arg-type]
    try:
        result = await reflection_operations.playbooks(
            object(), {"project_id": "project-a", "limit": 25}, None
        )
    finally:
        reset(token)

    assert result == {"items": [{"id": "playbook-a"}]}
    assert port.calls == [("playbooks", "project-a", 25)]


async def test_reflection_verdicts_handler_reads_through_the_port() -> None:
    port = _Port()
    token = bind(port)  # type: ignore[arg-type]
    try:
        result = await reflection_operations.verdicts(
            object(), {"project_id": "project-a", "limit": 50}, None
        )
    finally:
        reset(token)

    assert result == {"items": [{"id": "verdict-a"}]}
    assert port.calls == [("verdicts", "project-a", 50)]
