"""Agent host calls stay inside the command grant, including after it is revoked."""

from types import SimpleNamespace

import pytest

from src.host.operations.agent_package.bridge import HostBridge
from src.host.operations.agent_package.channels import channels_from_document
from src.host.operations.business_guest.grant import issue_grant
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
        request=SimpleNamespace(app=None),
        db=None,
    )


def _bridge(operation: str, witness: _Witness | None = None) -> tuple[HostBridge, _Witness]:
    grant = issue_grant(
        plugin_id="memstack-agent",
        release_digest=_DIGEST,
        command_id=operation,
        operation=operation,
        approved_permissions=frozenset({operation}),
    )
    current = witness or _Witness(grant.release_digest, grant.approved_permissions)
    return HostBridge(_context(), grant, current), current  # type: ignore[arg-type]


def test_signed_chat_keeps_its_canvas_store_in_the_package() -> None:
    from pathlib import Path

    signed = Path(__file__).resolve().parents[4] / "plugins/business/agent/ui/signed"
    text = "\n".join(
        path.read_text() for path in signed.rglob("*") if path.suffix in {".ts", ".tsx", ".mjs"}
    )
    assert "web/src/stores/canvasStore" not in text
    assert (signed / "canvasStore.ts").is_file()


def test_agent_channels_cover_every_guest_operation() -> None:
    from plugins.business.agent.guest.dispatch import OPERATIONS, TOOLS
    from src.host.operations.agent_package.channels import agent_channels

    declared = agent_channels()
    assert set(OPERATIONS) == set(declared)
    assert set(TOOLS.values()) <= set(declared)


def test_agent_declaration_cannot_approve_a_new_host_power() -> None:
    base = {
        "schema": "memstack.guest.channels/1",
        "plugin_id": "memstack-agent",
        "operations": {
            "app.agent.list": {
                "http": [{"method": "GET", "path": "/api/v1/admin/pool/status"}],
            }
        },
    }
    with pytest.raises(OptionalBusinessError, match="not allowed"):
        channels_from_document(base)
    headed = {
        **base,
        "operations": {
            "app.agent.list": {
                "http": [
                    {
                        "method": "GET",
                        "path": "/api/v1/agent/conversations",
                        "headers": ["Authorization"],
                    }
                ]
            }
        },
    }
    with pytest.raises(OptionalBusinessError, match="not allowed"):
        channels_from_document(headed)
    writing = {
        **base,
        "operations": {"app.agent.list": {"writes": ["shell"]}},
    }
    with pytest.raises(OptionalBusinessError, match="not allowed"):
        channels_from_document(writing)


