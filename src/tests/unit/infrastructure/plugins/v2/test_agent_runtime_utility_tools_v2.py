"""V2 Profile authority coverage for fixed Agent runtime utility tools."""

from __future__ import annotations

import json
from dataclasses import dataclass, replace
from pathlib import Path

import pytest

from plugins.business.agent.backend.builtin.agent_runtime_utility_tools import (
    AGENT_ENV_VAR_TOOL_NAMES_V2,
    AGENT_ENV_VAR_TOOLS_MODULE_V2,
    AGENT_ENV_VAR_TOOLS_SOURCE_V2,
    AGENT_MCP_REGISTRATION_TOOL_MODULE_V2,
    AGENT_MCP_REGISTRATION_TOOL_NAMES_V2,
    AGENT_MCP_REGISTRATION_TOOL_SOURCE_V2,
    AGENT_SKILL_MANAGEMENT_TOOL_NAMES_V2,
    AGENT_SKILL_MANAGEMENT_TOOLS_MODULE_V2,
    AGENT_SKILL_MANAGEMENT_TOOLS_SOURCE_V2,
    AGENT_WEB_TOOL_NAMES_V2,
    AGENT_WEB_TOOLS_MODULE_V2,
    AGENT_WEB_TOOLS_SOURCE_V2,
)
from plugins.business.agent.backend.builtin.tool_set import (
    TOOL_SET_MODULE_V2,
    ToolSetCatalogV2,
)
from plugins.business.agent.engine.react.react_agent_stream_mixin import (
    _resolve_current_tools_from_runtime_v2,
)
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.agent.core.tool_converter import convert_tools
from src.infrastructure.agent.plugins.selection_pipeline import ToolSelectionContext
from src.infrastructure.agent.prompts.tool_summaries import TOOL_ORDER, TOOL_SUMMARIES
from src.infrastructure.agent.tools.skill_sync import make_skill_sync_tool
from src.infrastructure.plugins.v2.boundary import pin_operation_context_v2
from src.infrastructure.plugins.v2.builtin_modules import (
    RUNTIME_BOUNDARY_MODULE_V2,
    builtin_runtime_definitions_v2,
)
from src.infrastructure.plugins.v2.composer import compose_profile_v2, load_profile_document_v2
from src.infrastructure.plugins.v2.protocol import parse_plugin_manifest_v2
from src.infrastructure.plugins.v2.runtime import GenerationManagerV2, LoaderV2, RuntimeV2Error
from src.infrastructure.plugins.v2.skill_repository_services import (
    SKILL_REPOSITORY_APPLICATION_MODULE_V2,
    SKILL_REPOSITORY_APPLICATION_SERVICE_V2,
    SKILL_REPOSITORY_PROVIDER_MODULE_V2,
    SKILL_VERSION_REPOSITORY_PROVIDER_MODULE_V2,
)

_ROOT = Path(__file__).resolve().parents[6]
_PROFILE_PATH = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"
_MANIFEST_PATH = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"


@pytest.mark.unit
def test_legacy_process_global_skill_tool_module_is_retired() -> None:
    assert not (_ROOT / "src/infrastructure/agent/tools/skill_tool.py").exists()
    assert "skill" not in AGENT_SKILL_MANAGEMENT_TOOL_NAMES_V2
    assert "skill" not in TOOL_SUMMARIES
    assert "skill" not in TOOL_ORDER
    assert "skill_loader" in AGENT_SKILL_MANAGEMENT_TOOL_NAMES_V2


@pytest.mark.unit
def test_orphan_mcp_server_template_tool_is_retired() -> None:
    tool_name = "create_mcp_server_from_template"

    assert not (_ROOT / "src/infrastructure/agent/tools/mcp_server_templates.py").exists()
    assert tool_name not in AGENT_MCP_REGISTRATION_TOOL_NAMES_V2
    assert tool_name not in TOOL_SUMMARIES
    assert tool_name not in TOOL_ORDER


@pytest.mark.unit
def test_orphan_debug_mcp_server_tool_is_retired() -> None:
    tool_name = "debug_mcp_server"

    assert not (_ROOT / "src/infrastructure/agent/tools/debug_mcp_server.py").exists()
    assert tool_name not in AGENT_MCP_REGISTRATION_TOOL_NAMES_V2
    assert tool_name not in TOOL_SUMMARIES
    assert tool_name not in TOOL_ORDER


