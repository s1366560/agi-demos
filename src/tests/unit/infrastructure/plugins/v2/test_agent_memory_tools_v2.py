"""V2 Profile authority coverage for generation-owned memory tools."""

from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path

import pytest

from plugins.business.agent.backend.builtin.agent_memory_tools import (
    AGENT_MEMORY_TOOLS_MODULE_V2,
    AGENT_MEMORY_TOOLS_SOURCE_V2,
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
from src.infrastructure.agent.tools.memory_tools import (
    memory_create_tool,
    memory_delete_tool,
    memory_get_tool,
    memory_search_tool,
    memory_update_tool,
)
from src.infrastructure.plugins.v2.boundary import pin_operation_context_v2
from src.infrastructure.plugins.v2.builtin_modules import (
    RUNTIME_BOUNDARY_MODULE_V2,
    builtin_runtime_definitions_v2,
)
from src.infrastructure.plugins.v2.composer import compose_profile_v2, load_profile_document_v2
from src.infrastructure.plugins.v2.protocol import parse_plugin_manifest_v2
from src.infrastructure.plugins.v2.runtime import GenerationManagerV2, LoaderV2, RuntimeV2Error

_ROOT = Path(__file__).resolve().parents[6]
_PROFILE_PATH = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"
_MANIFEST_PATH = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_MEMORY_TOOLS = {
    tool.name: tool
    for tool in (
        memory_search_tool,
        memory_get_tool,
        memory_create_tool,
        memory_update_tool,
        memory_delete_tool,
    )
}


class _ReadTool:
    name = "read"
    description = "Read a resource."

    def get_parameters_schema(self) -> dict[str, object]:
        return {"type": "object", "properties": {}}

    async def execute(self) -> str:
        return "ok"


class _ToolAgent:
    def __init__(self, *, include_all_memory_tools: bool = True) -> None:
        memory_tools = dict(_MEMORY_TOOLS)
        if not include_all_memory_tools:
            memory_tools.pop("memory_delete")
        self.raw_tools = {"read": _ReadTool(), **memory_tools}
        self._tool_selection_pipeline = None
        self._last_tool_selection_trace: tuple[object, ...] = ()

    def _get_current_tools(
        self,
        *,
        selection_context: object,
    ) -> tuple[dict[str, object], list[object]]:
        assert selection_context is None
        return self.raw_tools, list(convert_tools(self.raw_tools))


def _snapshot(*, generation: int, memory_enabled: bool):
    manifest = parse_plugin_manifest_v2(json.loads(_MANIFEST_PATH.read_text(encoding="utf-8")))
    document = load_profile_document_v2(_PROFILE_PATH)
    selected_modules = {
        RUNTIME_BOUNDARY_MODULE_V2,
        TOOL_SET_MODULE_V2,
        AGENT_MEMORY_TOOLS_MODULE_V2,
    }
    entries = tuple(
        replace(
            entry,
            enabled=(
                memory_enabled
                if entry.module_ref == AGENT_MEMORY_TOOLS_MODULE_V2
                else entry.enabled
            ),
        )
        for entry in document.entries
        if entry.module_ref in selected_modules
    )
    return compose_profile_v2(
        replace(document, entries=entries),
        {manifest.plugin_id: manifest},
        generation=generation,
    )


async def _manager(*, generation: int, memory_enabled: bool) -> GenerationManagerV2:
    runtime_generation = await LoaderV2(builtin_runtime_definitions_v2()).stage(
        _snapshot(generation=generation, memory_enabled=memory_enabled)
    )
    manager = GenerationManagerV2()
    await manager.publish(runtime_generation)
    return manager


@pytest.mark.unit
def test_memory_tools_are_an_explicit_profile_contribution() -> None:
    document = load_profile_document_v2(_PROFILE_PATH)
    memory_entries = [
        entry for entry in document.entries if entry.module_ref == AGENT_MEMORY_TOOLS_MODULE_V2
    ]
    assert len(memory_entries) == 1
    assert memory_entries[0].enabled is True
    assert memory_entries[0].config == {"source_id": AGENT_MEMORY_TOOLS_SOURCE_V2}
    assert memory_entries[0].inject == {"catalog": "service:tool-set-catalog"}


@pytest.mark.unit
async def test_disabling_memory_contribution_removes_prepared_memory_tools() -> None:
    manager = await _manager(generation=21, memory_enabled=False)
    agent = _ToolAgent()
    try:
        async with pin_operation_context_v2(
            manager,
            operation_id="memory-tools-disabled",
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
async def test_enabling_memory_contribution_restores_exact_prepared_tools() -> None:
    manager = await _manager(generation=22, memory_enabled=True)
    agent = _ToolAgent()
    try:
        async with pin_operation_context_v2(
            manager,
            operation_id="memory-tools-enabled",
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

    assert set(tools) == set(_MEMORY_TOOLS)
    assert {definition.name for definition in definitions} == set(tools)
    for name, tool in _MEMORY_TOOLS.items():
        assert tools[name] is tool


@pytest.mark.unit
async def test_enabled_memory_contribution_fails_when_prepared_tool_is_missing() -> None:
    manager = await _manager(generation=23, memory_enabled=True)
    agent = _ToolAgent(include_all_memory_tools=False)
    try:
        async with pin_operation_context_v2(
            manager,
            operation_id="memory-tools-incomplete",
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
    assert "memory_delete" in str(error.value)
