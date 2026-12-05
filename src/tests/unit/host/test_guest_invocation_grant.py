"""Secondary host calls stay inside the command that admitted the guest."""

from types import SimpleNamespace

import pytest

from src.host.operations.business_guest.bridge import HostBridge
from src.host.operations.business_guest.data_plane import data_registered
from src.host.operations.business_guest.grant import CHANNELS, issue_grant
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

pytestmark = pytest.mark.unit

_DIGEST = "sha256:" + "a" * 64


class _Witness:
    def __init__(self, digest: str, permissions: frozenset[str]) -> None:
        self.digest = digest
        self.permissions = permissions

    async def current(self) -> tuple[str, frozenset[str]]:
        return self.digest, self.permissions


def _context() -> SimpleNamespace:
    return SimpleNamespace(
        user=SimpleNamespace(id="user"),
        scope=SimpleNamespace(tenant_id="tenant", project_id="project"),
        request=None,
    )


def _knowledge_bridge(witness: _Witness | None = None) -> tuple[HostBridge, _Witness]:
    grant = issue_grant(
        plugin_id="memstack-knowledge",
        release_digest=_DIGEST,
        command_id="list-memories",
        operation="app.knowledge.memories.read",
        approved_permissions=frozenset({"app.knowledge.memories.read", "tools.execute"}),
    )
    current = witness or _Witness(grant.release_digest, grant.approved_permissions)
    return HostBridge(_context(), grant, current), current  # type: ignore[arg-type]


def test_granted_data_names_belong_to_that_plugin() -> None:
    for operation, channel in CHANNELS.items():
        for name in channel.data:
            assert data_registered(channel.plugin_id, name), (operation, name)
            for other in CHANNELS.values():
                if other.plugin_id != channel.plugin_id:
                    assert not data_registered(other.plugin_id, name)


async def test_knowledge_guest_cannot_apply_a_billing_plan(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    called = False

    async def data(*_args: object, **_kwargs: object) -> dict[str, object]:
        nonlocal called
        called = True
        return {"ok": True}

    monkeypatch.setattr(
        "src.host.operations.business_guest.data_plane.invoke_data", data, raising=False
    )
    bridge, _witness = _knowledge_bridge()
    with pytest.raises(OptionalBusinessError, match="not granted") as denied:
        await bridge.data("billing.plan.apply", {"plan": "enterprise"})
    assert denied.value.code == "forbidden"
    assert called is False


async def test_command_cannot_use_another_plugins_data_capability() -> None:
    bridge, _witness = _knowledge_bridge()
    with pytest.raises(OptionalBusinessError, match="not granted") as denied:
        await bridge.data("workspace.core", {"workspace": "w"})
    assert denied.value.code == "forbidden"


async def test_undeclared_http_path_method_and_header_are_rejected(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bridge, _witness = _knowledge_bridge()

    async def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("undeclared http reached the host")

    monkeypatch.setattr("src.host.operations.business_guest.bridge.admitted_client", fail)
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http("GET", "/api/v1/billing/plan")
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http("POST", "/api/v1/memories/")
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http("GET", "/api/v1/memories/", headers={"Authorization": "Bearer secret"})

    class _Response:
        def __init__(self) -> None:
            self.status_code = 200
            self.content = b"{}"
            self.headers: dict[str, str] = {}

        def json(self) -> dict[str, bool]:
            return {"ok": True}

    class _Client:
        async def request(self, method: str, path: str, **_kwargs: object) -> _Response:
            assert method == "GET"
            assert path == "/api/v1/memories/"
            return _Response()

        async def __aenter__(self) -> "_Client":
            return self

        async def __aexit__(self, *_exc: object) -> bool:
            return False

    monkeypatch.setattr(
        "src.host.operations.business_guest.bridge.admitted_client", lambda _ctx: _Client()
    )
    assert (await bridge.http("GET", "/api/v1/memories/", headers={"X-Tenant-ID": "tenant"}))[
        "body"
    ] == {"ok": True}


async def test_project_path_parameter_is_bound_to_the_admitted_project() -> None:
    from src.host.operations.business_guest.grant import ensure_http

    grant = issue_grant(
        plugin_id="memstack-workspace",
        release_digest=_DIGEST,
        command_id="overview",
        operation="app.workspace.overview.read",
        approved_permissions=frozenset({"app.workspace.overview.read"}),
    )
    ensure_http(
        grant,
        "GET",
        "/api/v1/projects/project",
        None,
        tenant_id="tenant",
        project_id="project",
    )
    with pytest.raises(OptionalBusinessError, match="not granted"):
        ensure_http(
            grant,
            "GET",
            "/api/v1/projects/other",
            None,
            tenant_id="tenant",
            project_id="project",
        )


async def test_release_update_or_permission_revoke_stops_later_capabilities(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def data(*_args: object, **_kwargs: object) -> dict[str, bool]:
        return {"ok": True}

    monkeypatch.setattr("src.host.operations.business_guest.data_plane.invoke_data", data)
    bridge, witness = _knowledge_bridge()
    assert await bridge.data("knowledge.memories.rows", {}) == {"ok": True}

    witness.digest = "sha256:" + "b" * 64
    with pytest.raises(OptionalBusinessError, match="no longer valid") as updated:
        await bridge.data("knowledge.memories.rows", {})
    assert updated.value.code == "forbidden"

    witness.digest = _DIGEST
    witness.permissions = frozenset({"tools.execute"})
    with pytest.raises(OptionalBusinessError, match="no longer valid") as revoked:
        await bridge.data("knowledge.memory.record", {"id": "memory"})
    assert revoked.value.code == "forbidden"


async def test_collaboration_backend_uses_the_registered_guest_handler(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from plugins.business.workspace.backend.collaboration import WORKSPACE_COLLABORATION_OPERATIONS
    from plugins.business.workspace.guest.commands import collaboration_handler
    from src.host.operations.business_guest.grant import identify_guest_handler

    seen: list[tuple[str, str]] = []

    async def spy(
        _ctx: object, handler: object, _payload: object, _progress: object
    ) -> dict[str, bool]:
        seen.append(identify_guest_handler(handler))
        return {"ok": True}

    monkeypatch.setattr("src.host.operations.business_guest.loopback.call_in_guest", spy)
    for name, operation in WORKSPACE_COLLABORATION_OPERATIONS.items():
        topic, verb = name.removeprefix("app.workspace.").split(".")
        fresh = collaboration_handler(topic, write=verb == "write")
        with pytest.raises(OptionalBusinessError, match="unknown guest command"):
            identify_guest_handler(fresh)
        assert await operation(None, {}, None) == {"ok": True}  # type: ignore[arg-type]
        assert seen[-1] == ("memstack-workspace", name)
