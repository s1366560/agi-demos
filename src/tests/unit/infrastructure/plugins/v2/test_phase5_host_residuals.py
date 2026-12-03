"""Phase 5: first-party packages leave no privileged desktop catalog or extra kernel services."""

from __future__ import annotations

import json
import re
from pathlib import Path

import pytest

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_DESKTOP = _ROOT / "agi-stack/apps/desktop"
_KERNEL = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_RENDERER = _ROOT / "config/plugin-manifests-v2/memstack-renderer-target-hosts.v2.json"
_PRODUCTION_PROFILE = _ROOT / "config/plugin-profiles/memstack-production-target-hosts.v2.yaml"

# Host local execution, the generation-owned job runner, and the T1a-T1e Agent
# substrate. Product commands for these areas already run in the signed package
# guests; these modules stay package-owned but are still injectable inside the
# host generation while the Agent guest command ports are completed. They are
# not a privileged ES-module channel, and no other business tree may join them.
_HOST_SUBSTRATE_SOURCES = frozenset(
    {
        "repo+python://plugins/business/agent/backend/builtin/acp_application.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_canvas_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/ai_tool_application.py",
        "repo+python://plugins/business/agent/backend/builtin/attachment_application.py",
        "repo+python://plugins/business/agent/backend/builtin/background_task_application.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_capabilities.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_commands.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_custom_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_default_selection.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_definition.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_event_query_application.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_hitl_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_lifecycle_notifier.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_lifecycle_runtime.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_loop.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_memory_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_model_awareness_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_orchestration_runtime.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_orchestration_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_persisted_definition.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_pool_application.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_pool_runtime.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_recovery_stream_services.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_routing.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_runtime_utility_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_sandbox_mcp_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_skill_mcp_service.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_system_api_tool.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_task_session_tools.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_turn_services.py",
        "repo+python://plugins/business/agent/backend/builtin/agent_worker_runtime.py",
        "repo+python://plugins/business/agent/backend/builtin/conversation_title_lifecycle.py",
        "repo+python://plugins/business/agent/backend/builtin/darwinian_evolver_capability.py",
        "repo+python://plugins/business/agent/backend/builtin/docker_compose_capabilities.py",
        "repo+python://plugins/business/agent/backend/builtin/drone_capabilities.py",
        "repo+python://plugins/business/agent/backend/builtin/github_capabilities.py",
        "repo+python://plugins/business/agent/backend/builtin/event_log_application.py",
        "repo+python://plugins/business/agent/backend/builtin/reflection_application.py",
        "repo+python://plugins/business/agent/backend/builtin/tenant_skill_config_application.py",
        "repo+python://plugins/business/agent/backend/builtin/sisyphus_runtime.py",
        "repo+python://plugins/business/agent/backend/builtin/skill_version_application.py",
        "repo+python://plugins/business/agent/backend/builtin/subagent_management_application.py",
        "repo+python://plugins/business/agent/backend/builtin/subagent_run_registry_service.py",
        "repo+python://plugins/business/agent/backend/builtin/system_prompt.py",
        "repo+python://plugins/business/agent/backend/builtin/task_session_application.py",
        "repo+python://plugins/business/agent/backend/builtin/tool_set.py",
        "repo+python://plugins/business/agent/backend/builtin/voice_session_application.py",
        "repo+python://plugins/business/agent/backend/builtin/workspace_runtime.py",
        "repo+python://plugins/business/environments/backend/sandbox/sandbox_runtime.py",
        "repo+python://plugins/business/environments/backend/sandbox/sandbox_http_service_registry.py",
        "repo+python://plugins/business/environments/backend/sandbox/sandbox_operation_services.py",
        "repo+python://plugins/business/automation/backend/workflow_runtime.py",
        "repo+python://plugins/business/automation/backend/workflow_pattern_services.py",
    }
)
_DESKTOP_HOST_MODULES = frozenset(
    {
        "builtin://memstack/desktop/renderer-contribution",
        "builtin://memstack/desktop/renderer-contribution-registry",
        "builtin://memstack/desktop/renderer-feature",
        "builtin://memstack/desktop/renderer-host",
        "builtin://memstack/desktop/renderer-management",
    }
)
_IMPORT_RE = re.compile(
    r"""(?:from|import)\s*(?:type\s+)?(?:[^'"\n]*?\s+from\s+)?['"]([^'"]+)['"]"""
)


def test_kernel_business_sources_are_only_the_host_substrates() -> None:
    manifest = json.loads(_KERNEL.read_text(encoding="utf-8"))
    business = {
        module["artifact"]["source"]
        for module in manifest["modules"]
        if "plugins/business/" in module["artifact"]["source"]
    }
    assert business == _HOST_SUBSTRATE_SOURCES
    loop = next(
        module
        for module in manifest["modules"]
        if module["module_ref"] == "builtin://memstack/agent/loop"
    )
    assert loop["artifact"]["source"] == (
        "repo+python://plugins/business/agent/backend/builtin/agent_loop.py"
    )
    source = (_ROOT / "plugins/business/agent/backend/builtin/agent_loop.py").read_text(
        encoding="utf-8"
    )
    assert "run_native" in source
    assert manifest["plugin_id"] == "memstack-runtime-kernel"


def test_desktop_production_catalog_keeps_only_the_host_renderer() -> None:
    manifest = json.loads(_RENDERER.read_text(encoding="utf-8"))
    refs = {module["module_ref"] for module in manifest["modules"]}
    assert refs <= {
        "builtin://memstack/web/renderer-host",
        "builtin://memstack/desktop/renderer-host",
    }
    for module in manifest["modules"]:
        source = module["artifact"]["source"].removeprefix("repo+typescript://")
        assert "@business/" not in _import_closure(_ROOT / source)
    profile = _PRODUCTION_PROFILE.read_text(encoding="utf-8")
    desktop_refs = set(re.findall(r"module_ref: (builtin://memstack/desktop/\S+)", profile))
    assert desktop_refs == _DESKTOP_HOST_MODULES


def test_desktop_test_compile_does_not_import_business_clients() -> None:
    document = json.loads((_DESKTOP / "tsconfig.test.json").read_text(encoding="utf-8"))
    pending = [(_DESKTOP / relative).resolve() for relative in document["include"]]
    seen: set[Path] = set()
    while pending:
        path = pending.pop()
        if path in seen or not path.is_file() or path.suffix not in {".ts", ".tsx"}:
            continue
        seen.add(path)
        text = path.read_text(encoding="utf-8")
        assert "@business/" not in text, path
        for spec in _IMPORT_RE.findall(text):
            if spec.startswith("."):
                pending.append(_resolve(path, spec))


def _import_closure(entry: Path) -> str:
    seen: set[Path] = set()
    pending = [entry]
    chunks: list[str] = []
    while pending:
        path = pending.pop()
        if path in seen or not path.is_file() or path.suffix not in {".ts", ".tsx"}:
            continue
        seen.add(path)
        text = path.read_text(encoding="utf-8")
        chunks.append(text)
        for spec in _IMPORT_RE.findall(text):
            if spec.startswith("."):
                pending.append(_resolve(path, spec))
    return "\n".join(chunks)


def _resolve(origin: Path, spec: str) -> Path:
    base = (origin.parent / spec).resolve()
    for candidate in (base, base.with_suffix(".ts"), base.with_suffix(".tsx")):
        if candidate.is_file():
            return candidate
    return base
