"""Tests for ReActAgent hot-plug functionality.

Tests that tools can be added/removed dynamically at runtime
without restarting the agent.
"""

from types import MappingProxyType, SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, patch

import pytest

import plugins.business.agent.engine.react.react_agent as react_agent_module
from plugins.business.agent.backend.builtin.tool_set import ToolSetV2
from plugins.business.agent.engine.react.react_agent import ReActAgent
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error

_EMPTY_TOOL_SET = ToolSetV2(tools=MappingProxyType({}), definitions=())


class MockTool:
    """Simple mock tool for testing."""

    def __init__(self, name: str, description: str = "A mock tool") -> None:
        self.name = name
        self.description = description

    async def execute(self, **kwargs) -> str:
        return f"Executed {self.name}"

    def get_parameters_schema(self) -> dict[str, Any]:
        return {"type": "object", "properties": {}, "required": []}


class TestReActAgentHotPlug:
    """Tests for hot-plug tool functionality."""

    @pytest.mark.asyncio
    async def test_register_selected_agent_session_uses_resolved_agent_id(self):
        orchestrator = SimpleNamespace(register_agent_session=AsyncMock())

        with patch(
            "plugins.business.agent.backend.builtin.agent_worker_runtime.current_agent_orchestrator_v2",
            return_value=orchestrator,
        ):
            await react_agent_module._register_selected_agent_session(
                conversation_id="conv-1",
                project_id="proj-1",
                selected_agent_id="builtin:sisyphus",
            )

        orchestrator.register_agent_session.assert_awaited_once_with(
            agent_id="builtin:sisyphus",
            conversation_id="conv-1",
            project_id="proj-1",
        )

    @pytest.mark.asyncio
    async def test_register_selected_agent_session_propagates_generation_errors(self):
        error = RuntimeV2Error("missing_service", "operation orchestrator is unavailable")

        with (
            patch(
                "plugins.business.agent.backend.builtin.agent_worker_runtime.current_agent_orchestrator_v2",
                side_effect=error,
            ),
            pytest.raises(RuntimeV2Error) as raised,
        ):
            await react_agent_module._register_selected_agent_session(
                conversation_id="conv-1",
                project_id="proj-1",
                selected_agent_id="builtin:sisyphus",
            )

        assert raised.value is error

    def test_agent_with_static_tools(self):
        """Should work with static tools dict (backward compatibility)."""
        tools = {
            "tool1": MockTool("tool1", "First tool"),
            "tool2": MockTool("tool2", "Second tool"),
        }

        agent = ReActAgent(
            model="test-model",
            tools=tools,
        )

        raw_tools, tool_defs = agent._get_current_tools()
        assert len(tool_defs) == 2
        assert raw_tools == tools
        assert not agent._use_dynamic_tools

    def test_agent_with_tool_provider(self):
        """Should use tool_provider for dynamic tools."""
        call_count = 0

        def provide_tools() -> dict[str, Any]:
            nonlocal call_count
            call_count += 1
            # Return different tools based on call count
            if call_count <= 1:
                return {"tool1": MockTool("tool1")}
            else:
                return {
                    "tool1": MockTool("tool1"),
                    "tool2": MockTool("tool2"),
                }

        agent = ReActAgent(
            model="test-model",
            tool_provider=provide_tools,
        )

        assert agent._use_dynamic_tools

        # First call - should get 1 tool
        _raw_tools1, defs1 = agent._get_current_tools()
        assert len(defs1) == 1
        assert call_count == 1

        # Second call - should get 2 tools (hot-plugged)
        _raw_tools2, defs2 = agent._get_current_tools()
        assert len(defs2) == 2
        assert call_count == 2

    def test_tool_provider_called_each_time(self):
        """Should call tool_provider on each _get_current_tools() call."""
        call_count = 0

        def counting_provider() -> dict[str, Any]:
            nonlocal call_count
            call_count += 1
            return {"tool1": MockTool("tool1")}

        agent = ReActAgent(
            model="test-model",
            tool_provider=counting_provider,
        )

        # Multiple calls should increment counter
        agent._get_current_tools()
        agent._get_current_tools()
        agent._get_current_tools()

        assert call_count == 3

    def test_validation_requires_tools_or_provider(self):
        """Should raise error if no tools or provider specified."""
        with pytest.raises(ValueError) as exc_info:
            ReActAgent(model="test-model")

        assert (
            "tools" in str(exc_info.value).lower() or "tool_provider" in str(exc_info.value).lower()
        )

    def test_cached_tools_take_precedence(self):
        """Should use cached tool definitions if provided (Session Pool)."""
        from plugins.business.agent.engine.processor.processor import ToolDefinition

        cached_defs = [
            ToolDefinition(
                name="cached_tool",
                description="A cached tool",
                parameters={},
                execute=lambda **kwargs: "cached result",
            )
        ]

        agent = ReActAgent(
            model="test-model",
            _cached_tool_definitions=cached_defs,
        )

        assert not agent._use_dynamic_tools
        _raw_tools, defs = agent._get_current_tools()
        assert len(defs) == 1
        assert defs[0].name == "cached_tool"

    def test_tool_conversion_from_dict(self):
        """Should correctly convert tools dict to ToolDefinitions."""
        tools = {
            "test_tool": MockTool("test_tool", "A test description"),
        }

        agent = ReActAgent(
            model="test-model",
            tools=tools,
        )

        _, defs = agent._get_current_tools()
        assert len(defs) == 1
        assert defs[0].name == "test_tool"
        assert defs[0].description == "A test description"

    def test_empty_tool_provider_result(self):
        """Should handle empty tools from provider gracefully."""

        def empty_provider() -> dict[str, Any]:
            return {}

        agent = ReActAgent(
            model="test-model",
            tool_provider=empty_provider,
        )

        raw_tools, defs = agent._get_current_tools()
        assert len(defs) == 0
        assert raw_tools == {}


