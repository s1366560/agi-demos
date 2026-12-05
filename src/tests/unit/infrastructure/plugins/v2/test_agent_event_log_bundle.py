"""T1e-3: event-log provider stays in the host and its application moves to the package."""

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
    / "src/infrastructure/adapters/primary/web/event_log_application_authority_v2.py"
)
_ROUTER = _ROOT / "src/infrastructure/adapters/primary/web/routers/events.py"


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_event_log_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/event-log-query-provider"]
    application = modules["builtin://memstack/application/event-log-query-services"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.event_log_provider:_apply_event_log_provider_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/event_log_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.event_log_application:"
        "_apply_event_log_application_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/event_log_application.py"
    )


def test_event_log_http_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    router = _ROUTER.read_text(encoding="utf-8")
    assert "plugins.business.agent.backend.builtin.event_log_application" in authority
    assert "plugins.business.agent.backend.builtin.event_log_application" in router
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/event-log-query-services" in refs
    assert "builtin://memstack/persistence/event-log-query-provider" in refs
