import { useCallback, useEffect, useRef, useState } from 'react';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { SessionWorkspaceBindingDto } from '@agistack/plugin-contracts/generated/SessionWorkspaceBindingDto';
import type { AgentRuntimeClient } from './agentRuntimeClient';
import type { AgentPorts, DraftMode, WorkspaceDraft } from './ports';
import { useRecoveryStore } from './recovery';
import { getSessionStoreResetEpoch } from './sessionStore';

export interface LocalSession {
  id: string;
  selection: WorkspaceDraft | null;
  preset: string | null;
  mode: DraftMode;
  prepared?: SessionWorkspaceBindingDto;
  followDefault?: boolean;
}

type Edit = Partial<Pick<LocalSession,'selection'|'preset'|'mode'>>;
export type UploadStaged = (sessionId:string, ids:string[]) => Promise<string[]>;

function readDraft(value: string): LocalSession | null {
  try {
    const d: LocalSession = JSON.parse(value);
    if (!/^sess-[a-f0-9-]{36}$/.test(d.id) || !['plan','execute'].includes(d.mode) ||
        (d.preset !== null && typeof d.preset !== 'string')) return null;
    for (const env of [d.selection,d.prepared]) {
      if (!env) continue;
      if (!env.workspace_id || !Number.isSafeInteger(env.revision) || !env.folders.length ||
          !env.folders.every(f => typeof f.path === 'string' && typeof f.source_root === 'string')) return null;
    }
    return d;
  } catch { return null; }
}

function verifySession(row: SessionSummaryDto, expected: SessionWorkspaceBindingDto) {
  const actual = row.workspace_binding;
  if (actual?.workspace_id !== expected.workspace_id || actual.folders.length !== expected.folders.length ||
      actual.folders.some((f,i) => {
        const target = expected.folders[i];
        return f.path !== target.path || f.source_root !== target.source_root || f.branch !== target.branch ||
          (!f.branch && f.head !== target.head);
      })) throw new Error('Session workspace mismatch');
  return row;
}

export function useWorkspaceDraft(workspace: AgentPorts['workspace'], revision?: number) {
  // Reserved namespace outside the grammar for server session IDs.
  const store = useRecoveryStore('draft/workspace');
  const current = useRef<LocalSession | null>(null);
  const [session, setSession] = useState<LocalSession | null>(null);
  const sending = useRef(new Set<string>());
  const save = useCallback((next: LocalSession | null) => {
    current.current = next;
    setSession(next);
    return store.saveDraft(next ? JSON.stringify(next) : '');
  }, [store]);

  const start = useCallback((root?: string, selection?: WorkspaceDraft) => {
    void save({id:'sess-' + crypto.randomUUID(), selection:selection ?? workspace?.draft?.(root) ?? null,
      preset:null, mode:'execute', followDefault:!root && !selection});
  },[save,workspace]);

  const edit = useCallback((patch:Edit) => {
    const d = current.current;
    if (!d || d !== session || sending.current.has(d.id)) return;
    void save({...d, ...patch, ...(patch.selection && { followDefault:false, prepared:undefined })});
  },[save,session]);

  useEffect(() => {
    const d = current.current;
    if (!d || !workspace?.draft || !d.followDefault || d.prepared || sending.current.has(d.id)) return;
    const selection = workspace.draft();
    if (selection && d.selection?.revision !== selection.revision) void save({...d,selection});
  },[workspace,revision,save]);

  const restore = useCallback(async (cancelled:()=>boolean) => {
    const saved = readDraft((await store.load()).draft);
    if (cancelled()) return null;
    if (current.current) return current.current;
    if (!saved) return null;
    if (saved.selection && workspace?.restoreDraft) saved.selection = workspace.restoreDraft(saved.selection);
    if (!saved.selection && saved.followDefault) saved.selection = workspace?.draft?.() ?? null;
    current.current = saved;
    setSession(saved);
    return saved;
  },[store,workspace]);

  const create = useCallback(async (draft:LocalSession, client:AgentRuntimeClient) => {
    const epoch = getSessionStoreResetEpoch();
    const live = () => epoch === getSessionStoreResetEpoch();
    if (!workspace?.prepare || !draft.selection) throw new Error('Select a workspace');
    const lookup = async () => (await client.listSessionSummaries()).find(r=>r.session_id === draft.id);
    if (draft.prepared) {
      const existing = await lookup();
      if (existing) return verifySession(existing,draft.prepared);
    }
    if (!live()) return;
    const binding = await workspace.prepare(draft.selection);
    if (!live()) return;
    if (current.current?.id === draft.id) await save({...draft, prepared:binding});
    if (!live()) return;
    try {
      const result = await client.createSession({session_id:draft.id, workspace_binding:binding, preset_id:draft.preset});
      if (result.session_id !== draft.id) throw new Error('Session ID mismatch');
    } catch (error) {
      if (!live()) return;
      const existing = await lookup().catch(()=>undefined);
      if (!existing) throw error;
      return verifySession(existing,binding);
    }
    const now = Date.now();
    return {
      session_id:draft.id, title:null, parent_session_id:null, agent_preset:draft.preset,
      workspace_root:binding.folders[0].path, workspace_binding:binding,
      pinned:false, archived:false, created_at_ms:now, updated_at_ms:now,
    } satisfies SessionSummaryDto;
  },[save,workspace]);

  const finish = useCallback((id:string) => {
    if (current.current?.id === id) void save(null);
  },[save]);
  return {session, start, edit, restore, create, finish, sending};
}
