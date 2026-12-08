"""Tests for Phase 7.1: Multi-SubAgent orchestration in stream().

Tests that ReActAgent correctly routes to parallel/chain/single SubAgent
execution based on TaskDecomposer results.
"""

import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from types import MappingProxyType, SimpleNamespace
from unittest.mock import MagicMock, patch

import pytest

from plugins.business.agent.backend.builtin.tool_set import ToolSetV2
from src.domain.model.agent.subagent import SubAgent
from src.domain.model.agent.subagent_result import SubAgentResult
from src.domain.model.plugins.runtime import PluginGenerationDescriptorV2
from src.infrastructure.agent.core.processor import ToolDefinition
from src.infrastructure.agent.core.subagent_tool_set_v2 import InheritedToolSetV2
from src.infrastructure.agent.subagent.run_registry import SubAgentRunRegistry
from src.infrastructure.agent.subagent.task_decomposer import SubTask
from src.infrastructure.plugins.v2.runtime import FiberPhaseV2, RuntimeV2Error


class _FakeForkedOperationV2:
    descriptor = PluginGenerationDescriptorV2(
        profile_id="unit-test",
        generation=1,
        digest="0" * 64,
    )

    def __init__(self, *, admission_error: BaseException | None = None) -> None:
        self.admission_error = admission_error
        self.admitted = False
        self.exited = False
        self.released = False

    @asynccontextmanager
    async def admit(self, **_kwargs) -> AsyncIterator[SimpleNamespace]:
        self.admitted = True
        try:
            if self.admission_error is not None:
                raise self.admission_error
            yield SimpleNamespace(descriptor=self.descriptor)
        finally:
            self.exited = True
            await self.release()

    async def release(self) -> None:
        self.released = True


class _TestOperationV2:
    operation_id = "unit-parent-turn"
    descriptor = _FakeForkedOperationV2.descriptor
    phase = FiberPhaseV2.ACTIVE

    async def effect(self, setup, *, label: str) -> None:
        assert label
        result = setup()
        if hasattr(result, "__await__"):
            result = await result


_SUBAGENT_REBINDABLE_TOOL_NAMES = (
    "delegate_to_subagent",
    "parallel_delegate_subagents",
    "sessions_spawn",
    "sessions_list",
    "sessions_history",
    "sessions_timeline",
    "sessions_overview",
    "sessions_wait",
    "sessions_ack",
    "sessions_send",
    "subagents",
)


def _inherited_tool_set() -> InheritedToolSetV2:
    names = ("test_tool", *_SUBAGENT_REBINDABLE_TOOL_NAMES)
    tools = {name: SimpleNamespace(description=name) for name in names}
    return InheritedToolSetV2(
        tool_set=ToolSetV2(
            tools=MappingProxyType(tools),
            definitions=tuple(
                ToolDefinition(name, name, {}, lambda **_kwargs: None) for name in names
            ),
        ),
        generation_descriptor=_FakeForkedOperationV2.descriptor,
        owner_operation_id=_TestOperationV2.operation_id,
        rebindable_tool_names=frozenset(_SUBAGENT_REBINDABLE_TOOL_NAMES),
    )


def _make_subagent(name: str = "test-agent") -> SubAgent:
    return SubAgent.create(
        tenant_id="tenant-1",
        name=name,
        display_name=name.title(),
        system_prompt=f"You are {name}.",
        trigger_description=f"Trigger for {name}",
        trigger_keywords=[name],
    )


def _make_react_agent(**kwargs):
    from plugins.business.agent.engine.react.react_agent import ReActAgent

    defaults = {
        "model": "test-model",
        "tools": {"test_tool": MagicMock()},
        "enable_subagent_as_tool": False,  # Test legacy pre-routing behavior
    }
    defaults.update(kwargs)
    agent = ReActAgent(**defaults)
    registry = SubAgentRunRegistry()

    def resolver() -> SubAgentRunRegistry:
        return registry

    async def reserve_operation() -> _FakeForkedOperationV2:
        return _FakeForkedOperationV2()

    agent._session_runner.deps.subagent_run_registry_resolver = resolver
    agent._session_runner.deps.operation_reserver = reserve_operation
    inherited_tool_set = _inherited_tool_set()
    operation = _TestOperationV2()
    agent._session_runner.deps.inherited_tool_set_fn = lambda: inherited_tool_set
    agent._session_runner.deps.operation_context_fn = lambda: operation
    agent._tool_builder.deps.subagent_run_registry_resolver = resolver
    return agent