class TestHotPlugScenarios:
    """Real-world hot-plug scenarios."""

    def test_add_tool_at_runtime(self):
        """Simulate adding a tool at runtime."""
        registered_tools: dict[str, Any] = {
            "builtin_tool": MockTool("builtin_tool", "Always available"),
        }

        def dynamic_provider() -> dict[str, Any]:
            return registered_tools.copy()

        agent = ReActAgent(
            model="test-model",
            tool_provider=dynamic_provider,
        )

        # Initially 1 tool
        _, defs1 = agent._get_current_tools()
        assert len(defs1) == 1

        # Hot-plug: add new tool
        registered_tools["new_tool"] = MockTool("new_tool", "Newly added")

        # Now 2 tools
        _, defs2 = agent._get_current_tools()
        assert len(defs2) == 2
        tool_names = [d.name for d in defs2]
        assert "new_tool" in tool_names

    def test_remove_tool_at_runtime(self):
        """Simulate removing a tool at runtime."""
        registered_tools: dict[str, Any] = {
            "tool1": MockTool("tool1"),
            "tool2": MockTool("tool2"),
        }

        def dynamic_provider() -> dict[str, Any]:
            return registered_tools.copy()

        agent = ReActAgent(
            model="test-model",
            tool_provider=dynamic_provider,
        )

        # Initially 2 tools
        _, defs1 = agent._get_current_tools()
        assert len(defs1) == 2

        # Hot-unplug: remove tool
        del registered_tools["tool2"]

        # Now 1 tool
        _, defs2 = agent._get_current_tools()
        assert len(defs2) == 1
        assert defs2[0].name == "tool1"

    def test_mcp_tool_integration_simulation(self):
        """Simulate MCP server tools being hot-plugged."""
        builtin_tools = {"builtin": MockTool("builtin")}
        mcp_tools: dict[str, Any] = {}

        def unified_provider() -> dict[str, Any]:
            # Simulate aggregating builtin + MCP tools
            all_tools = {}
            all_tools.update(builtin_tools)
            all_tools.update(mcp_tools)
            return all_tools

        agent = ReActAgent(
            model="test-model",
            tool_provider=unified_provider,
        )

        # Initially only builtin
        _, defs1 = agent._get_current_tools()
        assert len(defs1) == 1

        # MCP server connects and registers tools
        mcp_tools["mcp_read_file"] = MockTool("mcp_read_file", "MCP: Read a file")
        mcp_tools["mcp_write_file"] = MockTool("mcp_write_file", "MCP: Write a file")

        # Now 3 tools (1 builtin + 2 MCP)
        _, defs2 = agent._get_current_tools()
        assert len(defs2) == 3

        # MCP server disconnects
        mcp_tools.clear()

        # Back to 1 builtin tool
        _, defs3 = agent._get_current_tools()
        assert len(defs3) == 1


