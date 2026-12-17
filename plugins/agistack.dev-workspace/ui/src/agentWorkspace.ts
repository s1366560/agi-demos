import { lazy, useMemo } from 'react';
import type { WorkspaceFileEntryDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFileEntryDto';
import { useWorkspaceRuntime } from './WorkspaceProvider';
import { defaultSessionWorkspaceRoot } from './workspaceUtils';
import { useWorkspaceStore } from './activeWorkspace';
import { draftWorkspace, restoreWorkspace, prepareWorkspace, previewSelection, type WorkspaceDraft } from './environment';

const WorkspaceSelector = lazy(() => import('./WorkspaceSelector'));

/** The port is stable across registry changes. All operations read the live provider. */
export function useAgentWorkspace() {
  const runtime = useWorkspaceRuntime();
  const current = useWorkspaceStore(s => s.workspaceInfo);
  const workspace = useMemo(() => runtime ? ({
    WorkspaceSelector,
    ensureRoot: async () => defaultSessionWorkspaceRoot(await runtime.ensure()),
    draft: (root?: string) => draftWorkspace(runtime.store.getState().workspaceInfo, root),
    restoreDraft: (draft:WorkspaceDraft) => restoreWorkspace(runtime.store.getState().workspaceInfo,draft),
    prepare: (draft: WorkspaceDraft) => prepareWorkspace(runtime.sdk,runtime.store.getState().workspaceInfo,draft),
    files: (params: URLSearchParams, draft?: WorkspaceDraft | null) => {
      if (!params.has('session_id') && draft) {
        const selection = previewSelection(draft);
        if (!selection.folders.length) return Promise.resolve([]);
        params.set('selection',JSON.stringify(selection));
      }
      return runtime.sdk.routes.fetch<WorkspaceFileEntryDto[]>('/files?' + params);
    },
    reload: runtime.reload,
  }) : undefined, [runtime]);
  return {
    workspace,
    defaultWorkspaceRoot: runtime ? defaultSessionWorkspaceRoot(current) : null,
    workspaceRevision: runtime ? current?.revision : undefined,
  };
}
