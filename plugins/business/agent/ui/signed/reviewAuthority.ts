import type {
  ActivityReadState,
  ProjectMyWorkResponse,
  UpdateActivityReadStateRequest,
} from '@memstack/agent-page-adapter';
import type {
  ChangeSnapshot,
  GetChangesOptions,
} from '@memstack/agent-page-adapter';
import type { ChangeScope, RunSummary } from '@memstack/agent-page-adapter';
import type { RichPageCallOptions } from '../../../../../sdk/memstack-plugin-sdk/src/pageRuntime';
import {
  invokeAgentRpc,
  type AgentRpcCommandId,
  type AgentRpcCommandInputMap,
} from './generatedAgentRpc';

export type {
  ActivityReadState,
  ChangeScope,
  ChangeSnapshot,
  GetChangesOptions,
  ProjectMyWorkResponse,
  RunSummary,
  UpdateActivityReadStateRequest,
};

export function invoke<T, K extends AgentRpcCommandId = AgentRpcCommandId>(
  command: K,
  payload: AgentRpcCommandInputMap[K],
  options?: RichPageCallOptions
) {
  return invokeAgentRpc<K, T>(command, payload, options);
}

// The signed document is bound to one project. Its caller cannot supply a different project.
export const projectWorkService = {
  list(_project: string, options?: RichPageCallOptions) {
    return invoke<ProjectMyWorkResponse & { principal_id: string }>(
      'activity-list',
      { view: 'items' },
      options
    );
  },
  getReadState(_project: string, options?: RichPageCallOptions) {
    return invoke<ActivityReadState & { principal_id: string }>(
      'activity-list',
      { view: 'receipts' },
      options
    );
  },
  updateReadState(
    _project: string,
    request: UpdateActivityReadStateRequest,
    options?: RichPageCallOptions
  ) {
    return invoke<ActivityReadState>('activity-mark', { ...request }, options);
  },
};
export const runReviewService = {
  getSummary(runId: string) {
    return invoke<RunSummary>('review-details', { run_id: runId, view: 'summary' });
  },
  getChanges(runId: string, options: GetChangesOptions) {
    return invoke<ChangeSnapshot>('review-details', { run_id: runId, view: 'changes', ...options });
  },
};
