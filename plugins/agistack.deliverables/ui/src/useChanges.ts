import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { feedbackCopy, reviewScope, useReviewNotice, type Failure } from './feedback';
import { usePluginScope, type PluginUiSdk, type RightbarTabProps } from '@agistack/plugin-ui-sdk';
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

const sessionScope = (id: string | null) => id ? '?session_id=' + encodeURIComponent(id) : '';

async function inspectChanges(sdk: PluginUiSdk, signal: AbortSignal, sessionId: string | null) {
  const read = () => sdk.routes.fetch<WorkspaceChangeDto[]>('/changes' + sessionScope(sessionId), { signal });
  try {
    return await read();
  } catch (error) {
    // Activation and folder switches temporarily lock the review snapshot.
    // Only retry this read. Reverts must keep their original reviewed identity.
    if (!error || typeof error !== 'object' || !('status' in error) || error.status !== 409) throw error;
    await new Promise(resolve => setTimeout(resolve, 100));
    if (signal.aborted) throw error;
    return read();
  }
}

export function useChanges(sdk: PluginUiSdk, revision?: number, tab?:RightbarTabProps) {
  const snapshot = usePluginScope(sdk);
  const { workspaceRevision, workspaceGeneration, sessionId, folderCount } = snapshot;
  const scope = reviewScope(snapshot);
  const copy = feedbackCopy(snapshot.locale);
  const autoInspect = workspaceRevision !== undefined || folderCount > 0;
  const { id, items, failed, report, refreshDeliverables } = useDeliverables();
  const [changes, setChanges] = useState<WorkspaceChangeDto[]>([]);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [inspection, setInspection] = useState<'loading' | 'ready' | 'unavailable' | 'failed'>('loading');
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const current = useRef<AbortController | null>(null);
  const [issue, setIssue] = useState<{owner:PluginUiSdk;scope:string;kind:Failure}>();
  const validIssue = issue?.owner === sdk && issue.scope === scope ? issue.kind : undefined;
  const failure = validIssue ?? (id === sessionId && failed ? 'artifacts' : undefined);
  const writing = useRef<symbol | undefined>(undefined);
  const mounted = useRef(false);
  useReviewNotice(sdk, tab && failure, tab);
  useLayoutEffect(() => {
    if (tab || inspection === 'loading') return;
    report(failure ? {owner:sdk, scope, failure} : undefined);
  }, [report, sdk, scope, !!tab, failure, inspection]);
  useLayoutEffect(() => {
    mounted.current = true;
    setIssue(undefined);
    setBusyKey(null);
    writing.current = undefined;
    return () => { mounted.current = false; };
  },[sdk, scope]);
  const load = useCallback(async () => {
    current.current?.abort();
    const request = new AbortController();
    current.current = request;
    setInspection('loading');
    if (sessionId) void refreshDeliverables(sessionId);
    try {
      const next = await inspectChanges(sdk, request.signal, sessionId);
      if (request.signal.aborted) return;
      setIssue(undefined);
      setChanges(next);
      setInspection('ready');
      setSelectedKey(prev => prev && next.some(c => changeKey(c) === prev) ? prev :
        next[0] ? changeKey(next[0]) : null);
    } catch {
      if (request.signal.aborted) return;
      setChanges([]);
      setIssue(old => old?.scope === scope && old.kind === 'revert' ? old : {owner:sdk,scope,kind:'changes'});
      setInspection('failed');
    }
  }, [sessionId, refreshDeliverables, sdk, scope]);

  useEffect(() => {
    setChanges([]);
    if (autoInspect) {
      void load();
    } else {
      // Session artifacts do not require a workspace. A manual refresh can still
      // probe a replacement provider with no file browser or scope metadata.
      setInspection('unavailable');
      if (sessionId) void refreshDeliverables(sessionId);
    }
    return () => current.current?.abort();
  }, [load, workspaceRevision, workspaceGeneration, revision, autoInspect, sessionId, refreshDeliverables]);

  async function revert(file: WorkspaceChangeDto) {
    const { path, folder_root, revision, file_version } = file;
    const active = sdk.scope.getSnapshot();
    if (workspaceGeneration !== active.workspaceGeneration || workspaceRevision !== active.workspaceRevision ||
        sessionId !== active.sessionId ||
        (revision !== undefined && workspaceRevision !== undefined && revision !== workspaceRevision)) {
      if (scope === reviewScope(active)) {
        setChanges([]);
        setInspection('failed');
        setIssue({ owner:sdk, scope, kind:'changes' });
      }
      throw new Error('Workspace changed, refresh the diff');
    }
    if (writing.current || validIssue === 'revert') throw new Error(copy.revert);
    const operation = Symbol();
    writing.current = operation;
    current.current?.abort();
    setBusyKey(changeKey(file));
    try {
      const result = await sdk.routes.fetch<{ path: string; reverted: boolean }>('/revert' + sessionScope(sessionId), {
        method: 'POST',
        body: JSON.stringify({ path, folder_root, revision, file_version } satisfies RevertFileRequest),
      });
      if (mounted.current && writing.current === operation && reviewScope(sdk.scope.getSnapshot()) === scope) await load();
      return result;
    } catch (error) {
      if (writing.current === operation && reviewScope(sdk.scope.getSnapshot()) === scope) {
        setIssue({owner:sdk,scope,kind:'revert'});
        if (!tab) report({owner:sdk,scope,failure:'revert'});
      }
      throw error;
    } finally {
      if (writing.current === operation && reviewScope(sdk.scope.getSnapshot()) === scope) {
        writing.current = undefined;
        setBusyKey(null);
      }
    }
  }

  // The interactive views render the failure set by revert. Keep the
  // original rejecting promise available to SDK callers.
  const requestRevert = (file:WorkspaceChangeDto) => revert(file).catch(() => undefined);

  return {
    requestRevert, failure, copy, changes, selectedKey, setSelectedKey, busyKey, load, inspection, revert,
    deliverables: id === sessionId ? items : [], isMultiFolder: folderCount > 1,
  };
}
