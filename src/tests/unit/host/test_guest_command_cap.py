"""Guest commands share a per-user project cap and leave the publish slot alone."""

from collections.abc import Iterator
from contextlib import contextmanager
from types import SimpleNamespace

import pytest

from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.host.runtime.guest_commands import GUEST_COMMANDS_PER_USER_PROJECT, admit_guest_command
from src.infrastructure.adapters.primary.web.routers.optional_business_http_v2 import _http
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

pytestmark = pytest.mark.unit


def _package() -> SimpleNamespace:
    return SimpleNamespace(
        plugin_id="memstack-agent",
        digest="sha256:" + "e" * 64,
        worker=None,
        contribution=SimpleNamespace(storage=None),
        services=SimpleNamespace(requires=()),
    )


def _service(user: str, project: str) -> ProjectPluginInstallationService:
    scope = ScopeBindingV2(tenant_id="tenant", project_id=project)
    service = ProjectPluginInstallationService(SimpleNamespace(), scope, (), actor_id=user)  # type: ignore[arg-type]

    async def pins(*_args: object, **_kwargs: object) -> dict[str, object]:
        return {}

    service.resolve_service_pins = pins  # type: ignore[method-assign]
    return service


@contextmanager
def _held(user: str, project: str, count: int) -> Iterator[None]:
    entered = [admit_guest_command(user, project) for _ in range(count)]
    for item in entered:
        item.__enter__()
    try:
        yield
    finally:
        for item in reversed(entered):
            item.__exit__(None, None, None)


@contextmanager
def _held_kind(user: str, scope_id: str, count: int) -> Iterator[None]:
    entered = [admit_guest_command(user, scope_id, kind="tenant") for _ in range(count)]
    for item in entered:
        item.__enter__()
    try:
        yield
    finally:
        for item in reversed(entered):
            item.__exit__(None, None, None)


async def test_seventeenth_guest_command_returns_too_many_requests(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def publish_slot(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("guest command took the publish slot")

    monkeypatch.setattr(
        "src.host.packages.project_plugin_installation.admit_package_call", publish_slot
    )
    user, project = "cap-user", "cap-project"
    service = _service(user, project)

    async def operation() -> dict[str, bool]:
        return {"ok": True}

    with _held(user, project, GUEST_COMMANDS_PER_USER_PROJECT):
        with pytest.raises(OptionalBusinessError, match="concurrency") as denied:
            await service.run_guest(
                _package(),  # type: ignore[arg-type]
                operation,
                recheck=service.resolve_service_pins,
                occupy_slot=False,
            )
        assert denied.value.code == "busy"
        assert _http(denied.value).status_code == 429
        other = _service("someone-else", project)
        assert await other.run_guest(
            _package(),  # type: ignore[arg-type]
            operation,
            recheck=other.resolve_service_pins,
            occupy_slot=False,
        ) == {"ok": True}

    assert await service.run_guest(
        _package(),  # type: ignore[arg-type]
        operation,
        recheck=service.resolve_service_pins,
        occupy_slot=False,
    ) == {"ok": True}


async def test_seventeenth_tenant_command_returns_too_many_requests(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from fastapi import HTTPException

    from src.host.transport import tenant_packages

    user = SimpleNamespace(id="tenant-user", is_active=True)
    body = tenant_packages.Command(
        tenant_id="tenant-1",
        expected_digest="sha256:" + "a" * 64,
        command_id="read-account",
        payload=None,
    )
    ran = 0

    async def allow(*_args: object, **_kwargs: object) -> dict[str, bool]:
        return {"can_execute": True}

    class Packages:
        def __init__(self) -> None:
            from src.infrastructure.plugins.v2.signed_optional_business_v2 import TenantBindingV2

            self.scope = TenantBindingV2(tenant_id="tenant-1")  # type: ignore[call-arg]

        async def active(self, *_args: object, **_kwargs: object) -> SimpleNamespace:
            return SimpleNamespace()

    async def command(*_args: object, **_kwargs: object) -> dict[str, bool]:
        nonlocal ran
        ran += 1
        return {"ok": True}

    monkeypatch.setattr(tenant_packages, "access", allow)
    monkeypatch.setattr(tenant_packages, "service", lambda *_args, **_kwargs: Packages())
    monkeypatch.setattr(tenant_packages, "tenant_command", command)

    with _held(user.id, "tenant-1", GUEST_COMMANDS_PER_USER_PROJECT):
        assert await tenant_packages.commands(
            "memstack-billing",
            body,
            SimpleNamespace(),  # type: ignore[arg-type]
            user,  # type: ignore[arg-type]
            SimpleNamespace(),  # type: ignore[arg-type]
        ) == {"ok": True}
    assert ran == 1

    with (
        _held_kind(user.id, "tenant-1", GUEST_COMMANDS_PER_USER_PROJECT),
        pytest.raises(HTTPException) as denied,
    ):
        await tenant_packages.commands(
            "memstack-billing",
            body,
            SimpleNamespace(),  # type: ignore[arg-type]
            user,  # type: ignore[arg-type]
            SimpleNamespace(),  # type: ignore[arg-type]
        )
    assert denied.value.status_code == 429
    assert ran == 1
