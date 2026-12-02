"""T1b: Agent definition, routing and SubAgent registry modules are package-owned."""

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
    "builtin://memstack/agent/command-catalog",
    "builtin://memstack/agent/command-contribution",
    "builtin://memstack/agent/default-selection",
    "builtin://memstack/agent/definition",
    "builtin://memstack/agent/definition-contribution",
    "builtin://memstack/agent/persisted-definition-contribution",
    "builtin://memstack/agent/routing",
    "builtin://memstack/agent/subagent-run-registry",
}


def _modules() -> dict[str, dict]:
    manifest = json.loads(_MANIFEST.read_text(encoding="utf-8"))
    return {module["module_ref"]: module for module in manifest["modules"]}


def test_agent_definition_modules_are_package_owned() -> None:
    modules = _modules()
    for module_ref in _EXPECTED:
        module = modules[module_ref]
        assert module["entrypoint"].startswith(_PACKAGE_PREFIX), module_ref
        assert module["artifact"]["source"].startswith(_SOURCE_PREFIX), module_ref
        source = module["artifact"]["source"].removeprefix("repo+python://")
        assert (_ROOT / source).is_file(), source


def test_agent_definition_modules_remain_available_to_the_scoped_runtime() -> None:
    refs = {definition.module_ref for definition in builtin_runtime_definitions_v2()}
    assert refs >= _EXPECTED