class TestRequestScopedConfigSeamForwarding:
    """Regression: the request-scoped config copy must keep the I2 loop seam."""

    def test_provider_id_and_loop_resolver_forwarded(self):
        """_stream_create_processor_config must forward provider_id/loop_resolver."""
        from src.infrastructure.agent.core.tool_selector import ToolSelectionContext
        from src.infrastructure.plugins.v2.agent_runtime_dispatcher import (
            PinnedAgentRuntimeDispatcherV2,
        )

        resolver = object()
        agent = ReActAgent(model="test-model", tools={})
        agent.config.provider_id = "zai_coding"
        agent.config.loop_resolver = resolver
        operation = SimpleNamespace(require=lambda service: PinnedAgentRuntimeDispatcherV2())

        with patch(
            "src.infrastructure.plugins.v2.boundary.current_operation_context_v2",
            return_value=operation,
        ):
            new_config = agent._stream_create_processor_config(
                agent.config,
                ToolSelectionContext(),
                tool_set=_EMPTY_TOOL_SET,
            )

        assert new_config.provider_id == "zai_coding"
        assert new_config.loop_resolver is resolver

    def test_migrated_processor_hooks_use_pinned_v2_dispatcher(self):
        """The request copy must not expose the V1 registry to the main processor."""
        from src.infrastructure.agent.core.tool_selector import ToolSelectionContext
        from src.infrastructure.plugins.v2.agent_runtime_dispatcher import (
            AGENT_RUNTIME_DISPATCHER_SERVICE_V2,
            PinnedAgentRuntimeDispatcherV2,
        )

        agent = ReActAgent(model="test-model", tools={})
        dispatcher = PinnedAgentRuntimeDispatcherV2()
        operation = SimpleNamespace(require=lambda service: dispatcher)

        with patch(
            "src.infrastructure.plugins.v2.boundary.current_operation_context_v2",
            return_value=operation,
        ):
            new_config = agent._stream_create_processor_config(
                agent.config,
                ToolSelectionContext(),
                tool_set=_EMPTY_TOOL_SET,
            )

        assert not hasattr(new_config, "plugin_registry")
        assert new_config.plugin_event_dispatcher is dispatcher
        assert not hasattr(new_config, "runtime_hook_overrides")
        assert operation.require(AGENT_RUNTIME_DISPATCHER_SERVICE_V2) is dispatcher

    def test_processor_config_requires_a_pinned_v2_operation(self):
        from src.infrastructure.agent.core.tool_selector import ToolSelectionContext
        from src.infrastructure.plugins.v2.runtime import RuntimeV2Error

        agent = ReActAgent(model="test-model", tools={})

        with pytest.raises(RuntimeV2Error) as error:
            agent._stream_create_processor_config(
                agent.config,
                ToolSelectionContext(),
                tool_set=_EMPTY_TOOL_SET,
            )

        assert error.value.code == "operation_context_not_pinned"

    def test_processor_config_rejects_invalid_v2_dispatcher_service(self):
        from src.infrastructure.agent.core.tool_selector import ToolSelectionContext
        from src.infrastructure.plugins.v2.runtime import RuntimeV2Error

        agent = ReActAgent(model="test-model", tools={})
        operation = SimpleNamespace(require=lambda service: object())

        with (
            patch(
                "src.infrastructure.plugins.v2.boundary.current_operation_context_v2",
                return_value=operation,
            ),
            pytest.raises(RuntimeV2Error) as error,
        ):
            agent._stream_create_processor_config(
                agent.config,
                ToolSelectionContext(),
                tool_set=_EMPTY_TOOL_SET,
            )

        assert error.value.code == "invalid_agent_runtime_dispatcher"


@pytest.mark.parametrize("mode", ["plan", "build"])
def test_processor_copies_resolved_turn_mode_over_stale_runtime_context(mode):
    from src.infrastructure.agent.core.tool_selector import ToolSelectionContext
    from src.infrastructure.plugins.v2.agent_runtime_dispatcher import (
        PinnedAgentRuntimeDispatcherV2,
    )

    agent = ReActAgent(model="test-model", tools={})
    agent.config.runtime_context = {"effective_mode": "stale", "selected_agent_id": "keep"}
    operation = SimpleNamespace(require=lambda service: PinnedAgentRuntimeDispatcherV2())
    with patch(
        "src.infrastructure.plugins.v2.boundary.current_operation_context_v2",
        return_value=operation,
    ):
        config = agent._stream_create_processor_config(
            agent.config,
            ToolSelectionContext(metadata={"effective_mode": mode}),
            tool_set=_EMPTY_TOOL_SET,
        )
    assert config.runtime_context["effective_mode"] == mode
    assert config.runtime_context["selected_agent_id"] == "keep"
    assert agent.config.runtime_context["effective_mode"] == "stale"