@dataclass(frozen=True, kw_only=True)
class _ToolGroupCase:
    label: str
    module_ref: str
    source_id: str
    tool_names: frozenset[str]


_CASES = (
    _ToolGroupCase(
        label="web",
        module_ref=AGENT_WEB_TOOLS_MODULE_V2,
        source_id=AGENT_WEB_TOOLS_SOURCE_V2,
        tool_names=AGENT_WEB_TOOL_NAMES_V2,
    ),
    _ToolGroupCase(
        label="skill-management",
        module_ref=AGENT_SKILL_MANAGEMENT_TOOLS_MODULE_V2,
        source_id=AGENT_SKILL_MANAGEMENT_TOOLS_SOURCE_V2,
        tool_names=AGENT_SKILL_MANAGEMENT_TOOL_NAMES_V2,
    ),
    _ToolGroupCase(
        label="env-var",
        module_ref=AGENT_ENV_VAR_TOOLS_MODULE_V2,
        source_id=AGENT_ENV_VAR_TOOLS_SOURCE_V2,
        tool_names=AGENT_ENV_VAR_TOOL_NAMES_V2,
    ),
    _ToolGroupCase(
        label="mcp-registration",
        module_ref=AGENT_MCP_REGISTRATION_TOOL_MODULE_V2,
        source_id=AGENT_MCP_REGISTRATION_TOOL_SOURCE_V2,
        tool_names=AGENT_MCP_REGISTRATION_TOOL_NAMES_V2,
    ),
)


class _NamedTool:
    description = "Prepared Agent runtime utility tool."

    def __init__(self, name: str) -> None:
        self.name = name

    def get_parameters_schema(self) -> dict[str, object]:
        return {"type": "object", "properties": {}}

    async def execute(self) -> str:
        return "ok"


class _ToolAgent:
    def __init__(self, case: _ToolGroupCase, *, include_group: bool = True) -> None:
        group_tools = {name: _NamedTool(name) for name in case.tool_names} if include_group else {}
        if include_group and case.module_ref == AGENT_SKILL_MANAGEMENT_TOOLS_MODULE_V2:
            group_tools["skill_sync"] = make_skill_sync_tool(
                tenant_id="tenant-a",
                project_id="project-a",
                session_factory=lambda: None,
                skill_loader_tool=group_tools["skill_loader"],
            )
        self.raw_tools = {"read": _NamedTool("read"), **group_tools}
        self._tool_selection_pipeline = None
        self._last_tool_selection_trace: tuple[object, ...] = ()

    def _get_current_tools(
        self,
        *,
        selection_context: object,
    ) -> tuple[dict[str, object], list[object]]:
        assert selection_context is None
        return self.raw_tools, list(convert_tools(self.raw_tools))


def _snapshot(*, case: _ToolGroupCase, generation: int, group_enabled: bool):
    manifest = parse_plugin_manifest_v2(json.loads(_MANIFEST_PATH.read_text(encoding="utf-8")))
    document = load_profile_document_v2(_PROFILE_PATH)
    selected_modules = {
        RUNTIME_BOUNDARY_MODULE_V2,
        TOOL_SET_MODULE_V2,
        case.module_ref,
    }
    if case.module_ref == AGENT_SKILL_MANAGEMENT_TOOLS_MODULE_V2:
        selected_modules.update(
            {
                SKILL_REPOSITORY_PROVIDER_MODULE_V2,
                SKILL_VERSION_REPOSITORY_PROVIDER_MODULE_V2,
                SKILL_REPOSITORY_APPLICATION_MODULE_V2,
            }
        )
    entries = tuple(
        replace(
            entry,
            enabled=(group_enabled if entry.module_ref == case.module_ref else entry.enabled),
        )
        for entry in document.entries
        if entry.module_ref in selected_modules
    )
    return compose_profile_v2(
        replace(document, entries=entries),
        {manifest.plugin_id: manifest},
        generation=generation,
    )