async def test_undeclared_http_and_http_bytes_are_rejected(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bridge, _witness = _bridge("app.agent.interactions")

    async def fail(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("undeclared http reached the host")

    monkeypatch.setattr("src.host.operations.agent_package.bridge.invoke_admitted_route", fail)
    monkeypatch.setattr("src.host.operations.agent_package.bridge._invoke_admitted", fail)
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http("POST", "/api/v1/agent/conversations", absolute=True)
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http("DELETE", "/api/v1/artifacts/file")
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http(
            "GET",
            "/api/v1/artifacts/file",
            absolute=True,
            headers={"Authorization": "Bearer secret"},
        )
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http_bytes("/api/v1/admin/pool/status")
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http(
            "GET",
            "/api/v1/projects/other/my-work",
            absolute=True,
        )

    seen: list[tuple[str, str]] = []

    async def route(*_args: object, **kwargs: object) -> tuple[int, dict[str, bool]]:
        seen.append((str(kwargs["method"]), str(kwargs["path"])))
        return 200, {"ok": True}

    async def raw(*_args: object, **kwargs: object) -> tuple[int, str, bytes]:
        seen.append((str(kwargs["method"]), str(kwargs["path"])))
        return 200, "text/plain", b"hello"

    monkeypatch.setattr("src.host.operations.agent_package.bridge.invoke_admitted_route", route)
    monkeypatch.setattr("src.host.operations.agent_package.bridge._invoke_admitted", raw)
    assert (await bridge.http("GET", "/api/v1/artifacts/file", absolute=True))["ok"] is True
    payload = await bridge.http_bytes("/api/v1/artifacts/file/content/bytes")
    assert payload["content_type"] == "text/plain"
    assert seen == [
        ("GET", "/api/v1/artifacts/file"),
        ("GET", "/api/v1/artifacts/file/content/bytes"),
    ]


async def test_project_path_and_query_use_the_admitted_project(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bridge, _witness = _bridge("app.agent.activity.read")
    seen: list[tuple[str, object]] = []

    async def route(*_args: object, **kwargs: object) -> tuple[int, dict[str, bool]]:
        seen.append((str(kwargs["path"]), kwargs["query"]))
        return 200, {"ok": True}

    monkeypatch.setattr("src.host.operations.agent_package.bridge.invoke_admitted_route", route)
    assert (await bridge.http("GET", "my-work", project_route=True))["ok"] is True
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http("GET", "/api/v1/projects/other/my-work", absolute=True)
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http("GET", "my-work", project_route=True, query={"project_id": "other"})
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await bridge.http(
            "GET",
            "/api/v1/tenants/other/projects/project/pool/instances/chat",
            absolute=True,
        )
    assert seen == [("/api/v1/projects/project/my-work", {"project_id": "project"})]
    pool = "/api/v1/tenants/tenant/projects/project/pool/instances/chat"
    lifecycle, _lifecycle_witness = _bridge("app.agent.lifecycle.control")
    assert (await lifecycle.http("GET", pool, absolute=True))["ok"] is True
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await lifecycle.http(
            "GET", pool.replace("/tenants/tenant/", "/tenants/other/"), absolute=True
        )
    with pytest.raises(OptionalBusinessError, match="not granted"):
        await lifecycle.http(
            "GET", pool.replace("/projects/project/", "/projects/other/"), absolute=True
        )


async def test_release_or_permission_change_stops_a_running_agent_guest(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def route(*_args: object, **_kwargs: object) -> tuple[int, dict[str, bool]]:
        return 200, {"ok": True}

    monkeypatch.setattr("src.host.operations.agent_package.bridge.invoke_admitted_route", route)
    bridge, witness = _bridge("app.agent.list")
    assert (await bridge.http("GET", "conversations"))["ok"] is True

    witness.digest = "sha256:" + "b" * 64
    with pytest.raises(OptionalBusinessError, match="no longer valid") as updated:
        await bridge.http("GET", "conversations")
    assert updated.value.code == "forbidden"

    witness.digest = _DIGEST
    witness.permissions = frozenset({"tools.execute"})
    with pytest.raises(OptionalBusinessError, match="no longer valid") as revoked:
        await bridge.stream({}, None)
    assert revoked.value.code == "forbidden"


async def test_list_command_cannot_start_a_turn() -> None:
    bridge, _witness = _bridge("app.agent.list")
    with pytest.raises(OptionalBusinessError, match="write") as denied:
        await bridge.stream({}, None)
    assert denied.value.code == "forbidden"


async def test_missing_grant_is_rejected(monkeypatch: pytest.MonkeyPatch) -> None:
    from src.host.operations.agent_package.runtime import run_agent_command
    from src.host.operations.business_guest.runtime import run_business_command

    async def spawned(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("guest started without a grant")

    monkeypatch.setattr(
        "src.host.operations.agent_package.runtime.asyncio.create_subprocess_exec", spawned
    )
    monkeypatch.setattr(
        "src.host.operations.business_guest.runtime.asyncio.create_subprocess_exec", spawned
    )
    application = _context()
    with pytest.raises(OptionalBusinessError, match="grant is required") as agent:
        await run_agent_command(application, "app.agent.list", {}, None)  # type: ignore[arg-type]
    assert agent.value.code == "forbidden"
    with pytest.raises(OptionalBusinessError, match="grant is required") as business:
        await run_business_command(
            application,  # type: ignore[arg-type]
            "memstack-workspace",
            "app.workspace.directory.read",
            {},
            None,
        )
    assert business.value.code == "forbidden"
