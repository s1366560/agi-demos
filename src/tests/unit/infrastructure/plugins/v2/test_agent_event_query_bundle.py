"""T1e: event-query provider stays in the host and its application moves to the package."""

from __future__ import annotations

import ast
import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_AUTHORITY = (
    _ROOT
    / "src/infrastructure/adapters/primary/web/agent_event_query_http_application_authority_v2.py"
)
_ROUTER = _ROOT / "src/infrastructure/adapters/primary/web/routers/agent/events.py"
_PROVIDER = _ROOT / "src/infrastructure/plugins/v2/agent_event_query_provider.py"
_APPLICATION = _ROOT / "plugins/business/agent/backend/builtin/agent_event_query_application.py"


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_event_query_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/agent-event-query-repository-provider"]
    application = modules["builtin://memstack/application/agent-event-query"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.agent_event_query_provider:"
        "_apply_agent_event_query_repository_provider_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/agent_event_query_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.agent_event_query_application:"
        "_apply_agent_event_query_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/agent_event_query_application.py"
    )


def test_event_query_boundary_keeps_sql_and_redis_runtime_in_the_host() -> None:
    provider = _PROVIDER.read_text(encoding="utf-8")
    application = _APPLICATION.read_text(encoding="utf-8")

    assert "SqlAgentExecutionEventRepository" in provider
    assert "AsyncSession" in provider
    assert "select(" not in provider
    assert "RedisRuntimeServiceV2" not in provider
    assert "AgentEventQueryServiceV2" not in provider

    assert "AgentEventExecutionStatusV2" in application
    assert "AgentEventQueryResolverV2" in application
    assert "SqlAgentExecutionEventRepository" not in application
    assert "AsyncSession" not in application
    assert "select(" not in application


def test_event_query_consumers_depend_on_contract_not_package_implementation() -> None:
    workspace = _ROOT / "src/infrastructure/agent/workspace/contract_agent_runtime.py"
    for consumer in (_AUTHORITY, workspace):
        tree = ast.parse(consumer.read_text(encoding="utf-8"))
        imported = {node.module for node in ast.walk(tree) if isinstance(node, ast.ImportFrom)} | {
            alias.name
            for node in ast.walk(tree)
            if isinstance(node, ast.Import)
            for alias in node.names
        }
        assert "src.infrastructure.plugins.v2.agent_event_query_contract" in imported
        assert not any(
            name and name.endswith(".agent_event_query_application") for name in imported
        )
    router = _ROUTER.read_text(encoding="utf-8")
    assert "agent_event_query_http_application_authority_v2" in router
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/agent-event-query" in refs
    assert "builtin://memstack/persistence/agent-event-query-repository-provider" in refs
