"""Preserve tenant authority and old leases while reading the declared planner preset."""

from dataclasses import replace
from pathlib import Path

import pytest

from plugins.business.agent.backend.builtin.agent_definition import (
    AGENT_DEFINITION_RESOLVER_SERVICE_V2,
    AgentDefinitionResolverV2,
)
from src.domain.model.agent.agent_definition import Agent
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.agent.sisyphus.builtin_agent import (
    BUILTIN_WORKSPACE_PLANNER_ID,
    build_builtin_workspace_planner_agent,
)
from src.infrastructure.plugins.v2.boundary import pin_operation_context_v2
from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
from src.infrastructure.plugins.v2.composer import (
    compose_profile_v2,
    load_plugin_manifests_v2,
    load_profile_document_v2,
)
from src.infrastructure.plugins.v2.runtime import GenerationManagerV2, LoaderV2, RuntimeV2Error

pytestmark = pytest.mark.unit
_ROOT = Path(__file__).resolve().parents[6]
_PROFILE = _ROOT / "config/plugin-profiles/memstack-default.v2.yaml"
_MANIFEST = _ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
_PLANNER_ENTRY = "builtin-agent-definition-workspace-planner"
_SCOPE = ScopeV2(
    kind=ScopeKindV2.SESSION, tenant_id="tenant", project_id="project", session_id="chat"
)


def _snapshot(generation, *, config_edit=None, entry_edit=None):
    profile = load_profile_document_v2(_PROFILE)
    result = []
    for entry in profile.entries:
        if entry.entry_id == _PLANNER_ENTRY:
            if config_edit is not None:
                entry = replace(entry, config=config_edit(dict(entry.config)))
            if entry_edit is not None:
                entry = entry_edit(entry)
        result.append(entry)
    return compose_profile_v2(
        replace(profile, entries=tuple(result)),
        load_plugin_manifests_v2((_MANIFEST,)),
        generation=generation,
    )


async def _resolve(operation):
    resolver = operation.require(AGENT_DEFINITION_RESOLVER_SERVICE_V2)
    assert isinstance(resolver, AgentDefinitionResolverV2)
    agent = await resolver.resolve(
        agent_id=BUILTIN_WORKSPACE_PLANNER_ID, tenant_id="tenant", project_id="project"
    )
    assert isinstance(agent, Agent)
    return agent


async def test_default_is_equivalent_and_active_turn_keeps_its_preset():
    manager = GenerationManagerV2()
    loader = LoaderV2(builtin_runtime_definitions_v2())
    await manager.publish(await loader.stage(_snapshot(1)))
    classic = build_builtin_workspace_planner_agent("tenant", project_id="project")
    try:
        async with pin_operation_context_v2(manager, operation_id="old", scope=_SCOPE) as old:
            original = await _resolve(old)
            assert (
                replace(original, created_at=classic.created_at, updated_at=classic.updated_at)
                == classic
            )
            proposed = _snapshot(
                2,
                config_edit=lambda config: {
                    **config,
                    "preset": {"max_tokens": 4000, "max_iterations": 6},
                },
            )
            await manager.publish(await loader.stage(proposed))
            still_pinned = await _resolve(old)
            assert (still_pinned.max_tokens, still_pinned.max_iterations) == (8192, 12)
        async with pin_operation_context_v2(manager, operation_id="new", scope=_SCOPE) as current:
            updated = await _resolve(current)
            assert (updated.max_tokens, updated.max_iterations) == (4000, 6)
            assert updated.allowed_tools == classic.allowed_tools
            assert updated.allowed_mcp_servers == classic.allowed_mcp_servers
            assert not updated.can_spawn
            assert not updated.has_explicit_max_tokens()
            assert not updated.has_explicit_max_iterations()
        legacy = _snapshot(
            3, config_edit=lambda config: {k: v for k, v in config.items() if k != "preset"}
        )
        await manager.publish(await loader.stage(legacy))
        async with pin_operation_context_v2(manager, operation_id="legacy", scope=_SCOPE) as active:
            legacy_agent = await _resolve(active)
            assert (legacy_agent.max_tokens, legacy_agent.max_iterations) == (8192, 12)
    finally:
        await manager.close()


@pytest.mark.parametrize(
    "change",
    [
        lambda config: {**config, "preset": {"max_tokens": 8193, "max_iterations": 12}},
        lambda config: {**config, "preset": {"max_tokens": 8192, "max_iterations": True}},
        lambda config: {**config, "preset": {**config["preset"], "allowed_tools": ["*"]}},
        lambda config: {**config, "agent_id": "builtin:all-access"},
    ],
)
def test_preset_contract_rejects_nonplanner_unbounded_or_permission_config(change):
    with pytest.raises(RuntimeV2Error) as error:
        LoaderV2().plan(_snapshot(1, config_edit=change))
    assert error.value.code == "invalid_module_config"


async def test_preset_is_rejected_outside_the_root_contribution():
    snapshot = _snapshot(
        1,
        entry_edit=lambda entry: replace(
            entry, scope=ScopeV2(kind=ScopeKindV2.TENANT, tenant_id="tenant")
        ),
    )
    with pytest.raises(ValueError, match="only the root workspace planner"):
        await LoaderV2(builtin_runtime_definitions_v2()).stage(snapshot)
