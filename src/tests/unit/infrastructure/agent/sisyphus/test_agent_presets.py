"""Unit tests for declarative YAML Agent Presets and layered overrides (P3-2)."""

from __future__ import annotations

import pytest

from src.domain.model.agent.agent_definition import (
    MAX_ITERATIONS_EXPLICIT_METADATA_KEY,
    MAX_TOKENS_EXPLICIT_METADATA_KEY,
    TEMPERATURE_EXPLICIT_METADATA_KEY,
)
from src.infrastructure.agent.sisyphus.builtin_agent import (
    BUILTIN_ALL_ACCESS_ID,
    BUILTIN_SISYPHUS_ID,
    BUILTIN_WORKSPACE_PLANNER_ID,
    BUILTIN_WORKSPACE_VERIFIER_ID,
    build_builtin_agent_from_preset,
    get_builtin_agent_by_id,
    get_builtin_agent_by_name,
    list_builtin_agents,
)
from src.infrastructure.agent.sisyphus.preset_loader import load_builtin_presets


@pytest.mark.unit
def test_all_seven_builtin_presets_load_and_inherit_tenant_runtime_config() -> None:
    presets = load_builtin_presets()
    assert len(presets) == 7

    agents = list_builtin_agents(tenant_id="tenant-1", project_id="proj-1")
    assert len(agents) == 7
    assert {a.id for a in agents} >= {
        BUILTIN_ALL_ACCESS_ID,
        BUILTIN_SISYPHUS_ID,
        BUILTIN_WORKSPACE_PLANNER_ID,
        BUILTIN_WORKSPACE_VERIFIER_ID,
    }
    for agent in agents:
        assert agent.metadata[TEMPERATURE_EXPLICIT_METADATA_KEY] is False
        assert agent.metadata[MAX_TOKENS_EXPLICIT_METADATA_KEY] is False
        assert agent.metadata[MAX_ITERATIONS_EXPLICIT_METADATA_KEY] is False
        assert agent.system_prompt.strip() != ""


@pytest.mark.unit
def test_layered_profile_tenant_project_overrides_patch_by_id_without_code_changes() -> None:
    profile_layer = {
        BUILTIN_ALL_ACCESS_ID: {
            "system_prompt_append": "Follow enterprise compliance rules.",
            "isolate": {"memory": "tenant-memory-iso"},
        }
    }
    tenant_layer = {
        BUILTIN_ALL_ACCESS_ID: {
            "temperature": 0.05,
            "allowed_tools": ["read", "grep", "run_code"],
        }
    }
    project_layer = {
        BUILTIN_ALL_ACCESS_ID: {
            "system_prompt_append": "Prefer Rust tests for agi-stack changes.",
            "max_iterations": 12,
        }
    }

    patched = build_builtin_agent_from_preset(
        BUILTIN_ALL_ACCESS_ID,
        tenant_id="t-1",
        project_id="p-1",
        override_layers=[profile_layer, tenant_layer, project_layer],
    )
    assert "Follow enterprise compliance rules." in patched.system_prompt
    assert "Prefer Rust tests for agi-stack changes." in patched.system_prompt
    assert patched.allowed_tools == ["read", "grep", "run_code"]
    assert patched.temperature == pytest.approx(0.05)
    assert patched.max_iterations == 12
    assert patched.metadata[TEMPERATURE_EXPLICIT_METADATA_KEY] is True
    assert patched.metadata[MAX_ITERATIONS_EXPLICIT_METADATA_KEY] is True
    assert patched.metadata[MAX_TOKENS_EXPLICIT_METADATA_KEY] is False
    assert patched.metadata["preset_isolate"] == {"memory": "tenant-memory-iso"}

    # Lookup by id and name also honor layered overrides.
    by_name = get_builtin_agent_by_name(
        "agi-stack", tenant_id="t-1", override_layers=[tenant_layer]
    )
    assert by_name is not None
    assert by_name.allowed_tools == ["read", "grep", "run_code"]

    by_id = get_builtin_agent_by_id(
        BUILTIN_SISYPHUS_ID, tenant_id="t-1", override_layers=[tenant_layer]
    )
    assert by_id is not None
    assert by_id.metadata[TEMPERATURE_EXPLICIT_METADATA_KEY] is False


@pytest.mark.unit
def test_unknown_preset_override_fails_closed() -> None:
    with pytest.raises(ValueError, match="unknown builtin preset id"):
        load_builtin_presets(override_layers=[{"builtin:does-not-exist": {"temperature": 0.1}}])
