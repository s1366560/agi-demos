"""T1e: Skill version reads move to the package while the host keeps SQL."""

from __future__ import annotations

import inspect
import json
from pathlib import Path

import pytest

from src.infrastructure.adapters.primary.web.routers import skills as skills_router
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.composer import load_profile_document_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_PROFILE = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"
_AUTHORITY = (
    _ROOT / "src/infrastructure/adapters/primary/web/skill_version_application_authority_v2.py"
)
_ROUTER = _ROOT / "src/infrastructure/adapters/primary/web/routers/skills.py"
_PROVIDER = _ROOT / "src/infrastructure/plugins/v2/skill_version_read_provider.py"
_APPLICATION = _ROOT / "plugins/business/agent/backend/builtin/skill_version_application.py"


def _modules() -> dict[str, dict[str, object]]:
    document = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in document["modules"]}


def test_skill_version_provider_is_host_owned_and_application_is_package_owned() -> None:
    modules = _modules()
    provider = modules["builtin://memstack/persistence/skill-version-read-provider"]
    application = modules["builtin://memstack/application/skill-version-read-services"]

    assert provider["entrypoint"] == (
        "src.infrastructure.plugins.v2.skill_version_read_provider:"
        "_apply_skill_version_read_provider_v2"
    )
    assert provider["artifact"]["source"] == (
        "repo+python://src/infrastructure/plugins/v2/skill_version_read_provider.py"
    )
    assert application["entrypoint"] == (
        "plugins.business.agent.backend.builtin.skill_version_application:"
        "_apply_skill_version_application_v2"
    )
    assert application["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/skill_version_application.py"
    )


def test_skill_version_boundary_keeps_sql_and_repository_in_the_host() -> None:
    provider = _PROVIDER.read_text(encoding="utf-8")
    application = _APPLICATION.read_text(encoding="utf-8")

    assert "AsyncSession" in provider
    assert "SqlSkillVersionRepository" in provider
    assert "SkillVersionRepositoryPort" in provider
    assert "SkillVersionNotFoundV2" in application
    assert "SkillVersionPaginationInvalidV2" in application
    assert "Sql" not in application
    assert "AsyncSession" not in application
    assert "src.infrastructure.adapters.secondary" not in application


def test_version_handlers_delegate_mapping_to_the_package_application() -> None:
    list_source = inspect.getsource(skills_router.list_skill_versions)
    detail_source = inspect.getsource(skills_router.get_skill_version)

    assert "application.services.read.list_versions" in list_source
    assert "application.services.read.version" in detail_source
    assert "skill_version_repository" not in list_source
    assert "skill_version_repository" not in detail_source
    assert ".created_at.isoformat()" not in list_source
    assert ".created_at.isoformat()" not in detail_source
    assert "_skill_version_application_http_error" in list_source
    assert "_skill_version_application_http_error" in detail_source


def test_skill_version_http_consumers_use_the_package_application() -> None:
    authority = _AUTHORITY.read_text(encoding="utf-8")
    router = _ROUTER.read_text(encoding="utf-8")
    profile = _PROFILE.read_text(encoding="utf-8")

    assert "plugins.business.agent.backend.builtin.skill_version_application" in authority
    assert "plugins.business.agent.backend.builtin.skill_version_application" in router
    assert "skill_version_application_authority_v2" in router
    assert "builtin://memstack/persistence/skill-version-read-provider" in profile
    assert "builtin://memstack/application/skill-version-read-services" in profile

    document = load_profile_document_v2(_PROFILE)
    enabled_modules = tuple(entry.module_ref for entry in document.entries if entry.enabled)
    provider_index = enabled_modules.index(
        "builtin://memstack/persistence/skill-version-read-provider"
    )
    application_index = enabled_modules.index(
        "builtin://memstack/application/skill-version-read-services"
    )
    assert provider_index < application_index

    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert "builtin://memstack/persistence/skill-version-read-provider" in refs
    assert "builtin://memstack/application/skill-version-read-services" in refs