def _run_registry(agent):
    return agent._session_runner.deps.subagent_run_registry


def _make_result(name: str = "agent", success: bool = True) -> SubAgentResult:
    return SubAgentResult(
        subagent_id=f"id-{name}",
        subagent_name=name,
        summary=f"Result from {name}",
        success=success,
        final_content=f"Content from {name}",
        tokens_used=100,
        tool_calls_count=2,
        execution_time_ms=500,
    )


# === Initialization Tests ===


@pytest.mark.unit
class TestTaskDecomposerInit:
    """Test ReActAgent initialization (post task-decomposer removal)."""

    def test_result_aggregator_always_created(self):
        agent = _make_react_agent()
        assert agent._result_aggregator is not None


# === Topological Sort Tests ===


@pytest.mark.unit
class TestTopologicalSort:
    """Test _topological_sort_subtasks."""

    def test_no_dependencies(self):
        from plugins.business.agent.engine.react.react_agent import ReActAgent

        tasks = [
            SubTask(id="t1", description="Task 1"),
            SubTask(id="t2", description="Task 2"),
        ]
        result = ReActAgent._topological_sort_subtasks(tasks)
        assert len(result) == 2
        ids = [r.id for r in result]
        assert "t1" in ids and "t2" in ids

    def test_linear_chain(self):
        from plugins.business.agent.engine.react.react_agent import ReActAgent

        tasks = [
            SubTask(id="t1", description="Task 1"),
            SubTask(id="t2", description="Task 2", dependencies=("t1",)),
            SubTask(id="t3", description="Task 3", dependencies=("t2",)),
        ]
        result = ReActAgent._topological_sort_subtasks(tasks)
        ids = [r.id for r in result]
        assert ids == ["t1", "t2", "t3"]

    def test_diamond_deps(self):
        from plugins.business.agent.engine.react.react_agent import ReActAgent

        tasks = [
            SubTask(id="t1", description="Root"),
            SubTask(id="t2", description="Left", dependencies=("t1",)),
            SubTask(id="t3", description="Right", dependencies=("t1",)),
            SubTask(id="t4", description="Merge", dependencies=("t2", "t3")),
        ]
        result = ReActAgent._topological_sort_subtasks(tasks)
        ids = [r.id for r in result]
        assert ids.index("t1") < ids.index("t2")
        assert ids.index("t1") < ids.index("t3")
        assert ids.index("t2") < ids.index("t4")
        assert ids.index("t3") < ids.index("t4")


# === Sessionized Runtime Tests ===


