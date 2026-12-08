"""Built-in agent definitions and lookup helpers backed by declarative YAML presets."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from typing import Any

from src.domain.model.agent.agent_definition import Agent
from src.infrastructure.agent.sisyphus.preset_loader import (
    AgentPresetDefinition,
    builtin_metadata as _builtin_metadata,
    get_builtin_preset,
    load_builtin_presets,
)

BUILTIN_AGENT_NAMESPACE = "builtin"
BUILTIN_ALL_ACCESS_ID = f"{BUILTIN_AGENT_NAMESPACE}:all-access"
BUILTIN_ALL_ACCESS_NAME = "agi-stack"
BUILTIN_ALL_ACCESS_DISPLAY_NAME = "AGI Stack"
DEFAULT_GENERAL_AGENT_ID = BUILTIN_ALL_ACCESS_ID
BUILTIN_SISYPHUS_ID = f"{BUILTIN_AGENT_NAMESPACE}:sisyphus"
BUILTIN_SISYPHUS_NAME = "sisyphus"
BUILTIN_SISYPHUS_DISPLAY_NAME = "Sisyphus"
BUILTIN_WORKSPACE_PLANNER_ID = f"{BUILTIN_AGENT_NAMESPACE}:workspace-planner"
BUILTIN_WORKSPACE_PLANNER_NAME = "workspace-planner"
BUILTIN_WORKSPACE_PLANNER_DISPLAY_NAME = "Workspace Planner"
BUILTIN_WORKSPACE_VERIFIER_ID = f"{BUILTIN_AGENT_NAMESPACE}:workspace-verifier"
BUILTIN_WORKSPACE_VERIFIER_NAME = "workspace-verifier"
BUILTIN_WORKSPACE_VERIFIER_DISPLAY_NAME = "Workspace Verifier"
BUILTIN_WORKSPACE_ITERATION_REVIEWER_ID = f"{BUILTIN_AGENT_NAMESPACE}:workspace-iteration-reviewer"
BUILTIN_WORKSPACE_ITERATION_REVIEWER_NAME = "workspace-iteration-reviewer"
BUILTIN_WORKSPACE_ITERATION_REVIEWER_DISPLAY_NAME = "Workspace Iteration Reviewer"
BUILTIN_WORKSPACE_SUPERVISOR_ID = f"{BUILTIN_AGENT_NAMESPACE}:workspace-supervisor"
BUILTIN_WORKSPACE_SUPERVISOR_NAME = "workspace-supervisor"
BUILTIN_WORKSPACE_SUPERVISOR_DISPLAY_NAME = "Workspace Supervisor"
BUILTIN_WORKSPACE_WORKTREE_MANAGER_ID = f"{BUILTIN_AGENT_NAMESPACE}:workspace-worktree-manager"
BUILTIN_WORKSPACE_WORKTREE_MANAGER_NAME = "workspace-worktree-manager"
BUILTIN_WORKSPACE_WORKTREE_MANAGER_DISPLAY_NAME = "Workspace Worktree Manager"
DEFAULT_AGENT_TO_AGENT_ALLOWLIST = (
    BUILTIN_SISYPHUS_ID,
    BUILTIN_SISYPHUS_NAME,
)


def _require_preset(preset_id: str) -> AgentPresetDefinition:
    preset = get_builtin_preset(preset_id)
    if preset is None:
        raise RuntimeError(f"Missing declarative builtin agent preset: {preset_id}")
    return preset


# Backwards-compatible prompt exports derived from config/agent-presets/builtins.yaml.
_BUILTIN_ALL_ACCESS_SYSTEM_PROMPT = _require_preset(BUILTIN_ALL_ACCESS_ID).system_prompt
_BUILTIN_SISYPHUS_SYSTEM_PROMPT = _require_preset(BUILTIN_SISYPHUS_ID).system_prompt
_BUILTIN_WORKSPACE_PLANNER_SYSTEM_PROMPT = _require_preset(
    BUILTIN_WORKSPACE_PLANNER_ID
).system_prompt
_BUILTIN_WORKSPACE_VERIFIER_SYSTEM_PROMPT = _require_preset(
    BUILTIN_WORKSPACE_VERIFIER_ID
).system_prompt
_BUILTIN_WORKSPACE_ITERATION_REVIEWER_SYSTEM_PROMPT = _require_preset(
    BUILTIN_WORKSPACE_ITERATION_REVIEWER_ID
).system_prompt
_BUILTIN_WORKSPACE_SUPERVISOR_SYSTEM_PROMPT = _require_preset(
    BUILTIN_WORKSPACE_SUPERVISOR_ID
).system_prompt
_BUILTIN_WORKSPACE_WORKTREE_MANAGER_SYSTEM_PROMPT = _require_preset(
    BUILTIN_WORKSPACE_WORKTREE_MANAGER_ID
).system_prompt

__all__ = [
    "BUILTIN_AGENT_NAMESPACE",
    "BUILTIN_ALL_ACCESS_DISPLAY_NAME",
    "BUILTIN_ALL_ACCESS_ID",
    "BUILTIN_ALL_ACCESS_NAME",
    "BUILTIN_SISYPHUS_DISPLAY_NAME",
    "BUILTIN_SISYPHUS_ID",
    "BUILTIN_SISYPHUS_NAME",
    "BUILTIN_WORKSPACE_ITERATION_REVIEWER_DISPLAY_NAME",
    "BUILTIN_WORKSPACE_ITERATION_REVIEWER_ID",
    "BUILTIN_WORKSPACE_ITERATION_REVIEWER_NAME",
    "BUILTIN_WORKSPACE_PLANNER_DISPLAY_NAME",
    "BUILTIN_WORKSPACE_PLANNER_ID",
    "BUILTIN_WORKSPACE_PLANNER_NAME",
    "BUILTIN_WORKSPACE_SUPERVISOR_DISPLAY_NAME",
    "BUILTIN_WORKSPACE_SUPERVISOR_ID",
    "BUILTIN_WORKSPACE_SUPERVISOR_NAME",
    "BUILTIN_WORKSPACE_VERIFIER_DISPLAY_NAME",
    "BUILTIN_WORKSPACE_VERIFIER_ID",
    "BUILTIN_WORKSPACE_VERIFIER_NAME",
    "BUILTIN_WORKSPACE_WORKTREE_MANAGER_DISPLAY_NAME",
    "BUILTIN_WORKSPACE_WORKTREE_MANAGER_ID",
    "BUILTIN_WORKSPACE_WORKTREE_MANAGER_NAME",
    "DEFAULT_AGENT_TO_AGENT_ALLOWLIST",
    "DEFAULT_GENERAL_AGENT_ID",
    "_BUILTIN_ALL_ACCESS_SYSTEM_PROMPT",
    "_BUILTIN_SISYPHUS_SYSTEM_PROMPT",
    "_BUILTIN_WORKSPACE_ITERATION_REVIEWER_SYSTEM_PROMPT",
    "_BUILTIN_WORKSPACE_PLANNER_SYSTEM_PROMPT",
    "_BUILTIN_WORKSPACE_SUPERVISOR_SYSTEM_PROMPT",
    "_BUILTIN_WORKSPACE_VERIFIER_SYSTEM_PROMPT",
    "_BUILTIN_WORKSPACE_WORKTREE_MANAGER_SYSTEM_PROMPT",
    "_builtin_metadata",
    "build_builtin_agent_from_preset",
    "build_builtin_all_access_agent",
    "build_builtin_sisyphus_agent",
    "build_builtin_workspace_iteration_reviewer_agent",
    "build_builtin_workspace_planner_agent",
    "build_builtin_workspace_supervisor_agent",
    "build_builtin_workspace_verifier_agent",
    "build_builtin_workspace_worktree_manager_agent",
    "get_builtin_agent_by_id",
    "get_builtin_agent_by_name",
    "is_builtin_agent_id",
    "is_builtin_agent_name",
    "is_builtin_workspace_contract_agent_id",
    "list_builtin_agents",
]


def is_builtin_agent_id(agent_id: str | None) -> bool:
    """Return whether an agent id refers to a built-in agent."""
    return bool(agent_id and agent_id.startswith(f"{BUILTIN_AGENT_NAMESPACE}:"))


def is_builtin_agent_name(name: str | None) -> bool:
    """Return whether a name refers to a built-in agent."""
    normalized = (name or "").strip().lower()
    return normalized in {preset.name for preset in load_builtin_presets()}


def is_builtin_workspace_contract_agent_id(agent_id: str | None) -> bool:
    """Return whether a built-in workspace agent terminates via a contract tool."""
    return agent_id in {
        BUILTIN_WORKSPACE_PLANNER_ID,
        BUILTIN_WORKSPACE_VERIFIER_ID,
        BUILTIN_WORKSPACE_ITERATION_REVIEWER_ID,
        BUILTIN_WORKSPACE_SUPERVISOR_ID,
        BUILTIN_WORKSPACE_WORKTREE_MANAGER_ID,
    }


def build_builtin_agent_from_preset(
    preset_id: str,
    tenant_id: str,
    *,
    project_id: str | None = None,
    override_layers: Sequence[Mapping[str, Mapping[str, Any]]] = (),
) -> Agent:
    """Build a built-in ``Agent`` from its declarative YAML preset + optional overrides."""
    preset = get_builtin_preset(preset_id, override_layers=override_layers)
    if preset is None:
        raise ValueError(f"Unknown built-in agent preset: {preset_id}")
    return preset.to_agent(tenant_id=tenant_id, project_id=project_id)


def build_builtin_all_access_agent(
    tenant_id: str,
    *,
    project_id: str | None = None,
) -> Agent:
    """Create the built-in all-access agent for normal conversations."""
    return build_builtin_agent_from_preset(
        BUILTIN_ALL_ACCESS_ID, tenant_id=tenant_id, project_id=project_id
    )


def build_builtin_sisyphus_agent(
    tenant_id: str,
    *,
    project_id: str | None = None,
) -> Agent:
    """Create the built-in Sisyphus agent for a tenant/project context."""
    return build_builtin_agent_from_preset(
        BUILTIN_SISYPHUS_ID, tenant_id=tenant_id, project_id=project_id
    )


def build_builtin_workspace_planner_agent(
    tenant_id: str,
    *,
    project_id: str | None = None,
) -> Agent:
    """Create the built-in workspace planner agent for planning-stage kickoff."""
    return build_builtin_agent_from_preset(
        BUILTIN_WORKSPACE_PLANNER_ID, tenant_id=tenant_id, project_id=project_id
    )


def build_builtin_workspace_verifier_agent(
    tenant_id: str,
    *,
    project_id: str | None = None,
) -> Agent:
    """Create the built-in workspace verifier agent for node verification."""
    return build_builtin_agent_from_preset(
        BUILTIN_WORKSPACE_VERIFIER_ID, tenant_id=tenant_id, project_id=project_id
    )


def build_builtin_workspace_iteration_reviewer_agent(
    tenant_id: str,
    *,
    project_id: str | None = None,
) -> Agent:
    """Create the built-in workspace iteration reviewer agent."""
    return build_builtin_agent_from_preset(
        BUILTIN_WORKSPACE_ITERATION_REVIEWER_ID, tenant_id=tenant_id, project_id=project_id
    )


def build_builtin_workspace_supervisor_agent(
    tenant_id: str,
    *,
    project_id: str | None = None,
) -> Agent:
    """Create the built-in workspace supervisor decision agent."""
    return build_builtin_agent_from_preset(
        BUILTIN_WORKSPACE_SUPERVISOR_ID, tenant_id=tenant_id, project_id=project_id
    )


def build_builtin_workspace_worktree_manager_agent(
    tenant_id: str,
    *,
    project_id: str | None = None,
) -> Agent:
    """Create the built-in workspace worktree preparation agent."""
    return build_builtin_agent_from_preset(
        BUILTIN_WORKSPACE_WORKTREE_MANAGER_ID, tenant_id=tenant_id, project_id=project_id
    )


def get_builtin_agent_by_id(
    agent_id: str,
    tenant_id: str,
    *,
    project_id: str | None = None,
    override_layers: Sequence[Mapping[str, Mapping[str, Any]]] = (),
) -> Agent | None:
    """Resolve a built-in agent by exact id."""
    preset = get_builtin_preset(agent_id, override_layers=override_layers)
    if preset is None:
        return None
    return preset.to_agent(tenant_id=tenant_id, project_id=project_id)


def get_builtin_agent_by_name(
    name: str,
    tenant_id: str,
    *,
    project_id: str | None = None,
    override_layers: Sequence[Mapping[str, Mapping[str, Any]]] = (),
) -> Agent | None:
    """Resolve a built-in agent by exact name."""
    normalized = (name or "").strip().lower()
    for preset in load_builtin_presets(override_layers=override_layers):
        if preset.name == normalized:
            return preset.to_agent(tenant_id=tenant_id, project_id=project_id)
    return None


def list_builtin_agents(
    tenant_id: str,
    *,
    project_id: str | None = None,
    override_layers: Sequence[Mapping[str, Mapping[str, Any]]] = (),
) -> list[Agent]:
    """Return the built-in agents available to a tenant."""
    return [
        preset.to_agent(tenant_id=tenant_id, project_id=project_id)
        for preset in load_builtin_presets(override_layers=override_layers)
    ]
