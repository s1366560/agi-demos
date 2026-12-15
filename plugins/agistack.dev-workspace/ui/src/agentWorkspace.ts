import { useMemo } from 'react';
import type { WorkspaceFileEntryDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFileEntryDto';
import { useWorkspaceRuntime } from './WorkspaceProvider';
import { defaultSessionWorkspaceRoot } from './workspaceUtils';
import { useWorkspaceStore } from './activeWorkspace';

/** Expose only file suggestions, reload and the selected session root. */
export function useAgentWorkspace() {
  const runtime = useWorkspaceRuntime();
  const current = useWorkspaceStore(s => s.workspaceInfo);
  const workspace = useMemo(() => runtime ? ({
    ensureRoot: async () => defaultSessionWorkspaceRoot(await runtime.ensure()),
    files: (params: URLSearchParams) => runtime.sdk.routes.fetch<WorkspaceFileEntryDto[]>(`/files?${params}`),
    reload: runtime.reload,
  }) : undefined, [runtime]);
  return {
    workspace,
    defaultWorkspaceRoot: runtime ? defaultSessionWorkspaceRoot(current) : null,
    workspaceRevision: runtime ? current?.revision : undefined,
  };
}
