"""Streaming frames present the admission ticket instead of verifying the archive again."""

from types import SimpleNamespace

import pytest

from src.host.packages.release_pin import AgentPackagePin
from src.host.runtime.admission_ticket import issue_admission_ticket
from src.infrastructure.adapters.primary.web.routers.optional_business_http_v2 import (
    OptionalBusinessCommandV2,
    _package_stream,
)
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

pytestmark = pytest.mark.unit

DIGEST = "sha256:" + "ab" * 32


def _pin() -> AgentPackagePin:
    return AgentPackagePin(
        tenant_id="tenant",
        project_id="project",
        plugin_id="memstack-knowledge",
        version="1.4.1",
        digest=DIGEST,
        authorization_epoch=4,
    )


async def test_stream_frames_present_the_admitted_ticket_without_reverification(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pin = _pin()
    package = SimpleNamespace(plugin_id=pin.plugin_id, digest=pin.digest, contribution=None)
    calls = {"auth": 0, "present": 0, "verify": 0}

    class Service:
        actor_id = "user-1"
        scope = ScopeBindingV2(tenant_id=pin.tenant_id, project_id=pin.project_id)

        async def pin_active_release(
            self, *_args: object, **_kwargs: object
        ) -> tuple[object, object]:
            return pin, package

        async def pinned_package(self, *_args: object, **_kwargs: object) -> None:
            calls["verify"] += 1
            raise AssertionError("stream re-verified the archive")

        async def present_admission(self, ticket: object) -> None:
            calls["present"] += 1
            assert getattr(ticket, "digest", None) == pin.digest
            assert getattr(ticket, "user_id", None) == self.actor_id
            assert getattr(ticket, "authorization_epoch", None) == pin.authorization_epoch

        async def call_active(
            self, plugin: str, operation: object, **kwargs: object
        ) -> dict[str, bool]:
            assert plugin == pin.plugin_id
            assert kwargs["admitted"] is pin
            assert kwargs["admitted_package"] is package
            assert kwargs["application_command"] == "list-memories"
            assert kwargs["check_access"] is not None
            result = await operation(package)  # type: ignore[operator]
            return result

    async def authorize(*_args: object, **_kwargs: object) -> None:
        calls["auth"] += 1

    async def stream_operation(
        _package: object,
        _scope: object,
        _body: object,
        progress: object,
        _application: object,
    ) -> dict[str, bool]:
        await progress({"seq": 1})  # type: ignore[operator]
        await progress({"seq": 2})  # type: ignore[operator]
        return {"ok": True}

    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.routers.optional_business_http_v2._authorize_execution",
        authorize,
    )
    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.routers.optional_business_http_v2._service",
        lambda *_args, **_kwargs: Service(),
    )
    monkeypatch.setattr(
        "src.infrastructure.adapters.primary.web.routers.optional_business_http_v2._stream_operation",
        stream_operation,
    )

    class Request:
        async def is_disconnected(self) -> bool:
            return False

    body = OptionalBusinessCommandV2(
        tenant_id="tenant",
        project_id="project",
        command_id="list-memories",
        expected_digest=DIGEST,
    )
    response = await _package_stream(
        "memstack-knowledge",
        body,
        Request(),  # type: ignore[arg-type]
        SimpleNamespace(id="user-1"),  # type: ignore[arg-type]
        SimpleNamespace(),  # type: ignore[arg-type]
    )
    frames = [chunk async for chunk in response.body_iterator]
    assert calls == {"auth": 4, "present": 3, "verify": 0}
    assert b'"type": "progress"' in frames[0]
    assert b'"type": "result"' in frames[-1]