@pytest.mark.unit
class TestSessionizedRuntime:
    """Test detached session runtime behavior."""

    async def _wait_session_finish(self, agent, run_id: str) -> None:
        for _ in range(50):
            if run_id not in agent._subagent_session_tasks:
                return
            await asyncio.sleep(0.01)

    async def test_launch_session_retries_completion_announce_metadata(self):
        sa = _make_subagent("researcher")
        agent = _make_react_agent(subagents=[sa], enable_subagent_as_tool=True)

        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Do work",
            run_id="run-announce-retry",
        )
        registry.mark_running("c1", run.run_id)

        async def _mock_execute_subagent(*args, **kwargs):
            yield {
                "type": "complete",
                "data": {
                    "content": "all good",
                    "subagent_result": {
                        "success": True,
                        "summary": "done",
                        "execution_time_ms": 10,
                        "tokens_used": 7,
                    },
                },
                "timestamp": "t",
            }

        original_attach = registry.attach_metadata
        announce_attach_calls = {"count": 0}

        def _flaky_attach(*args, **kwargs):
            metadata = kwargs.get("metadata")
            if metadata is None and len(args) >= 3:
                metadata = args[2]
            if isinstance(metadata, dict) and "announce_payload" in metadata:
                announce_attach_calls["count"] += 1
                if announce_attach_calls["count"] == 1:
                    return None
            return original_attach(*args, **kwargs)

        with (
            patch.object(
                agent._session_runner,
                "execute_subagent",
                side_effect=_mock_execute_subagent,
            ),
            patch.object(registry, "attach_metadata", side_effect=_flaky_attach),
        ):
            await agent._launch_subagent_session(
                run_id=run.run_id,
                subagent=sa,
                available_subagents=agent.subagents,
                user_message="Do work",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            )
            await self._wait_session_finish(agent, run.run_id)

        final = registry.get_run("c1", run.run_id)
        assert final is not None
        assert final.metadata.get("announce_status") == "delivered"
        assert final.metadata.get("announce_attempt_count") == 2
        announce_events = final.metadata.get("announce_events")
        assert isinstance(announce_events, list)
        announce_types = [event.get("type") for event in announce_events]
        assert "completion_retry" in announce_types
        assert "completion_delivered" in announce_types

    async def test_launch_session_emits_lifecycle_hooks(self):
        sa = _make_subagent("researcher")
        hook_events: list[dict] = []

        async def _hook(event: dict) -> None:
            hook_events.append(event)

        agent = _make_react_agent(
            subagents=[sa],
            enable_subagent_as_tool=True,
            subagent_lifecycle_hook=_hook,
        )

        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Hooked task",
            run_id="run-hook",
        )
        registry.mark_running("c1", run.run_id)

        async def _mock_execute_subagent(*args, **kwargs):
            yield {
                "type": "complete",
                "data": {
                    "content": "ok",
                    "subagent_result": {
                        "success": True,
                        "summary": "done",
                        "execution_time_ms": 10,
                        "tokens_used": 1,
                    },
                },
                "timestamp": "t",
            }

        with patch.object(
            agent._session_runner,
            "execute_subagent",
            side_effect=_mock_execute_subagent,
        ):
            await agent._launch_subagent_session(
                run_id=run.run_id,
                subagent=sa,
                available_subagents=agent.subagents,
                user_message="Hooked task",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
                spawn_mode="session",
                thread_requested=True,
            )
            await self._wait_session_finish(agent, run.run_id)

        event_types = [event["type"] for event in hook_events]
        assert event_types[0] == "subagent_spawning"
        assert "subagent_spawned" in event_types
        assert event_types[-1] == "subagent_ended"
        ended_event = hook_events[-1]
        assert ended_event["run_id"] == run.run_id
        assert ended_event["status"] == "completed"

    async def test_launch_session_ignores_lifecycle_hook_failures(self):
        sa = _make_subagent("researcher")

        async def _failing_hook(event: dict) -> None:
            raise RuntimeError("hook down")

        agent = _make_react_agent(
            subagents=[sa],
            enable_subagent_as_tool=True,
            subagent_lifecycle_hook=_failing_hook,
        )

        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Task",
            run_id="run-hook-fail",
        )
        registry.mark_running("c1", run.run_id)

        async def _mock_execute_subagent(*args, **kwargs):
            yield {
                "type": "complete",
                "data": {
                    "content": "ok",
                    "subagent_result": {
                        "success": True,
                        "summary": "done",
                        "execution_time_ms": 10,
                        "tokens_used": 1,
                    },
                },
                "timestamp": "t",
            }

        with patch.object(
            agent._session_runner,
            "execute_subagent",
            side_effect=_mock_execute_subagent,
        ):
            await agent._launch_subagent_session(
                run_id=run.run_id,
                subagent=sa,
                available_subagents=agent.subagents,
                user_message="Task",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            )
            await self._wait_session_finish(agent, run.run_id)

        final = registry.get_run("c1", run.run_id)
        assert final is not None
        assert final.status.value == "completed"

    async def test_launch_session_releases_reservation_when_admission_fails(self):
        sa = _make_subagent("researcher")
        agent = _make_react_agent(subagents=[sa], enable_subagent_as_tool=True)
        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Task",
            run_id="run-admission-fail",
        )
        registry.mark_running("c1", run.run_id)
        reservation = _FakeForkedOperationV2(
            admission_error=RuntimeV2Error("admission_failed", "admission failed")
        )

        async def reserve_operation() -> _FakeForkedOperationV2:
            return reservation

        agent._session_runner.deps.operation_reserver = reserve_operation

        with pytest.raises(RuntimeV2Error) as error:
            await agent._launch_subagent_session(
                run_id=run.run_id,
                subagent=sa,
                available_subagents=agent.subagents,
                user_message="Task",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            )

        assert error.value.code == "admission_failed"
        assert reservation.admitted is True
        assert reservation.exited is True
        assert reservation.released is True
        assert run.run_id not in agent._subagent_session_tasks
        failed = registry.get_run("c1", run.run_id)
        assert failed is not None
        assert failed.status.value == "failed"

    async def test_launch_session_cancels_admitted_task_when_launch_hook_fails(self):
        sa = _make_subagent("researcher")
        agent = _make_react_agent(subagents=[sa], enable_subagent_as_tool=True)
        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Task",
            run_id="run-launch-hook-fail",
        )
        registry.mark_running("c1", run.run_id)
        reservation = _FakeForkedOperationV2()

        async def reserve_operation() -> _FakeForkedOperationV2:
            return reservation

        async def fail_launch_hooks(**_kwargs) -> None:
            raise RuntimeError("launch hook failed")

        agent._session_runner.deps.operation_reserver = reserve_operation
        agent._session_runner.launch_emit_lifecycle_hooks = fail_launch_hooks

        with pytest.raises(RuntimeError, match="launch hook failed"):
            await agent._launch_subagent_session(
                run_id=run.run_id,
                subagent=sa,
                available_subagents=agent.subagents,
                user_message="Task",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            )

        assert reservation.admitted is True
        assert reservation.exited is True
        assert reservation.released is True
        assert run.run_id not in agent._subagent_session_tasks
        failed = registry.get_run("c1", run.run_id)
        assert failed is not None
        assert failed.status.value == "failed"

    async def test_launch_session_releases_reservation_when_supervisor_is_closed(self):
        sa = _make_subagent("researcher")
        agent = _make_react_agent(subagents=[sa], enable_subagent_as_tool=True)
        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Task",
            run_id="run-supervisor-closed",
        )
        registry.mark_running("c1", run.run_id)
        reservation = _FakeForkedOperationV2()

        async def reserve_operation() -> _FakeForkedOperationV2:
            return reservation

        agent._session_runner.deps.operation_reserver = reserve_operation
        await agent._detached_subagent_task_supervisor.shutdown()

        with pytest.raises(RuntimeV2Error) as error:
            await agent._launch_subagent_session(
                run_id=run.run_id,
                subagent=sa,
                available_subagents=agent.subagents,
                user_message="Task",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            )

        assert error.value.code == "detached_subagent_supervisor_closed"
        assert reservation.admitted is False
        assert reservation.released is True
        assert run.run_id not in agent._subagent_session_tasks
        failed = registry.get_run("c1", run.run_id)
        assert failed is not None
        assert failed.status.value == "failed"

    async def test_launch_session_cancelled_before_first_step_settles_admission(self):
        sa = _make_subagent("researcher")
        agent = _make_react_agent(subagents=[sa], enable_subagent_as_tool=True)
        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Task",
            run_id="run-pre-start-cancel",
        )
        registry.mark_running("c1", run.run_id)
        reservation = _FakeForkedOperationV2()

        async def reserve_operation() -> _FakeForkedOperationV2:
            return reservation

        supervisor = agent._detached_subagent_task_supervisor
        create_task = supervisor.create_task

        def create_cancelled_task(**kwargs):
            task = create_task(**kwargs)
            task.cancel()
            return task

        agent._session_runner.deps.operation_reserver = reserve_operation

        with (
            patch.object(supervisor, "create_task", side_effect=create_cancelled_task),
            pytest.raises(RuntimeV2Error) as error,
        ):
            await asyncio.wait_for(
                agent._launch_subagent_session(
                    run_id=run.run_id,
                    subagent=sa,
                    available_subagents=agent.subagents,
                    user_message="Task",
                    conversation_id="c1",
                    conversation_context=[],
                    project_id="p1",
                    tenant_id="t1",
                ),
                timeout=1,
            )

        assert error.value.code == "detached_subagent_launch_cancelled"
        assert reservation.admitted is False
        assert reservation.released is True
        assert run.run_id not in agent._subagent_session_tasks
        cancelled = registry.get_run("c1", run.run_id)
        assert cancelled is not None
        assert cancelled.status.value == "cancelled"

    async def test_launch_session_reports_shutdown_during_launch_hook(self):
        sa = _make_subagent("researcher")
        agent = _make_react_agent(subagents=[sa], enable_subagent_as_tool=True)
        registry = _run_registry(agent)
        run = registry.create_run(
            conversation_id="c1",
            subagent_name=sa.name,
            task="Task",
            run_id="run-launch-hook-shutdown",
        )
        registry.mark_running("c1", run.run_id)
        reservation = _FakeForkedOperationV2()
        hook_started = asyncio.Event()
        release_hook = asyncio.Event()

        async def reserve_operation() -> _FakeForkedOperationV2:
            return reservation

        async def block_launch_hooks(**_kwargs) -> None:
            hook_started.set()
            await release_hook.wait()

        agent._session_runner.deps.operation_reserver = reserve_operation
        agent._session_runner.launch_emit_lifecycle_hooks = block_launch_hooks

        launch = asyncio.create_task(
            agent._launch_subagent_session(
                run_id=run.run_id,
                subagent=sa,
                available_subagents=agent.subagents,
                user_message="Task",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            )
        )
        await asyncio.wait_for(hook_started.wait(), timeout=1)

        await asyncio.wait_for(agent._detached_subagent_task_supervisor.shutdown(), timeout=1)
        release_hook.set()

        with pytest.raises(RuntimeV2Error) as error:
            await asyncio.wait_for(launch, timeout=1)

        assert error.value.code == "detached_subagent_launch_cancelled"
        assert reservation.admitted is True
        assert reservation.exited is True
        assert reservation.released is True
        assert run.run_id not in agent._subagent_session_tasks
        cancelled = registry.get_run("c1", run.run_id)
        assert cancelled is not None
        assert cancelled.status.value == "cancelled"


