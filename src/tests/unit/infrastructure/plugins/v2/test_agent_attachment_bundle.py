"""T1e: attachment provider stays in the host and its application moves to the package."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_AUTHORITY = (
    _ROOT / "src/infrastructure/adapters/primary/web/attachment_application_authority_v2.py"
)
_ROUTER = _ROOT / "src/infrastructure/adapters/primary/web/routers/attachments_upload.py"


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_attachment_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/attachment-provider"]
    application = modules["builtin://memstack/application/attachment-services"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.attachment_provider:"
        "attachment_persistence_provider_definition_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/attachment_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.attachment_application:"
        "attachment_application_service_definition_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/attachment_application.py"
    )


def test_attachment_http_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    router = _ROUTER.read_text(encoding="utf-8")
    assert "plugins.business.agent.backend.builtin.attachment_application" in authority
    assert "plugins.business.agent.backend.builtin.attachment_application" in router
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/application/attachment-services" in refs
    assert "builtin://memstack/persistence/attachment-provider" in refs