async def test_present_admission_rejects_a_revoked_epoch_without_opening_the_archive(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from src.host.packages.project_plugin_installation import ProjectPluginInstallationService

    scope = ScopeBindingV2(tenant_id="tenant", project_id="project")
    service = ProjectPluginInstallationService(SimpleNamespace(), scope, (), actor_id="user-1")  # type: ignore[arg-type]
    ticket = issue_admission_ticket(user_id="user-1", pin=_pin())

    async def state(_plugin: str) -> SimpleNamespace:
        return SimpleNamespace(enabled=True, active="1.4.1", authorization_epoch=5)

    async def opened(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("revocation check opened the archive")

    service._state = state  # type: ignore[method-assign]
    service._verified = opened  # type: ignore[method-assign]
    monkeypatch.setattr(
        "src.host.packages.project_plugin_installation.admit_package",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(
            AssertionError("archive was admitted again")
        ),
    )
    with pytest.raises(OptionalBusinessError, match="authorization has ended") as denied:
        await service.present_admission(ticket)
    assert denied.value.code == "not_enabled"


class _Governance:
    def __init__(self, revoked: bool = False, scan: str = "passed") -> None:
        self.revoked = revoked
        self.security_scan_status = scan

    def one_or_none(self) -> "_Governance | None":
        return self


def _service(active: str, *, revoked: bool = False, scan: str = "passed") -> object:
    from src.host.packages.project_plugin_installation import ProjectPluginInstallationService

    scope = ScopeBindingV2(tenant_id="tenant", project_id="project")
    service = ProjectPluginInstallationService(SimpleNamespace(), scope, (), actor_id="user-1")  # type: ignore[arg-type]
    statements: list[object] = []

    async def state(_plugin: str) -> SimpleNamespace:
        return SimpleNamespace(enabled=True, active=active, authorization_epoch=4)

    async def scalar(statement: object) -> str:
        statements.append(statement)
        return DIGEST

    async def execute(_statement: object) -> _Governance:
        return _Governance(revoked, scan)

    async def opened(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("ticket presentation opened the archive")

    service._state = state  # type: ignore[method-assign]
    service._verified = opened  # type: ignore[method-assign]
    service.db = SimpleNamespace(scalar=scalar, execute=execute)  # type: ignore[assignment]
    service.statements = statements  # type: ignore[attr-defined]
    return service


async def test_present_admission_accepts_the_recorded_digest() -> None:
    service = _service("1.4.1")
    await service.present_admission(issue_admission_ticket(user_id="user-1", pin=_pin()))  # type: ignore[attr-defined]
    compiled = str(service.statements[0])  # type: ignore[attr-defined]
    assert "digest" in compiled
    assert "archive" not in compiled


async def test_present_admission_keeps_the_pinned_release_across_an_upgrade() -> None:
    service = _service("2.0.0")
    await service.present_admission(issue_admission_ticket(user_id="user-1", pin=_pin()))  # type: ignore[attr-defined]


async def test_present_admission_rejects_a_marketplace_revocation_without_the_archive() -> None:
    service = _service("1.4.1", revoked=True)
    with pytest.raises(OptionalBusinessError, match="revoked") as denied:
        await service.present_admission(issue_admission_ticket(user_id="user-1", pin=_pin()))  # type: ignore[attr-defined]
    assert denied.value.code == "revoked"


async def test_present_admission_rejects_a_failed_security_scan() -> None:
    service = _service("1.4.1", scan="failed")
    with pytest.raises(OptionalBusinessError, match="security scan") as denied:
        await service.present_admission(issue_admission_ticket(user_id="user-1", pin=_pin()))  # type: ignore[attr-defined]
    assert denied.value.code == "scan_failed"


async def test_notification_ticket_requires_the_current_release_and_current_publisher_trust() -> (
    None
):
    from unittest.mock import AsyncMock

    ticket = issue_admission_ticket(user_id="user-1", pin=_pin())
    retired = _service("2.0.0")
    with pytest.raises(OptionalBusinessError, match="retired"):
        await retired.present_admission(ticket, require_active=True)
    active = _service("1.4.1")
    active.keys = ("current",)
    active.reviewed_release = AsyncMock(return_value=SimpleNamespace(digest=ticket.digest))
    await active.present_admission(ticket, require_active=True, verified_keys=("old",))
    active.reviewed_release.assert_awaited_once_with(ticket.plugin_id, ticket.version)
    active.reviewed_release.reset_mock()
    await active.present_admission(ticket, require_active=True, verified_keys=("current",))
    active.reviewed_release.assert_not_awaited()
    active.reviewed_release.side_effect = ValueError("bad signature")
    with pytest.raises(OptionalBusinessError, match="publisher trust"):
        await active.present_admission(ticket, require_active=True, verified_keys=("old",))


@pytest.mark.parametrize("queued", [True, False], ids=["in-flight", "idle"])
async def test_notification_revocation_closes_before_delivery_or_heartbeat(queued: bool) -> None:
    import asyncio
    import json
    from unittest.mock import AsyncMock

    from fastapi import HTTPException

    from src.infrastructure.adapters.primary.web.routers.optional_business_http_v2 import (
        _stream_frames,
    )

    queue = asyncio.Queue()
    if queued:
        await queue.put({"type": "progress", "data": {"secret": "old"}})
    check = AsyncMock(side_effect=HTTPException(403, "Project permission withdrawn"))
    request = SimpleNamespace(is_disconnected=AsyncMock(return_value=False))
    assert [json.loads(frame) async for frame in _stream_frames(queue, request, check)] == [
        {
            "type": "error",
            "code": "forbidden",
            "status": 403,
            "detail": "Project permission withdrawn",
        }
    ]