@pytest.mark.unit
class TestNestedSessionToolInjection:
    """Test nested subagent tool injection behavior by delegation depth."""

    async def test_execute_subagent_injects_nested_session_tools_at_depth_one(self):
        researcher = _make_subagent("researcher")
        coder = _make_subagent("coder")
        agent = _make_react_agent(
            subagents=[researcher, coder],
            enable_subagent_as_tool=True,
            max_subagent_delegation_depth=2,
        )
        captured_tool_names: list[str] = []

        class FakeSubAgentProcess:
            def __init__(self, *args, **kwargs) -> None:
                nonlocal captured_tool_names
                tools = kwargs["tools"]
                captured_tool_names = [tool.name for tool in tools]
                self.result = _make_result(kwargs["subagent"].name)

            async def execute(self):
                if False:
                    yield {}

        with patch(
            "src.infrastructure.agent.subagent.process.SubAgentProcess", FakeSubAgentProcess
        ):
            events = []
            async for event in agent._execute_subagent(
                subagent=researcher,
                available_subagents=[researcher, coder],
                user_message="delegate and monitor",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
                conversation_id="c1",
                delegation_depth=1,
            ):
                events.append(event)

        assert "delegate_to_subagent" in captured_tool_names
        assert "subagents" in captured_tool_names
        assert "sessions_list" in captured_tool_names
        assert "sessions_history" in captured_tool_names
        assert "sessions_wait" in captured_tool_names
        assert "sessions_timeline" in captured_tool_names
        assert "sessions_overview" in captured_tool_names
        assert not any(name.endswith("_v2") for name in captured_tool_names)
        assert events[-1]["type"] == "complete"

    async def test_execute_subagent_skips_nested_tools_at_depth_limit(self):
        researcher = _make_subagent("researcher")
        coder = _make_subagent("coder")
        agent = _make_react_agent(
            subagents=[researcher, coder],
            enable_subagent_as_tool=True,
            max_subagent_delegation_depth=2,
        )
        captured_tool_names: list[str] = []

        class FakeSubAgentProcess:
            def __init__(self, *args, **kwargs) -> None:
                nonlocal captured_tool_names
                tools = kwargs["tools"]
                captured_tool_names = [tool.name for tool in tools]
                self.result = SimpleNamespace(
                    final_content="ok",
                    to_event_data=lambda: {"summary": "ok", "success": True},
                )

            async def execute(self):
                if False:
                    yield {}

        with patch(
            "src.infrastructure.agent.subagent.process.SubAgentProcess", FakeSubAgentProcess
        ):
            events = []
            async for event in agent._execute_subagent(
                subagent=researcher,
                available_subagents=[researcher, coder],
                user_message="depth limited",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
                conversation_id="c1",
                delegation_depth=2,
            ):
                events.append(event)

        assert "delegate_to_subagent" not in captured_tool_names
        assert "subagents" not in captured_tool_names
        assert "sessions_list" not in captured_tool_names
        assert events[-1]["type"] == "complete"

    async def test_nested_tools_do_not_fallback_to_static_subagents(self):
        researcher = _make_subagent("researcher")
        static_coder = _make_subagent("static-coder")
        agent = _make_react_agent(
            subagents=[researcher, static_coder],
            enable_subagent_as_tool=True,
            max_subagent_delegation_depth=2,
        )
        captured_tool_names: list[str] = []

        class FakeSubAgentProcess:
            def __init__(self, *args, **kwargs) -> None:
                nonlocal captured_tool_names
                captured_tool_names = [tool.name for tool in kwargs["tools"]]
                self.result = _make_result(kwargs["subagent"].name)

            async def execute(self):
                if False:
                    yield {}

        with patch(
            "src.infrastructure.agent.subagent.process.SubAgentProcess", FakeSubAgentProcess
        ):
            async for _event in agent._execute_subagent(
                subagent=researcher,
                available_subagents=[researcher],
                user_message="no nested capability",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
                conversation_id="c1",
                delegation_depth=1,
            ):
                pass

        assert "delegate_to_subagent" not in captured_tool_names
        assert "subagents" not in captured_tool_names


