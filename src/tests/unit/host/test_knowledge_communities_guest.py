"""The communities list is a signed guest command over the existing graph route."""

from types import SimpleNamespace

import pytest

from plugins.business.guest_runtime.binding import bind, reset
from plugins.business.knowledge.guest.commands import list_communities

pytestmark = pytest.mark.unit


class _Port:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, dict[str, object] | None]] = []

    async def http(
        self,
        method: str,
        path: str,
        *,
        body: dict[str, object] | None = None,
        query: dict[str, object] | None = None,
        headers: dict[str, str] | None = None,
    ) -> dict[str, object]:
        del body, headers
        self.calls.append((method, path, query))
        return {
            "status": 200,
            "body": {
                "communities": [{"uuid": "c1", "name": "North"}],
                "total": 1,
                "limit": 50,
                "offset": 0,
            },
        }


async def test_list_communities_reads_the_project_graph_route() -> None:
    port = _Port()
    token = bind(port)
    try:
        result = await list_communities(
            SimpleNamespace(scope=SimpleNamespace(tenant_id="tenant", project_id="project")),
            {"limit": 50, "offset": 0},
            None,
        )
    finally:
        reset(token)

    assert port.calls == [
        (
            "GET",
            "/api/v1/graph/communities/",
            {"limit": 50, "offset": 0, "tenant_id": "tenant", "project_id": "project"},
        )
    ]
    assert result["communities"] == [{"uuid": "c1", "name": "North"}]
    assert result["total"] == 1
