# Generated from shared/schemas/plugins/contributions.schema.json.
# Schema SHA-256: 3d7a848ed0b17e538a282c8b777fba0beda8ac220e52446a1f199c87578952dc
# Do not edit by hand; run scripts/generate_contribution_manifest.py.

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Mapping
    from typing import Any, Literal


class ScopeKind(StrEnum):
    ROOT = "root"
    TENANT = "tenant"
    PROJECT = "project"
    SESSION = "session"
    SHARED = "shared"


class EventMode(StrEnum):
    EMIT = "emit"
    SERIAL = "serial"
    BAIL = "bail"
    WATERFALL = "waterfall"


class CommandKind(StrEnum):
    TOOL = "tool"
    GUEST = "guest"


class CommandScope(StrEnum):
    PROJECT = "project"
    TENANT = "tenant"
    SHARED = "shared"


class ToolAbi(StrEnum):
    INVOKE = "invoke"
    SCORE = "score"
    MCP_STDIO = "mcp.stdio"


class UiSlotKind(StrEnum):
    NAV_ITEM = "nav_item"
    SETTINGS_PAGE = "settings_page"
    CONVERSATION_RENDERER = "conversation_renderer"
    CONVERSATION_SURFACE = "conversation_surface"
    TOOL_RESULT_RENDERER = "tool_result_renderer"
    SESSION_WORKSPACE_SURFACE = "session_workspace_surface"
    WORKSPACE_COLLABORATION_SURFACE = "workspace_collaboration_surface"
    NEW_THREAD_COMPOSER_SURFACE = "new_thread_composer_surface"
    MY_WORK_QUEUE_SURFACE = "my_work_queue_surface"
    ACTIVITY_INBOX_SURFACE = "activity_inbox_surface"
    AUTHENTICATED_SHELL_SURFACE = "authenticated_shell_surface"
    KEYBOARD_SHORTCUTS_SURFACE = "keyboard_shortcuts_surface"
    STATUS_BAR_SURFACE = "status_bar_surface"
    TITLEBAR_SURFACE = "titlebar_surface"
    SIDEBAR_SURFACE = "sidebar_surface"
    RIGHT_SIDEBAR_SURFACE = "right_sidebar_surface"
    NEW_TASK_FLOW_SURFACE = "new_task_flow_surface"
    COMMAND_PALETTE_SURFACE = "command_palette_surface"
    WORKSPACE_CREATE_SURFACE = "workspace_create_surface"
    WORKSPACE_SETTINGS_SURFACE = "workspace_settings_surface"
    WORKBENCH_TAB_BAR_SURFACE = "workbench_tab_bar_surface"
    SETTINGS_WINDOW_SURFACE = "settings_window_surface"
    SESSION_CANVAS_SURFACE = "session_canvas_surface"
    WORKBENCH_SURFACE = "workbench_surface"
    WORK_PANEL = "work_panel"


@dataclass(frozen=True, kw_only=True)
class Scope:
    kind: ScopeKind
    tenant_id: str | None = None
    project_id: str | None = None
    session_id: str | None = None


@dataclass(frozen=True, kw_only=True)
class EventContract:
    event: str
    mode: EventMode
    payload_schema: Mapping[str, Any]
    result_schema: Mapping[str, Any]


@dataclass(frozen=True, kw_only=True)
class Events:
    emits: tuple[EventContract, ...]
    handles: tuple[EventContract, ...]


@dataclass(frozen=True, kw_only=True)
class Tool:
    name: str
    abi: ToolAbi
    description: str | None = None
    permissions: tuple[str, ...]
    input_schema: Mapping[str, Any]
    output_schema: Mapping[str, Any]
    service_aliases: tuple[str, ...] | None = None


@dataclass(frozen=True, kw_only=True)
class Command:
    id: str
    kind: CommandKind
    scope: CommandScope
    tool: str
    accepts_input: bool | None = None
    subscribes: tuple[str, ...] | None = None
    permissions: tuple[str, ...]
    host_capabilities: tuple[str, ...]
    payload: Mapping[str, Any]
    input_schema: Mapping[str, Any]
    output_schema: Mapping[str, Any]


@dataclass(frozen=True, kw_only=True)
class Skill:
    id: str
    instructions: str
    permissions: tuple[str, ...]


@dataclass(frozen=True, kw_only=True)
class SubAgent:
    id: str
    name: str
    description: str
    instructions: str
    tools: tuple[str, ...]
    permissions: tuple[str, ...]


@dataclass(frozen=True, kw_only=True)
class UiContribution:
    slot: str
    path: str
    digest: str
    targets: tuple[str, ...]
    permissions: tuple[str, ...]


@dataclass(frozen=True, kw_only=True)
class Storage:
    schema_version: int
    permissions: tuple[str, ...]


@dataclass(frozen=True, kw_only=True)
class ContributionManifest:
    schema: Literal["memstack.plugin.contributions/2"]
    generation: int
    scope: Scope
    events: Events
    config_schema: Mapping[str, Any]
    tools: tuple[Tool, ...] | None = None
    skills: tuple[Skill, ...] | None = None
    subagents: tuple[SubAgent, ...] | None = None
    commands: tuple[Command, ...] | None = None
    ui: tuple[UiContribution, ...] | None = None
    storage: Storage | None = None
    pages: tuple[Mapping[str, Any], ...] | None = None
