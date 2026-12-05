"""T1a: the Agent tool/Skill modules are package-owned trusted builtins."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_PACKAGE_PREFIX = "plugins.business.agent.backend.builtin."
_SOURCE_PREFIX = "repo+python://plugins/business/agent/backend/builtin/"
_EXPECTED = {
    "builtin://memstack/agent/capability-set",
    "builtin://memstack/agent/skill-contribution",
    "builtin://memstack/agent/skill-mcp-manager",
    "builtin://memstack/agent/skill/darwinian-evolver",
    "builtin://memstack/agent/skill/docker-compose",
    "builtin://memstack/agent/skill/drone",
    "builtin://memstack/agent/skill/github",
    "builtin://memstack/agent/subagent-contribution",
    "builtin://memstack/agent/tool-set",
    "builtin://memstack/agent/tool/canvas",
    "builtin://memstack/agent/tool/cron",
    "builtin://memstack/agent/tool/custom",
    "builtin://memstack/agent/tool/docker-compose",
    "builtin://memstack/agent/tool/drone",
    "builtin://memstack/agent/tool/env-var",
    "builtin://memstack/agent/tool/github",
    "builtin://memstack/agent/tool/hitl",
    "builtin://memstack/agent/tool/mcp-registration",
    "builtin://memstack/agent/tool/memory",
    "builtin://memstack/agent/tool/model-awareness",
    "builtin://memstack/agent/tool/orchestration",
    "builtin://memstack/agent/tool/peer-session",
    "builtin://memstack/agent/tool/sandbox-mcp",
    "builtin://memstack/agent/tool/session-status",
    "builtin://memstack/agent/tool/skill-management",
    "builtin://memstack/agent/tool/system-api",
    "builtin://memstack/agent/tool/todo",
    "builtin://memstack/agent/tool/web",
}


def _modules() -> dict[str, dict]:
    manifest = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in manifest["modules"]}


def test_agent_tool_modules_are_package_owned() -> None:
    modules = _modules()
    for module_ref in _EXPECTED:
        module = modules[module_ref]
        assert module["entrypoint"].startswith(_PACKAGE_PREFIX), module_ref
        assert module["artifact"]["source"].startswith(_SOURCE_PREFIX), module_ref
        source = module["artifact"]["source"].removeprefix("repo+python://")
        assert (_ROOT / source).is_file(), source


# The github/docker/drone/darwinian contributions expose manifest-level apply
# entrypoints rather than PluginDefinitionV2 factories; the in-process scoped
# runtime aggregator covers the remaining tool/Skill modules.
_MANIFEST_ONLY = {
    "builtin://memstack/agent/skill/darwinian-evolver",
    "builtin://memstack/agent/skill/docker-compose",
    "builtin://memstack/agent/skill/drone",
    "builtin://memstack/agent/skill/github",
    "builtin://memstack/agent/tool/docker-compose",
    "builtin://memstack/agent/tool/drone",
    "builtin://memstack/agent/tool/github",
}


def test_agent_tool_modules_remain_available_to_the_scoped_runtime() -> None:
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert refs >= _EXPECTED - _MANIFEST_ONLY
