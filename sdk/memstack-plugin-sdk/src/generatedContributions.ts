// Generated from shared/schemas/plugins/contributions.schema.json.
// Schema SHA-256: 3d7a848ed0b17e538a282c8b777fba0beda8ac220e52446a1f199c87578952dc
// Do not edit by hand; run scripts/generate_contribution_manifest.py.

export type ScopeKind =
  | "root"
  | "tenant"
  | "project"
  | "session"
  | "shared";

export type EventMode =
  | "emit"
  | "serial"
  | "bail"
  | "waterfall";

export type CommandKind =
  | "tool"
  | "guest";

export type CommandScope =
  | "project"
  | "tenant"
  | "shared";

export type ToolAbi =
  | "invoke"
  | "score"
  | "mcp.stdio";

export type UiSlotKind =
  | "nav_item"
  | "settings_page"
  | "conversation_renderer"
  | "conversation_surface"
  | "tool_result_renderer"
  | "session_workspace_surface"
  | "workspace_collaboration_surface"
  | "new_thread_composer_surface"
  | "my_work_queue_surface"
  | "activity_inbox_surface"
  | "authenticated_shell_surface"
  | "keyboard_shortcuts_surface"
  | "status_bar_surface"
  | "titlebar_surface"
  | "sidebar_surface"
  | "right_sidebar_surface"
  | "new_task_flow_surface"
  | "command_palette_surface"
  | "workspace_create_surface"
  | "workspace_settings_surface"
  | "workbench_tab_bar_surface"
  | "settings_window_surface"
  | "session_canvas_surface"
  | "workbench_surface"
  | "work_panel";

export interface Scope {
  readonly kind: ScopeKind;
  readonly tenant_id?: string;
  readonly project_id?: string;
  readonly session_id?: string;
}

export interface EventContract {
  readonly event: string;
  readonly mode: EventMode;
  readonly payload_schema: Readonly<Record<string, unknown>>;
  readonly result_schema: Readonly<Record<string, unknown>>;
}

export interface Events {
  readonly emits: readonly EventContract[];
  readonly handles: readonly EventContract[];
}

export interface Tool {
  readonly name: string;
  readonly abi: ToolAbi;
  readonly description?: string;
  readonly permissions: readonly string[];
  readonly input_schema: Readonly<Record<string, unknown>>;
  readonly output_schema: Readonly<Record<string, unknown>>;
  readonly service_aliases?: readonly string[];
}

export interface Command {
  readonly id: string;
  readonly kind: CommandKind;
  readonly scope: CommandScope;
  readonly tool: string;
  readonly accepts_input?: boolean;
  readonly subscribes?: readonly string[];
  readonly permissions: readonly string[];
  readonly host_capabilities: readonly string[];
  readonly payload: Readonly<Record<string, unknown>>;
  readonly input_schema: Readonly<Record<string, unknown>>;
  readonly output_schema: Readonly<Record<string, unknown>>;
}

export interface Skill {
  readonly id: string;
  readonly instructions: string;
  readonly permissions: readonly string[];
}

export interface SubAgent {
  readonly id: string;
  readonly name: string;
  readonly description: string;
  readonly instructions: string;
  readonly tools: readonly string[];
  readonly permissions: readonly string[];
}

export interface UiContribution {
  readonly slot: string;
  readonly path: string;
  readonly digest: string;
  readonly targets: readonly string[];
  readonly permissions: readonly string[];
}

export interface Storage {
  readonly schema_version: number;
  readonly permissions: readonly string[];
}

export interface ContributionManifest {
  readonly schema: "memstack.plugin.contributions/2";
  readonly generation: number;
  readonly scope: Scope;
  readonly events: Events;
  readonly config_schema: Readonly<Record<string, unknown>>;
  readonly tools?: readonly Tool[];
  readonly skills?: readonly Skill[];
  readonly subagents?: readonly SubAgent[];
  readonly commands?: readonly Command[];
  readonly ui?: readonly UiContribution[];
  readonly storage?: Storage;
  readonly pages?: readonly Readonly<Record<string, unknown>>[];
}