# === _execute_parallel Tests ===


@pytest.mark.unit
class TestExecuteParallel:
    """Test _execute_parallel method."""

    async def test_parallel_emits_lifecycle_events(self):
        """Parallel execution emits started and completed events."""
        agents = [_make_subagent("researcher"), _make_subagent("coder")]
        agent = _make_react_agent(subagents=agents)

        subtasks = [
            SubTask(id="t1", description="Research", target_subagent="researcher"),
            SubTask(id="t2", description="Code", target_subagent="coder"),
        ]

        with patch(
            "src.infrastructure.agent.subagent.parallel_scheduler.ParallelScheduler"
        ) as MockScheduler:

            async def mock_execute(*a, **kw):
                yield {
                    "type": "subtask_started",
                    "data": {"task_id": "t1"},
                    "timestamp": "t",
                }
                yield {
                    "type": "subtask_completed",
                    "data": {"task_id": "t1", "result": _make_result("researcher")},
                    "timestamp": "t",
                }

            MockScheduler.return_value.execute = mock_execute

            events = []
            async for event in agent._execute_parallel(
                subtasks=subtasks,
                available_subagents=agents,
                user_message="Do both",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            ):
                events.append(event)

        types = [e["type"] for e in events]
        assert types[0] == "parallel_started"
        assert "parallel_completed" in types
        assert "complete" in types
        # Check parallel_started has task_count
        assert events[0]["data"]["task_count"] == 2


