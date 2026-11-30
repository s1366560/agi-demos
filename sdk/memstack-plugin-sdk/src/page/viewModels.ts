/** View records a signed page reads. The host services that used to own these stay on the other side of `invoke`. */

export interface SystemInfoResponse {
  edition: string;
  features: Array<Record<string, unknown>>;
  agent_runtime: { mode: string };
  memory_runtime: {
    mode: string;
    tool_provider_mode: string;
    failure_persistence_enabled: boolean;
  };
}

export interface ProjectStats {
  memory_count: number;
  conversation_count: number;
  node_count: number;
  member_count: number;
  active_nodes: number;
  storage_used: number;
  storage_limit: number;
}

export interface TrendingEntity {
  name: string;
  entity_type: string;
  mention_count: number;
  summary?: string | undefined;
}

export interface RecentSkill {
  name: string;
  last_used: string;
  usage_count: number;
}

export type ProjectWorkGroup = 'needs_input' | 'needs_approval' | 'running' | 'ready_review';
export type ProjectWorkStatus =
  | 'running'
  | 'ready_review'
  | 'failed'
  | 'needs_input'
  | 'needs_approval'
  | 'completed';

export interface RunSummary {
  run_id: string;
  tenant_id: string;
  project_id: string;
  conversation_id: string;
  status: string;
  revision: number;
  summary_state: 'recorded' | 'partial';
  reason_code?: string | null;
  started_at?: string | null;
  completed_at?: string | null;
  duration_ms?: number | null;
  input_tokens?: number | null;
  output_tokens?: number | null;
  cost_usd?: number | null;
  model_breakdown: Array<Record<string, unknown>>;
  completion_summary?: string | null;
  artifact_count?: number | null;
  checks_passed?: number | null;
  checks_failed?: number | null;
  files_changed?: number | null;
  lines_added?: number | null;
  lines_deleted?: number | null;
  evidence_references: Array<Record<string, unknown>>;
}

export interface ProjectWorkItem {
  id: string;
  authority_kind: 'desktop_run' | 'agent_run' | 'workspace_attempt' | 'hitl_request';
  group: ProjectWorkGroup;
  status: ProjectWorkStatus;
  title: string;
  conversation_id?: string | null;
  run_id?: string | null;
  updated_at?: string | null;
}

export interface ProjectMyWorkResponse {
  items: ProjectWorkItem[];
}

export interface ActivityReadReceipt {
  item_id: string;
  read_at: string;
}

export interface ActivityReadState {
  receipts: ActivityReadReceipt[];
}

export interface UpdateActivityReadStateRequest {
  item_ids: string[];
}

export type ChangeScope = 'turn' | 'run' | 'session';
export type ChangeSnapshotStatus = 'ready' | 'unattributed' | 'unavailable' | 'failed';

export interface ChangeLine {
  kind: 'context' | 'addition' | 'deletion';
  old_line?: number | null;
  new_line?: number | null;
  text: string;
}

export interface ChangeHunk {
  id?: string | null;
  header: string;
  old_start: number;
  new_start: number;
  turn_id?: string | null;
  lines: ChangeLine[];
}

export interface ChangeFile {
  path: string;
  old_path?: string | null;
  status: string;
  additions: number;
  deletions: number;
  binary: boolean;
  untracked: boolean;
  patch_digest: string;
  turn_ids?: string[];
  hunks: ChangeHunk[];
}

export interface ChangeSnapshot {
  id: string;
  run_id: string;
  conversation_id: string;
  run_revision: number;
  scope: ChangeScope;
  turn_id?: string | null;
  status: ChangeSnapshotStatus;
  reason?: string | null;
  base_revision?: string | null;
  head_revision?: string | null;
  additions: number;
  deletions: number;
  files_changed: number;
  truncated: boolean;
  captured_at: string;
  files: ChangeFile[];
}

export interface GetChangesOptions {
  scope: ChangeScope;
  expected_revision: number;
  turn_id?: string;
}

export interface TemplateVariable {
  name: string;
  description: string;
  default_value: string;
  required: boolean;
}

export interface PromptTemplateData {
  id: string;
  tenant_id: string;
  project_id?: string | undefined;
  created_by: string;
  title: string;
  content: string;
  category: string;
  variables: TemplateVariable[];
  is_system: boolean;
  usage_count: number;
  created_at: string;
  updated_at: string;
}

export interface TaskSseEvent {
  event: string;
  data: string;
}

export interface TaskStreamHandlers {
  onOpen?: (() => void) | undefined;
  onProgress?: ((event: TaskSseEvent) => void) | undefined;
  onCompleted?: ((event: TaskSseEvent) => void) | undefined;
  onFailed?: ((event: TaskSseEvent) => void) | undefined;
  onError?: ((error: Error) => void) | undefined;
}

export type RunInputDelivery = 'steer_now' | 'queue_next';
export type RunInputAllowedAction = RunInputDelivery | 'promote' | 'kill_run';

export interface ActiveAgentRun {
  conversation_id: string;
  run_id: string;
  turn_id: string;
  run_revision: number;
  status: 'queued' | 'running' | 'completed' | 'failed' | 'cancelled';
  allowed_actions: RunInputAllowedAction[];
  authority_revision: number;
  execution_target?: 'local' | 'cloud';
  execution_machine_id?: string | null;
  execution_environment_id?: string | null;
  local_root_label?: string | null;
}

export interface ActiveModelCapabilities {
  model: { id?: string; provider?: string } | null;
  supportsAttachment: boolean;
  supportsTemperature: boolean;
  supportsTopP: boolean;
  supportsFrequencyPenalty: boolean;
  supportsPresencePenalty: boolean;
  supportsSeed: boolean;
  supportsStop: boolean;
  supportsResponseFormat: boolean;
  temperatureRange: [number, number];
  topPRange: [number, number];
  maxOutputTokens: number;
}

export interface SessionStageLabels {
  understand: string;
  implement: string;
  verify: string;
  review: string;
}

export type SessionStage = 'unavailable' | 'understand' | 'implement' | 'verify' | 'review';

export interface SessionDetailViewModel {
  status: string;
  stage: SessionStage;
  environmentLabel: string | null;
  elapsedLabel: string | null;
  executionMode: string;
  permissionLabel: string | null;
  observedToolActivityCount: number | null;
  observedFailedToolActivityCount: number | null;
  error: string | null;
}
