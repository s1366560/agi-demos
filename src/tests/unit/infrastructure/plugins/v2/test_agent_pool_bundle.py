"""T1e: Agent Pool reads move to the package while the host keeps the manager."""

from __future__ import annotations

import inspect
import json
from pathlib import Path

import pytest

from src.infrastructure.agent.pool.api import router as pool_router
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_AUTHORITY = (
    _ROOT / "src/infrastructure/adapters/primary/web/agent_pool_application_authority_v2.py"
)
_ROUTER = _ROOT / "src/infrastructure/agent/pool/api/router.py"
_PROVIDER = _ROOT / "src/infrastructure/plugins/v2/agent_pool_read_provider.py"
_APPLICATION = _ROOT / "plugins/business/agent/backend/builtin/agent_pool_application.py"


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_agent_pool_read_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/agent-pool-read-provider"]
    application = modules["builtin://memstack/application/agent-pool-read-services"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.agent_pool_read_provider:_apply_agent_pool_read_provider_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/agent_pool_read_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.agent_pool_application:"
        "_apply_agent_pool_application_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/agent_pool_application.py"
    )


def test_agent_pool_boundary_keeps_manager_internals_in_the_host() -> None:
    provider = _PROVIDER.read_text(encoding="utf-8")
    application = _APPLICATION.read_text(encoding="utf-8")

    assert "AgentPoolManager" in provider
    assert "manager._instances" in provider
    assert "manager.get_stats()" in provider
    assert "agent_pool_manager_optional_v2" in provider
    assert "AsyncSession" not in provider
    assert "select(" not in provider

    assert "AgentPoolInstanceNotFoundV2" in application
    assert "AgentPoolUnavailableV2" in application
    assert "AgentPoolScopeV2" in application
    assert "AgentPoolManager" not in application
    assert "manager._instances" not in application
    assert "AsyncSession" not in application
    assert "select(" not in application


def test_pool_read_handlers_delegate_mapping_to_the_package_application() -> None:
    for handler in (
        pool_router._get_pool_status,
        pool_router._list_instances,
        pool_router._get_instance,
    ):
        source = inspect.getsource(handler)
        assert "application.services.read" in source
        assert "manager._instances" not in source
        assert "get_stats(" not in source


def test_pool_http_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    router = _ROUTER.read_text(encoding="utf-8")
    assert "plugins.business.agent.backend.builtin.agent_pool_application" in authority
    assert "plugins.business.agent.backend.builtin.agent_pool_application" in router
    assert "agent_pool_application_authority_v2" in router
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/agent-pool-read-services" in refs
    assert "builtin://memstack/persistence/agent-pool-read-provider" in refs
