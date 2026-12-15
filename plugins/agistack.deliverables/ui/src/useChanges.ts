import { useCallback, useEffect, useRef, useState } from 'react';
import { usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspaceChangeDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceChangeDto';
import type { RevertFileRequest } from '@agistack/dev-workspace-contracts/generated/RevertFileRequest';
import { useDeliverables } from './provider';

export const changeKey = (file: WorkspaceChangeDto) => JSON.stringify([file.folder_root, file.path]);
export function diffLineClass(line: string): string {
  if (line.startsWith('+++') || line.startsWith('---')) return 'diff-line meta';
  if (line.startsWith('+')) return 'diff-line add';
  if (line.startsWith('-')) return 'diff-line del';
  if (line.startsWith('@@')) return 'diff-line hunk';
  return 'diff-line ctx';
}

export function useChanges(sdk: PluginUiSdk, revision?: number) {
  const { workspaceRevision, workspaceGeneration, sessionId, folderCount } = usePluginScope(sdk);
  const { id, items, refreshDeliverables } = useDeliverables();
  const [changes, setChanges] = useState<WorkspaceChangeDto[]>([]);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const current = useRef<AbortController | null>(null);
  const load = useCallback(async () => {
    current.current?.abort();
    const request = new AbortController();
    current.current = request;
    setError(null);
    if (sessionId) void refreshDeliverables(sessionId);
    try {
      const next = await sdk.routes.fetch<WorkspaceChangeDto[]>('/changes', { signal: request.signal });
      if (request.signal.aborted) return;
      setChanges(next);
      setSelectedKey(prev => prev && next.some(c => changeKey(c) === prev) ? prev :
        next[0] ? changeKey(next[0]) : null);
    } catch (err) {
      if (request.signal.aborted) return;
      setChanges([]);
      setError(`Failed to inspect workspace changes: ${String(err)}`);
    }
  }, [sessionId, refreshDeliverables, sdk]);

  useEffect(() => {
    setChanges([]);
    void load();
    return () => current.current?.abort();
  }, [load, workspaceRevision, workspaceGeneration, revision]);

  async function revert(file: WorkspaceChangeDto) {
    const { path, folder_root, revision, file_version } = file;
    const active = sdk.scope.getSnapshot();
    if (workspaceGeneration !== active.workspaceGeneration || workspaceRevision !== active.workspaceRevision ||
        sessionId !== active.sessionId ||
        (revision !== undefined && workspaceRevision !== undefined && revision !== workspaceRevision)) {
      throw new Error('Workspace changed, refresh the diff');
    }
    setBusyKey(changeKey(file));
    try {
      const result = await sdk.routes.fetch<{ path: string; reverted: boolean }>('/revert', {
        method: 'POST',
        body: JSON.stringify({ path, folder_root, revision, file_version } satisfies RevertFileRequest),
      });
      if (sessionId === sdk.scope.getSnapshot().sessionId && !current.current?.signal.aborted) await load();
      return result;
    } finally {
      setBusyKey(null);
    }
  }

  return {
    changes, selectedKey, setSelectedKey, busyKey, load, error, revert,
    deliverables: id === sessionId ? items : [], isMultiFolder: folderCount > 1,
  };
}
