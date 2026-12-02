"""T1e: SubAgent management provider stays in the host, application moves to the package."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_AUTHORITY = (
    _ROOT
    / "src/infrastructure/adapters/primary/web/subagent_http_application_authority_v2.py"
)
_ROUTER = _ROOT / "src/infrastructure/adapters/primary/web/routers/subagents.py"
_PROVIDER = _ROOT / "src/infrastructure/plugins/v2/subagent_management_provider.py"
_APPLICATION = (
    _ROOT / "plugins/business/agent/backend/builtin/subagent_management_application.py"
)


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_subagent_management_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/subagent-repository-provider"]
    application = modules["builtin://memstack/application/subagent-management"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.subagent_management_provider:"
        "_apply_subagent_repository_provider_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/subagent_management_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.subagent_management_application:"
        "_apply_subagent_management_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/"
        "subagent_management_application.py"
    )


def test_subagent_management_boundary_keeps_sql_and_authorization_in_the_host() -> None:
    provider = _PROVIDER.read_text(encoding="utf-8")
    application = _APPLICATION.read_text(encoding="utf-8")

    assert "SqlSubAgentRepository" in provider
    assert "SqlSubAgentProjectAccessV2" in provider
    assert "AsyncSession" in provider
    assert "Sql" not in application
    assert "AsyncSession" not in application
    assert "SubAgentAccessDeniedV2" in application


def test_subagent_http_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    router = _ROUTER.read_text(encoding="utf-8")
    assert "plugins.business.agent.backend.builtin.subagent_management_application" in authority
    assert "plugins.business.agent.backend.builtin.subagent_management_application" in router
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/subagent-management" in refs
    assert "builtin://memstack/persistence/subagent-repository-provider" in refs
