"""T1e-1: reflection application reads are package-owned; the provider stays host."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_ROUTE = _ROOT / "src/infrastructure/adapters/primary/web/routers/reflection.py"


def _modules() -> dict[str, dict]:
    manifest = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in manifest["modules"]}


def test_reflection_application_is_package_owned_and_provider_is_host_owned() -> None:
    modules = _modules()
    application = modules["builtin://memstack/application/reflection-services"]
    provider = modules["builtin://memstack/persistence/reflection-provider"]

    assert application["entrypoint"].startswith(
        "plugins.business.agent.backend.builtin.reflection_application:"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/reflection_application.py"
    )
    assert provider["entrypoint"].startswith(
        "src.infrastructure.plugins.v2.reflection_provider:"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/reflection_provider.py"
    )


def test_reflection_route_dispatches_the_package_command() -> None:
    source = _ROUTE.read_text(encoding="utf-8")
    assert "reflection_package_execution" in source
    assert "reflection_provider" not in source
    assert "reflection_application" not in source
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/reflection-services" in refs