async def _manager(
    *,
    case: _ToolGroupCase,
    generation: int,
    group_enabled: bool,
) -> GenerationManagerV2:
    runtime_generation = await LoaderV2(builtin_runtime_definitions_v2()).stage(
        _snapshot(case=case, generation=generation, group_enabled=group_enabled)
    )
    manager = GenerationManagerV2()
    await manager.publish(runtime_generation)
    return manager


@pytest.mark.unit
@pytest.mark.parametrize("case", _CASES, ids=lambda case: case.label)
def test_runtime_utility_tools_are_separate_explicit_profile_contributions(
    case: _ToolGroupCase,
) -> None:
    document = load_profile_document_v2(_PROFILE_PATH)
    entries = [entry for entry in document.entries if entry.module_ref == case.module_ref]
    assert len(entries) == 1
    assert entries[0].enabled is True
    assert entries[0].config == {"source_id": case.source_id}
    expected_inject = {"catalog": "service:tool-set-catalog"}
    if case.module_ref == AGENT_SKILL_MANAGEMENT_TOOLS_MODULE_V2:
        expected_inject["skills"] = SKILL_REPOSITORY_APPLICATION_SERVICE_V2
    assert entries[0].inject == expected_inject


@pytest.mark.unit
@pytest.mark.parametrize("case", _CASES, ids=lambda case: case.label)
async def test_disabling_runtime_utility_contribution_removes_only_its_tools(
    case: _ToolGroupCase,
) -> None:
    manager = await _manager(case=case, generation=91, group_enabled=False)
    agent = _ToolAgent(case)
    try:
        async with pin_operation_context_v2(
            manager,
            operation_id=f"{case.label}-tools-disabled",
            scope=ScopeV2(kind=ScopeKindV2.ROOT),
        ):
            tool_set = _resolve_current_tools_from_runtime_v2(
                agent,
                ToolSelectionContext(),
                operation_catalog=ToolSetCatalogV2(),
            )
            tools, _definitions = tool_set.tools, tool_set.definitions
    finally:
        await manager.close()

    assert tools == {}


@pytest.mark.unit
@pytest.mark.parametrize("case", _CASES, ids=lambda case: case.label)
async def test_enabling_runtime_utility_contribution_restores_exact_prepared_tools(
    case: _ToolGroupCase,
) -> None:
    manager = await _manager(case=case, generation=92, group_enabled=True)
    agent = _ToolAgent(case)
    try:
        async with pin_operation_context_v2(
            manager,
            operation_id=f"{case.label}-tools-enabled",
            scope=ScopeV2(kind=ScopeKindV2.ROOT),
        ):
            tool_set = _resolve_current_tools_from_runtime_v2(
                agent,
                ToolSelectionContext(),
                operation_catalog=ToolSetCatalogV2(),
            )
            tools, definitions = tool_set.tools, tool_set.definitions
    finally:
        await manager.close()

    assert set(tools) == set(case.tool_names)
    assert {definition.name for definition in definitions} == set(tools)
    for name in case.tool_names:
        if case.module_ref == AGENT_SKILL_MANAGEMENT_TOOLS_MODULE_V2 and name == "skill_sync":
            assert tools[name] is not agent.raw_tools[name]
        else:
            assert tools[name] is agent.raw_tools[name]


@pytest.mark.unit
@pytest.mark.parametrize("case", _CASES, ids=lambda case: case.label)
async def test_enabled_runtime_utility_contribution_fails_when_prepared_tools_are_missing(
    case: _ToolGroupCase,
) -> None:
    manager = await _manager(case=case, generation=93, group_enabled=True)
    agent = _ToolAgent(case, include_group=False)
    try:
        async with pin_operation_context_v2(
            manager,
            operation_id=f"{case.label}-tools-incomplete",
            scope=ScopeV2(kind=ScopeKindV2.ROOT),
        ):
            with pytest.raises(RuntimeV2Error) as error:
                _resolve_current_tools_from_runtime_v2(
                    agent,
                    ToolSelectionContext(),
                    operation_catalog=ToolSetCatalogV2(),
                )
    finally:
        await manager.close()

    assert error.value.code == "missing_prepared_tool_contribution"
    assert all(name in str(error.value) for name in case.tool_names)
