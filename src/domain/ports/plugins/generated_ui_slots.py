# Generated from shared/schemas/plugins/contributions.schema.json.
# Schema SHA-256: 3d7a848ed0b17e538a282c8b777fba0beda8ac220e52446a1f199c87578952dc
# Do not edit by hand; run scripts/generate_contribution_manifest.py.

from __future__ import annotations

from enum import StrEnum


class UiSlotKind(StrEnum):
    """Slot kinds that have a host mount."""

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
