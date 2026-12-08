"""Page and guest commands must not consume the per-release execution slot."""

from collections.abc import Iterator
from contextlib import contextmanager
from types import SimpleNamespace

import pytest

from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.host.packages.release_pin import AgentPackagePin
from src.host.runtime.package_call import admit_package_call
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
)

pytestmark = pytest.mark.unit


class _Audit:
    def __enter__(self) -> "_Audit":
        return self

    def __exit__(self, *_exc: object) -> bool:
        return False

    def release(self, _package: object) -> None:
        return None


def _package(tool: str, command_id: str, host_operation: str | None = None) -> SimpleNamespace:
    command = SimpleNamespace(command_id=command_id, tool=tool, host_operation=host_operation)
    return SimpleNamespace(
        plugin_id="memstack-knowledge",
        digest="sha256:" + "c" * 64,
        contribution=SimpleNamespace(
            commands=(command,), schema_id="memstack.plugin.contributions/1"
        ),
    )


@contextmanager
def _audit(*_args: object, **_kwargs: object) -> Iterator[_Audit]:
    yield _Audit()


async def test_guest_command_does_not_occupy_the_release_slot(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    scope = ScopeBindingV2(tenant_id="tenant", project_id="project")
    service = ProjectPluginInstallationService(SimpleNamespace(), scope, ())  # type: ignore[arg-type]
    package = _package("knowledge.list-memories", "list-memories")
    pin = SimpleNamespace()
    service.pin_active_release = lambda *_args, **_kwargs: _ready(pin, package)  # type: ignore[method-assign]
    service.pinned_package = lambda *_args, **_kwargs: _ready(package)  # type: ignore[method-assign]
    seen: list[bool] = []

    async def occupy(*_args: object, **kwargs: object) -> dict[str, bool]:
        seen.append(bool(kwargs.get("occupy_slot", True)))
        return {"ok": True}

    service.run_guest = occupy  # type: ignore[method-assign]
    monkeypatch.setattr("src.host.packages.project_plugin_installation.project_operation", _audit)

    async def operation(_package: object) -> dict[str, bool]:
        return {"ok": True}

    assert await service.call_active(
        "memstack-knowledge", operation, application_command="list-memories"
    ) == {"ok": True}
    assert seen == [False]


async def test_wasm_command_still_uses_the_release_slot(monkeypatch: pytest.MonkeyPatch) -> None:
    scope = ScopeBindingV2(tenant_id="tenant", project_id="project")
    service = ProjectPluginInstallationService(SimpleNamespace(), scope, ())  # type: ignore[arg-type]
    package = _package("project_graph", "project-graph")
    service.pin_active_release = lambda *_args, **_kwargs: _ready(SimpleNamespace(), package)  # type: ignore[method-assign]
    seen: list[tuple[str, bool]] = []

    async def occupy(
        admitted: SimpleNamespace, *_args: object, **kwargs: object
    ) -> dict[str, bool]:
        seen.append((admitted.plugin_id, bool(kwargs.get("occupy_slot", True))))
        return {"wasm": True}

    service.run_guest = occupy  # type: ignore[method-assign]
    monkeypatch.setattr("src.host.packages.project_plugin_installation.project_operation", _audit)

    async def operation(_package: object) -> dict[str, bool]:
        return {"skipped": True}

    assert await service.call_active(
        "memstack-knowledge", operation, application_command="project-graph"
    ) == {"wasm": True}
    assert seen == [("memstack-knowledge", True)]


async def test_admitted_package_keeps_guest_commands_off_the_publish_slot(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    scope = ScopeBindingV2(tenant_id="tenant", project_id="project")
    service = ProjectPluginInstallationService(SimpleNamespace(), scope, (), actor_id="user")  # type: ignore[arg-type]
    package = _package("knowledge.list-memories", "list-memories")
    pin = AgentPackagePin(
        tenant_id=scope.tenant_id,
        project_id=scope.project_id,
        plugin_id=package.plugin_id,
        version="1.0.0",
        digest=package.digest,
        authorization_epoch=1,
    )
    seen: list[bool] = []

    async def occupy(*_args: object, **kwargs: object) -> dict[str, bool]:
        seen.append(bool(kwargs.get("occupy_slot", True)))
        return {"ok": True}

    async def reverified(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("admitted command re-verified the archive")

    service.run_guest = occupy  # type: ignore[method-assign]
    service.pinned_package = reverified  # type: ignore[method-assign]
    monkeypatch.setattr("src.host.packages.project_plugin_installation.project_operation", _audit)

    async def operation(_package: object) -> dict[str, bool]:
        return {"ok": True}

    assert await service.call_active(
        package.plugin_id,
        operation,
        application_command="list-memories",
        expected_digest=package.digest,
        admitted=pin,
        admitted_package=package,  # type: ignore[arg-type]
    ) == {"ok": True}
    assert seen == [False]


def test_release_slot_still_rejects_a_second_publish_call() -> None:
    scope = ScopeBindingV2(tenant_id="tenant", project_id="project")
    package = SimpleNamespace(plugin_id="sample.notes", digest="sha256:" + "d" * 64)
    with (
        admit_package_call(scope, package),  # type: ignore[arg-type]
        pytest.raises(OptionalBusinessError, match="concurrency"),
        admit_package_call(scope, package),  # type: ignore[arg-type]
    ):
        pass


async def _ready(*values: object) -> object:
    if len(values) == 1:
        return values[0]
    return values