# === _execute_chain Tests ===


@pytest.mark.unit
class TestExecuteChain:
    """Test _execute_chain method."""

    async def test_chain_emits_lifecycle_events(self):
        """Chain execution delegates to SubAgentChain."""
        agents = [_make_subagent("researcher"), _make_subagent("writer")]
        agent = _make_react_agent(subagents=agents)

        subtasks = [
            SubTask(id="t1", description="Research", target_subagent="researcher"),
            SubTask(
                id="t2",
                description="Write",
                target_subagent="writer",
                dependencies=("t1",),
            ),
        ]

        with patch("src.infrastructure.agent.subagent.chain.SubAgentChain") as MockChain:
            mock_chain_instance = MockChain.return_value

            from src.infrastructure.agent.subagent.chain import ChainResult

            mock_chain_instance.result = ChainResult(
                steps_completed=2,
                total_steps=2,
                final_summary="Chain done",
                execution_time_ms=1000,
            )

            async def mock_execute(*a, **kw):
                yield {"type": "chain_started", "data": {}, "timestamp": "t"}
                yield {"type": "chain_step_completed", "data": {}, "timestamp": "t"}

            mock_chain_instance.execute = mock_execute

            events = []
            async for event in agent._execute_chain(
                subtasks=subtasks,
                available_subagents=agents,
                user_message="Research then write",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            ):
                events.append(event)

        types = [e["type"] for e in events]
        assert "chain_started" in types
        assert "complete" in types
        # Final complete should have chain content
        complete_event = next(e for e in events if e["type"] == "complete")
        assert complete_event["data"]["orchestration_mode"] == "chain"


# === _execute_background Tests ===


@pytest.mark.unit
class TestExecuteBackground:
    """Test _execute_background method."""

    async def test_background_emits_launch_event(self):
        """Background launch emits confirmation event."""
        sa = _make_subagent("researcher")
        agent = _make_react_agent(subagents=[sa])

        with patch.object(agent._background_executor, "launch", return_value="bg-abc123"):
            events = []
            async for event in agent._execute_background(
                subagent=sa,
                user_message="Long research task",
                conversation_id="c1",
                conversation_context=[],
                project_id="p1",
                tenant_id="t1",
            ):
                events.append(event)

        types = [e["type"] for e in events]
        assert "background_launched" in types
        assert "complete" in types

        launch_event = next(e for e in events if e["type"] == "background_launched")
        assert launch_event["data"]["execution_id"] == "bg-abc123"
        assert launch_event["data"]["subagent_name"] == "Researcher"

        complete_event = next(e for e in events if e["type"] == "complete")
        assert complete_event["data"]["orchestration_mode"] == "background"
