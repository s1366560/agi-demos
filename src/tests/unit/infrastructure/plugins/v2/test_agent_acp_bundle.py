"""T1e: ACP read provider stays in the host, application moves to the package."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_AUTHORITY = _ROOT / "src/infrastructure/adapters/primary/web/acp_read_application_authority_v2.py"
_ROUTER = _ROOT / "src/infrastructure/adapters/primary/web/routers/acp.py"
_PROVIDER = _ROOT / "src/infrastructure/plugins/v2/acp_provider.py"
_APPLICATION = _ROOT / "plugins/business/agent/backend/builtin/acp_application.py"
_PROFILE = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_acp_read_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/acp-read-provider"]
    application = modules["builtin://memstack/application/acp-read-services"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.acp_provider:_apply_acp_read_provider_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/acp_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.acp_application:_apply_acp_read_application_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/acp_application.py"
    )


def test_acp_read_boundary_keeps_sql_and_runtime_client_in_the_host() -> None:
    provider = _PROVIDER.read_text(encoding="utf-8")
    application = _APPLICATION.read_text(encoding="utf-8")

    assert "ACPExternalAgentConfigRepository" in provider
    assert "ACPRunnerRepository" in provider
    assert "AsyncSession" in provider
    assert "get_external_agent_service" in provider
    assert "runtime_config_from_row" in provider
    assert "Sql" not in application
    assert "AsyncSession" not in application
    assert "src.infrastructure.adapters.secondary" not in application
    assert "ACPAgentNotFoundV2" in application


def test_acp_http_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    router = _ROUTER.read_text(encoding="utf-8")
    profile = _PROFILE.read_text(encoding="utf-8")

    assert "plugins.business.agent.backend.builtin.acp_application" in authority
    assert "plugins.business.agent.backend.builtin.acp_application" in router
    assert "ACPAgentNotFoundV2" in router
    assert "builtin://memstack/persistence/acp-read-provider" in profile
    assert "builtin://memstack/application/acp-read-services" in profile
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/acp-read-services" in refs
    assert "builtin://memstack/persistence/acp-read-provider" in refs
