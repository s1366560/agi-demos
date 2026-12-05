"""T1e: task-session provider stays in the host, application moves to the package."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_AUTHORITY = _ROOT / "src/infrastructure/adapters/primary/web/task_session_application_authority_v2.py"
_ROUTE = _ROOT / "src/infrastructure/adapters/primary/web/workspace_core_task_sessions.py"
_PROVIDER = _ROOT / "src/infrastructure/plugins/v2/task_session_provider.py"
_APPLICATION = (
    _ROOT / "plugins/business/agent/backend/builtin/task_session_application.py"
)


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_task_session_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/task-session-provider"]
    application = modules["builtin://memstack/application/task-session-services"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.task_session_provider:"
        "_apply_task_session_repository_provider_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/task_session_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.task_session_application:"
        "_apply_task_session_application_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/task_session_application.py"
    )


def test_task_session_boundary_keeps_sql_and_authorization_in_the_host() -> None:
    provider = _PROVIDER.read_text(encoding="utf-8")
    application = _APPLICATION.read_text(encoding="utf-8")

    assert "SqlTaskSessionSagaRepositoryV2" in provider
    assert "SqlTaskSessionProjectAccessV2" in provider
    assert "AsyncSession" in provider
    assert "Sql" not in application
    assert "AsyncSession" not in application
    assert "TaskSessionIdempotencyConflictV2" in application


def test_task_session_http_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    route = _ROUTE.read_text(encoding="utf-8")
    assert "plugins.business.agent.backend.builtin.task_session_application" in authority
    assert "plugins.business.agent.backend.builtin.task_session_application" in route
    assert "select(" not in route
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/task-session-services" in refs
    assert "builtin://memstack/persistence/task-session-provider" in refs
