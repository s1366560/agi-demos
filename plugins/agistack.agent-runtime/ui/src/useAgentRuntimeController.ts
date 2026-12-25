import { useWorkspaceDraft, type LocalSession, type UploadStaged } from './useWorkspaceDraft';
import { useAgentPorts, type SessionSocket, type WorkspaceDraft } from './ports';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { lastContinuous, useAgentDelivery } from './useAgentDelivery';
import { useShallow } from 'zustand/react/shallow';

import { createAgentRuntimeClient, DEFAULT_EVENTS_PAGE_LIMIT } from './agentRuntimeClient';
import { beginPermissionRead, getSessionStoreResetEpoch, sessionPreset, useSessionStore } from './sessionStore';
import { useSessionEventsPagination } from './useSessionEventsPagination';

import type { CreateSessionResponse } from '@agistack/plugin-contracts/generated/CreateSessionResponse';
import type { ForkSessionRequest } from '@agistack/plugin-contracts/generated/ForkSessionRequest';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { UpdateSessionMetaRequest } from '@agistack/plugin-contracts/generated/UpdateSessionMetaRequest';
import { useI18n, type HostRuntimeBridgeApi, type PluginUiSdk } from '@agistack/plugin-ui-sdk';

import { useReviewNotifications, type ReviewState } from './useReviewNotifications';
import {
  askUserCopy,
  classifyAskUserResolveError,
  type ResolveApprovalOutcome,
} from './askUserFeedback';

type RestoreIssue = 'catalog' | 'history' | 'creation';

export interface AgentRuntimeActions {
  readonly reviews?: ReviewState;
  readonly waitingForSession?: boolean;
  readonly restoreIssue?: RestoreIssue;
  readonly retryRestore?: () => void;
  readonly localSession?: LocalSession;
  readonly editDraft?: (patch: Partial<Pick<LocalSession,'mode'|'selection'|'preset'>>) => void;
  readonly copyEnvironment?: (selection: WorkspaceDraft) => void;
  readonly handleNewSession: (workspaceRoot?: string) => Promise<void>;
  readonly selectAndHydrate: (sessionId: string) => Promise<void>;
  readonly handleLoadOlderEvents: (sessionId?: string, onStart?: () => void) => Promise<void>;
  readonly handleRenameSession: (sessionId: string, title: string) => Promise<void>;
  readonly handleUpdateSessionMeta: (
    sessionId: string,
    update: Partial<UpdateSessionMetaRequest>,
  ) => Promise<void>;
  readonly handleDeleteSession: (sessionId: string) => Promise<void>;
  readonly handleSendMessage: (message: string, attachmentIds?: string[], upload?: UploadStaged) => Promise<boolean | void>;
  readonly handleSteer: (message: string, turn?: number) => Promise<boolean | void>;
  readonly handleCancel: (turn?: number) => Promise<void>;
  readonly handleFork: (atSeq?: number) => Promise<void>;
  readonly handleResolveApproval: (
    callId: string,
    decision: string,
    text?: string,
  ) => Promise<ResolveApprovalOutcome | void>;
}

interface PendingTargetedRefresh {
  sessionId: string;
  tools: Set<string>;
  approvals: boolean;
  summaries: boolean;
}

/**
 * Self-contained controller owned by the `agistack.agent-runtime` frontend plugin.
 *
 * - Owns the 3-frame multiplexed WebSocket client with one-time WS ticket auth
 *   and `Subscribe { session_id, after_seq }` delta replay on reconnect.
 * - Uses targeted snapshot-transition hydration (0 aux GETs on normal tools;
 *   targeted GETs strictly for `submit_plan`, `todo_write`, `present_deliverable`,
 *   HITL transitions, and turn-end summary updates).
 * - Active plugin providers own their optional session data and subscriptions.
 */
export function useAgentRuntimeController(
  sdk: PluginUiSdk,
  hostRuntime: HostRuntimeBridgeApi,
): AgentRuntimeActions {
  const locale = useI18n().locale;
  const zh = locale === 'zh-CN';
  const { workspace, workspaceRevision, applyDraftMode, createSocket, restoreStage, defaultWorkspaceRoot, refreshByTool, onResume } = useAgentPorts();
  const {session, start, edit, restore, create, finish, sending} = useWorkspaceDraft(workspace,workspaceRevision);
  const wsRef = useRef<SessionSocket | null>(null);
  const client = useMemo(() => createAgentRuntimeClient(sdk), [sdk]);

  const [restoreIssue, setRestoreIssue] = useState<RestoreIssue>();
  const [restoring, setRestoring] = useState(true);
  const [restoreAttempt, setRestoreAttempt] = useState(0);
  const creationRequested = useRef(false);
  const selectSeqRef = useRef(0);
  const creationSeqRef = useRef(0);
  const trackedSessionRef = useRef<string | null>(null);
  const seenCompletedToolIdsRef = useRef<Set<string>>(new Set());
  const prevPendingHitlKeyRef = useRef<string>('');
  const prevTurnEndKeyRef = useRef<string>('');
  const pendingRefreshRef = useRef<PendingTargetedRefresh | null>(null);
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const {
    wsConnected,
    activeSessionId,
    selectedPresetId,
    activeSnapshot,
    lastError,
    setWsConnected,
    setSessions,
    setSessionSummaries,
    updateSessionTitle,
    updateSessionMetaLocal,
    removeSessionLocal,
    addSession,
    setActiveSession,
    setPresets,
    setApprovals,
    markApprovalResolving,
    clearApprovalResolving,
    setSessionAttachments,
    hydrateSession,
    prependOlderEvents,
    setLoadingOlderEvents,
  } = useSessionStore(
    useShallow((s) => ({
      wsConnected: s.wsConnected,
      activeSessionId: s.activeSessionId,
      selectedPresetId: sessionPreset(s),
      activeSnapshot: s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined,
      lastError: s.lastError,
      setWsConnected: s.setWsConnected,
      setSessions: s.setSessions,
      setSessionSummaries: s.setSessionSummaries,
      updateSessionTitle: s.updateSessionTitle,
      updateSessionMetaLocal: s.updateSessionMetaLocal,
      removeSessionLocal: s.removeSessionLocal,
      addSession: s.addSession,
      setActiveSession: s.setActiveSession,
      setPresets: s.setPresets,
      setApprovals: s.setApprovals,
      markApprovalResolving: s.markApprovalResolving,
      clearApprovalResolving: s.clearApprovalResolving,
      setSessionAttachments: s.setSessionAttachments,
      hydrateSession: s.hydrateSession,
      prependOlderEvents: s.prependOlderEvents,
      setLoadingOlderEvents: s.setLoadingOlderEvents,
    })),
  );

  const {
    invalidateSessionPagination,
    handleLoadOlderEvents,
    beginSessionHydrate,
    endSessionHydrate,
  } = useSessionEventsPagination({
    client,
    hostRuntime,
    translate: sdk.ui?.translate,
    selectSeqRef,
    prependOlderEvents,
    setLoadingOlderEvents,
  });

  // Report low-frequency runtime status to the pure Host shell.
  const {send, ingest: ingestWireFrame, owner} = useAgentDelivery(sdk, client, wsRef, activeSessionId, wsConnected);

  useEffect(() => {
    hostRuntime.setConnectionStatus(wsConnected);
  }, [hostRuntime, wsConnected]);

  useEffect(() => {
    hostRuntime.setRuntimeError(lastError);
  }, [hostRuntime, lastError]);

  useEffect(() => {
    hostRuntime.setActiveScopeKey(activeSessionId);
  }, [activeSessionId, hostRuntime]);

  useEffect(() => {
    return () => {
      hostRuntime.setRuntimeError(null);
      hostRuntime.setActiveScopeKey(null);
    };
  }, [hostRuntime]);

  const seedSnapshotTracking = useCallback((sessionId: string, snapshot?: SessionSnapshotDto) => {
    trackedSessionRef.current = sessionId;
    seenCompletedToolIdsRef.current = new Set(
      snapshot
        ? snapshot.tool_cards.filter((c) => c.status !== 'running').map((c) => c.call_id)
        : [],
    );
    prevPendingHitlKeyRef.current = snapshot ? snapshot.pending_hitl_calls.join(',') : '';
    prevTurnEndKeyRef.current = snapshot
      ? `${snapshot.current_turn}:${snapshot.last_turn_end_reason ?? ''}`
      : '';
    pendingRefreshRef.current = null;
    if (refreshTimerRef.current) {
      clearTimeout(refreshTimerRef.current);
      refreshTimerRef.current = null;
    }
  }, []);

  const refreshSummaries = useCallback(async () => {
    try {
      const epoch = getSessionStoreResetEpoch();
      const meta = await client.listSessionSummaries();
      if (epoch === getSessionStoreResetEpoch()) setSessionSummaries(meta);
    } catch {
      // Optional when agent-runtime plugin is unavailable
    }
  }, [client, setSessionSummaries]);


  const refreshApprovals = useCallback(
    async (sessionId: string): Promise<boolean> => {
      const epoch = getSessionStoreResetEpoch();
      const approvals = await client.listApprovals(sessionId).catch(() => null);
      if (!approvals) return false;
      if (epoch === getSessionStoreResetEpoch()) setApprovals(sessionId, approvals);
      return true;
    },
    [client, setApprovals],
  );

  // Optional session providers rotate independently of the socket. Capture
  // their current callbacks at the time of hydration, not at connection time.
  const refreshPorts = useRef(refreshByTool);
  refreshPorts.current = refreshByTool;
  const hydrateAuxState = useCallback(
    async (sessionId: string) => {
      const epoch = getSessionStoreResetEpoch();
      const [approvals, attachments] = await Promise.all([
        client.listApprovals(sessionId).catch(() => null),
        client.listSessionAttachments(sessionId).catch(() => null),
        ...Array.from(new Set(refreshPorts.current.values()), refresh => refresh(sessionId)),
      ]);
      if (epoch !== getSessionStoreResetEpoch()) return;
      if (approvals) setApprovals(sessionId, approvals);
      if (attachments) setSessionAttachments(sessionId, attachments);
    },
    [client, setApprovals, setSessionAttachments],
  );

  const selectAndHydrate = useCallback(
    async (sessionId: string, ready?: () => void) => {
      const seq = ++selectSeqRef.current;
      const hydrateToken = beginSessionHydrate(sessionId);
      const cached = useSessionStore.getState().snapshotsBySession[sessionId];
      if (cached) {
        seedSnapshotTracking(sessionId, cached);
      }
      setActiveSession(sessionId);
      wsRef.current?.send({ type: 'subscribe', session_id: sessionId });
      const isStale = (): boolean =>
        seq !== selectSeqRef.current || useSessionStore.getState().activeSessionId !== sessionId;
      try {
        const [page, snapshot] = await restoreStage('history', Promise.all([
          client.getEventsPage(sessionId, { limit: DEFAULT_EVENTS_PAGE_LIMIT }),
          client.getSnapshot(sessionId),
        ]));
        if (isStale()) return;
        seedSnapshotTracking(sessionId, snapshot);
        hydrateSession(sessionId, page.events, snapshot, {
          hasMore: page.hasMore,
          oldestSeq: page.oldestSeq,
        });
        setRestoreIssue(undefined);
        ready?.();
      } catch {
        if (isStale()) return;
        setRestoreIssue('history');
      } finally {
        endSessionHydrate(sessionId, hydrateToken);
      }
      if (isStale()) return;
      await hydrateAuxState(sessionId);
    },
    [
      beginSessionHydrate,
      client,
      endSessionHydrate,
      hydrateAuxState,
      hydrateSession,
      seedSnapshotTracking,
      setActiveSession,
    ],
  );

  const reviews = useReviewNotifications(sdk, hostRuntime, selectSeqRef, selectAndHydrate, handleLoadOlderEvents);

  // Targeted snapshot-transition hydration: 0 GETs for normal tools, targeted
  // fetches only for submit_plan / todo_write / present_deliverable / HITL / turn end.
  useEffect(() => {
    if (!activeSessionId || !activeSnapshot) return;

    if (trackedSessionRef.current !== activeSessionId) {
      seedSnapshotTracking(activeSessionId, activeSnapshot);
      return;
    }

    const tools = new Set<string>();
    for (const card of activeSnapshot.tool_cards) {
      if (card.status === 'running') continue;
      if (seenCompletedToolIdsRef.current.has(card.call_id)) continue;
      seenCompletedToolIdsRef.current.add(card.call_id);
      if (refreshByTool.has(card.name)) tools.add(card.name);
    }

    const hitlKey = activeSnapshot.pending_hitl_calls.join(',');
    const turnEndKey = `${activeSnapshot.current_turn}:${activeSnapshot.last_turn_end_reason ?? ''}`;
    const hitlChanged = hitlKey !== prevPendingHitlKeyRef.current;
    const turnEndChanged = turnEndKey !== prevTurnEndKeyRef.current;
    prevPendingHitlKeyRef.current = hitlKey;
    prevTurnEndKeyRef.current = turnEndKey;

    const needApprovals =
      hitlChanged || (turnEndChanged && activeSnapshot.last_turn_end_reason === 'awaiting_human');
    const needSummaries = turnEndChanged && activeSnapshot.last_turn_end_reason !== null;

    if (tools.size === 0 && !needApprovals && !needSummaries) {
      return;
    }

    const existing = pendingRefreshRef.current;
    pendingRefreshRef.current = {
      sessionId: activeSessionId,
      tools: new Set([...(existing?.sessionId === activeSessionId ? existing.tools : []), ...tools]),
      approvals:
        (existing?.sessionId === activeSessionId ? existing.approvals : false) || needApprovals,
      summaries:
        (existing?.sessionId === activeSessionId ? existing.summaries : false) || needSummaries,
    };

    if (refreshTimerRef.current) {
      clearTimeout(refreshTimerRef.current);
    }
    refreshTimerRef.current = setTimeout(() => {
      refreshTimerRef.current = null;
      const batch = pendingRefreshRef.current;
      pendingRefreshRef.current = null;
      if (!batch) return;
      for (const name of batch.tools) void refreshByTool.get(name)?.(batch.sessionId);
      if (batch.approvals) void refreshApprovals(batch.sessionId);
      if (batch.summaries) void refreshSummaries();
    }, 120);
  }, [
    activeSessionId,
    activeSnapshot,
    refreshApprovals,
    refreshByTool,
    refreshSummaries,
    seedSnapshotTracking,
  ]);

  useEffect(() => {
    return () => {
      if (refreshTimerRef.current) {
        clearTimeout(refreshTimerRef.current);
        refreshTimerRef.current = null;
      }
      pendingRefreshRef.current = null;
    };
  }, []);

  useEffect(() => onResume((id) => {
    if (useSessionStore.getState().activeSessionId !== id) return;
    void selectAndHydrate(id);
    void refreshSummaries();
  }), [onResume, refreshSummaries, selectAndHydrate]);

  // Delta replay on WebSocket reconnect via Subscribe { session_id, after_seq }.
  const prevWsConnectedRef = useRef(false);
  const hasConnectedOnceRef = useRef(false);
  useEffect(() => {
    const prev = prevWsConnectedRef.current;
    prevWsConnectedRef.current = wsConnected;
    if (wsConnected && !prev) {
      if (hasConnectedOnceRef.current && activeSessionId) {
        const currentEvents = useSessionStore.getState().eventsBySession[activeSessionId] ?? [];
        const latestSeq =
          lastContinuous(currentEvents);
        wsRef.current?.send({
          type: 'subscribe',
          session_id: activeSessionId,
          ...(latestSeq !== undefined ? { after_seq: latestSeq } : {}),
        });
        void hydrateAuxState(activeSessionId);
      }
      hasConnectedOnceRef.current = true;
    }
  }, [activeSessionId, hydrateAuxState, wsConnected]);

  // Mount WebSocket + initial agent-runtime session bootstrap.
  useEffect(() => {
    let cancelled = false;
    const initialSelection = selectSeqRef.current;
    const ws = createSocket(ingestWireFrame, setWsConnected);
    wsRef.current = ws;
    ws.connect();

    void (async () => {
      setRestoring(true);
      setRestoreIssue(undefined);
      let failure: RestoreIssue = 'catalog';
      try {
        const root = workspace ? await restoreStage('workspace', workspace.ensureRoot()) : null;
        if (cancelled) return;
        // A permissions outage should not prevent restoring conversations.
        const setPermissionPreset = beginPermissionRead();
        void restoreStage('configuration', client.getPermissionPreset())
          .then(perm => { if (!cancelled) setPermissionPreset(perm.preset); })
          .catch(() => { if (!cancelled) setPermissionPreset(null); });
        const [presets, summaries] = await Promise.all([
          restoreStage('configuration', client.listPresets()),
          restoreStage('sessions', client.listSessionSummaries()),
        ]);
        if (cancelled) return;
        const existing = summaries.map((s) => s.session_id);
        setPresets(presets);
        setSessions(existing);
        setSessionSummaries(summaries);
        if (initialSelection !== selectSeqRef.current) return;
        if (workspace?.draft && !useSessionStore.getState().activeSessionId) {
          const stale = () => cancelled || initialSelection !== selectSeqRef.current;
          const saved = await restore(stale);
          if (stale()) return;
          if (saved || !existing.length) {
            if (!saved) start();
            return;
          }
        }
        if (existing.length > 0) {
          const active = useSessionStore.getState().activeSessionId;
          await selectAndHydrate(active && existing.includes(active) ? active : existing[0]);
        } else {
          // Rechecking the catalog must never replay a possibly accepted create.
          if (creationRequested.current) return setRestoreIssue('creation');
          creationRequested.current = true;
          failure = 'creation';
          const created = await restoreStage('creation', client.createSession({
            workspace_root: root,
          }));
          if (cancelled) return;
          selectSeqRef.current += 1;
          seedSnapshotTracking(created.session_id);
          addSession(created.session_id);
          if (root) updateSessionMetaLocal(created.session_id, { workspace_root: root });
          await selectAndHydrate(created.session_id);
          await refreshSummaries();
        }
      } catch {
        if (!cancelled) setRestoreIssue(failure);
      } finally {
        if (!cancelled) setRestoring(false);
      }
    })();

    return () => {
      cancelled = true;
      selectSeqRef.current++;
      ws.close();
      wsRef.current = null;
      setWsConnected(false);
    };
  }, [
    addSession,
    client,
    ingestWireFrame,
    refreshSummaries,
    seedSnapshotTracking,
    selectAndHydrate,
    setPresets,
    setSessionSummaries,
    setSessions,
    updateSessionMetaLocal,
    workspace, createSocket, restoreStage, restore, start,
    restoreAttempt,
    setWsConnected,
  ]);

  const openCreatedSession = useCallback(
    async (request: Promise<CreateSessionResponse>, newSession?: { root: string | null }): Promise<void> => {
      const epoch = getSessionStoreResetEpoch();
      const selection = selectSeqRef.current;
      const creation = ++creationSeqRef.current;
      const { session_id: id } = await request;
      if (epoch !== getSessionStoreResetEpoch()) return;

      // Keep the new row, but don't take focus back from a later selection.
      addSession(id);
      if (newSession?.root) updateSessionMetaLocal(id, { workspace_root: newSession.root });
      if (selection === selectSeqRef.current && creation === creationSeqRef.current) {
        seedSnapshotTracking(id);
        if (newSession) hostRuntime.navigate('agistack.agent-runtime:chat');
        await selectAndHydrate(id);
      }
      if (epoch === getSessionStoreResetEpoch()) await refreshSummaries();
    },
    [addSession, hostRuntime, refreshSummaries, seedSnapshotTracking, selectAndHydrate, updateSessionMetaLocal],
  );

  const beginDraft = useCallback((root?:string, selection?:WorkspaceDraft) => {
    selectSeqRef.current++;
    creationSeqRef.current++;
    setRestoreIssue(undefined);
    // Global New doubles as the way back from a saved conversation. Keep
    // the draft ID so the composer can recover its text and in-memory files.
    const resume = !root && !selection && useSessionStore.getState().activeSessionId &&
      session && !sending.current.has(session.id);
    setActiveSession(null);
    if (!resume) start(root,selection);
    hostRuntime.navigate('agistack.agent-runtime:chat');
  },[hostRuntime,setActiveSession,start,session,sending]);
  const copyEnvironment = useCallback((selection:WorkspaceDraft) => beginDraft(undefined,selection),[beginDraft]);

  const handleNewSession = useCallback(
    (workspaceRoot?: string): Promise<void> => {
      if (workspace?.draft) {
        beginDraft(workspaceRoot);
        return Promise.resolve();
      }
      const root = workspaceRoot ?? defaultWorkspaceRoot;
      return openCreatedSession(client.createSession({
        title: null, preset_id: null, workspace_root: root,
      }), { root });
    },
    [client, defaultWorkspaceRoot, openCreatedSession, workspace, beginDraft],
  );

  // Desktop native menu 'new-session' command owned by agent-runtime plugin.
  useEffect(() => {
    const unsub = hostRuntime.onMenuCommand?.((cmd) => {
      if (cmd === 'new-session') {
        void handleNewSession();
      }
    });
    return () => {
      unsub?.();
    };
  }, [handleNewSession, hostRuntime]);

  const handleRenameSession = useCallback(
    async (sessionId: string, title: string): Promise<void> => {
      const epoch = getSessionStoreResetEpoch();
      try {
        await client.renameSession(sessionId, { title });
        if (epoch === getSessionStoreResetEpoch()) updateSessionTitle(sessionId, title);
      } catch {
        if (epoch === getSessionStoreResetEpoch()) hostRuntime.notify(zh ? '未能重命名会话。' : 'Could not rename the session.');
      }
    },
    [client, hostRuntime, zh, updateSessionTitle],
  );

  const handleUpdateSessionMeta = useCallback(
    async (sessionId: string, update: Partial<UpdateSessionMetaRequest>): Promise<void> => {
      const epoch = getSessionStoreResetEpoch();
      try {
        await client.updateSessionMeta(sessionId, update);
        if (epoch === getSessionStoreResetEpoch()) updateSessionMetaLocal(sessionId, update);
      } catch {
        if (epoch === getSessionStoreResetEpoch()) hostRuntime.notify(zh ? '未能更新会话。' : 'Could not update the session.');
      }
    },
    [client, hostRuntime, zh, updateSessionMetaLocal],
  );

  const handleDeleteSession = useCallback(
    async (sessionId: string): Promise<void> => {
      const epoch = getSessionStoreResetEpoch();
      try {
        await client.deleteSession(sessionId);
        if (epoch !== getSessionStoreResetEpoch()) return;
        invalidateSessionPagination(sessionId);
        const wasActive = useSessionStore.getState().activeSessionId === sessionId;
        removeSessionLocal(sessionId);
        const next = useSessionStore.getState().activeSessionId;
        if (wasActive && next) await selectAndHydrate(next);
        else if (wasActive && workspace?.draft) beginDraft();
      } catch {
        if (epoch === getSessionStoreResetEpoch()) hostRuntime.notify(zh ? '未能删除会话。' : 'Could not delete the session.');
      }
    },
    [client, hostRuntime, zh, invalidateSessionPagination, removeSessionLocal, selectAndHydrate, workspace, beginDraft],
  );

  const handleSendMessage = useCallback(
    async (message: string, attachmentIds: string[] = [], upload?: UploadStaged): Promise<boolean> => {
      let sid = activeSessionId;
      const epoch = getSessionStoreResetEpoch();
      if (!sid && workspace?.draft) {
        if (!session || sending.current.has(session.id) || useSessionStore.getState().activeSessionId) return false;
        const selection = selectSeqRef.current;
        sending.current.add(session.id);
        try {
          const row = await create(session,client);
          if (!row || epoch !== getSessionStoreResetEpoch()) return false;
          if (session.mode === 'plan' && !applyDraftMode) throw new Error('Plan mode unavailable');
          await applyDraftMode?.(session.id,session.mode);
          if (epoch !== getSessionStoreResetEpoch()) return false;
          sid = session.id;
          setSessionSummaries([row]);
          addSession(sid);
          if (selection === selectSeqRef.current) {
            selectSeqRef.current++;
            seedSnapshotTracking(sid);
            setActiveSession(sid);
            wsRef.current?.send({ type:'subscribe', session_id:sid });
          }
          finish(sid);
        } catch {
          if (epoch === getSessionStoreResetEpoch()) hostRuntime.notify(zh ? '未能启动会话，草稿已保留。' : 'Could not start the session. Your draft is still here.');
          return false;
        } finally {
          sending.current.delete(session.id);
        }
      }
      if (!sid) {
        const epoch = getSessionStoreResetEpoch();
        const selection = selectSeqRef.current;
        const creation = ++creationSeqRef.current;
        const created = await client.createSession();
        if (epoch !== getSessionStoreResetEpoch()) return false;
        sid = created.session_id;
        addSession(sid);
        if (selection === selectSeqRef.current && creation === creationSeqRef.current) {
          selectSeqRef.current += 1;
          seedSnapshotTracking(sid);
          setActiveSession(sid);
        }
      }
      if (upload) attachmentIds = await upload(sid,attachmentIds);
      if (epoch !== getSessionStoreResetEpoch()) return false;
      const trimmed = message.trim();
      if (trimmed) {
        const existingTitle = useSessionStore.getState().sessionSummaries[sid]?.title;
        if (!existingTitle) {
          updateSessionTitle(sid, trimmed.slice(0, 80));
        }
      }
      return send(sid, {id:crypto.randomUUID(),kind:'send',text:message,attachmentIds,preset:activeSessionId ? selectedPresetId : session?.preset ?? null});
    },
    [
      activeSessionId, session, sending, create, finish, workspace, applyDraftMode, hostRuntime, zh, setSessionSummaries,
      send,
      addSession,
      client,
      seedSnapshotTracking,
      selectedPresetId,
      setActiveSession,
      updateSessionTitle,
    ],
  );

  const handleSteer = useCallback(
    async (message: string, expectedTurn?: number): Promise<boolean> => {
      if (!activeSessionId) return false;
      return send(activeSessionId, {id:crypto.randomUUID(),kind:'steer',text:message,
        turn:expectedTurn ?? useSessionStore.getState().snapshotsBySession[activeSessionId]?.current_turn});
    },
    [activeSessionId, send],
  );

  const handleCancel = useCallback(async (expectedTurn?: number): Promise<void> => {
    if (!activeSessionId) return;
    const turn = expectedTurn ?? useSessionStore.getState().snapshotsBySession[activeSessionId]?.current_turn;
    if (turn === undefined) return;
    await send(activeSessionId, {id:crypto.randomUUID(),kind:'cancel',turn});
  }, [activeSessionId,send]);

  const handleFork = useCallback(async (atSeq?: number): Promise<void> => {
    if (!activeSessionId) return;
    const req = atSeq !== undefined
      ? ({ child_session_id: null, at_seq: atSeq } as ForkSessionRequest)
      : undefined;
    await openCreatedSession(client.forkSession(activeSessionId, req));
  }, [activeSessionId, client, openCreatedSession]);

  const handleResolveApproval = useCallback(
    async (callId: string, decision: string, text?: string): Promise<ResolveApprovalOutcome | void> => {
      if (!activeSessionId) return { status: 'not_submitted' };
      const sid = activeSessionId;
      const epoch = getSessionStoreResetEpoch();
      const state = useSessionStore.getState();
      if (state.resolvingApprovalsBySession[sid]?.[callId]) return { status: 'not_submitted' };
      const copy = askUserCopy(locale);
      let approval = state.approvalsBySession[sid]?.find((a) => a.call_id === callId);
      let turn = state.snapshotsBySession[sid]?.current_turn;
      if (!approval || turn === undefined) {
        if (!await refreshApprovals(sid)) {
          return { status: 'unconfirmed', message: decision === 'answer' ? copy.unconfirmed : undefined };
        }
        const latest = useSessionStore.getState();
        if (epoch !== getSessionStoreResetEpoch() || latest.activeSessionId !== sid || latest.resolvingApprovalsBySession[sid]?.[callId]) {
          return { status: 'not_submitted' };
        }
        const recovered = decision === 'answer'
          ? latest.approvalsBySession[sid]?.find((a) => a.call_id === callId && a.kind === 'ask_user')
          : undefined;
        turn = latest.snapshotsBySession[sid]?.current_turn;
        if (!recovered || turn === undefined) {
          return { status: 'not_submitted', message: decision === 'answer' ? copy.notSubmittedStale : undefined };
        }
        approval = recovered;
      }
      const isQuestion = approval.kind === 'ask_user';
      const storage = owner(sid);
      const id = crypto.randomUUID();
      markApprovalResolving(sid, callId, approval.tool_name, decision, text);
      try {
        if (!await storage.remember({id,kind:'approval',turn})) {
          clearApprovalResolving(sid,callId);
          return { status: 'not_submitted', message: isQuestion ? copy.notSubmittedBlocked : undefined };
        }
        if (useSessionStore.getState().resolvingApprovalsBySession[sid]?.[callId] === undefined) return { status: 'not_submitted' };
        await client.resolveApproval(sid, callId, {
          decision, text: text ?? null, operation_id:id, expected_turn:turn, expected_approval_ms:approval.created_at_ms,
        });
        await storage.forget(id);
        return { status: 'submitted', message: isQuestion ? copy.received : undefined };
      } catch (err) {
        if (epoch !== getSessionStoreResetEpoch()) return { status: 'unconfirmed' };
        clearApprovalResolving(sid, callId);
        if (isQuestion) {
          const outcome = classifyAskUserResolveError(err, locale);
          if (outcome.message) hostRuntime.notify(outcome.message);
          return outcome;
        }
        hostRuntime.notify(zh ? '审批结果尚未确认，请核对回执。' : 'Approval outcome unknown. Check the receipt.');
        return { status: 'unconfirmed' };
      } finally {
        if (epoch === getSessionStoreResetEpoch()) {
          await refreshApprovals(sid);
          void refreshSummaries();
        }
      }
    },
    [activeSessionId, clearApprovalResolving, owner, client, hostRuntime, locale, zh, markApprovalResolving, refreshApprovals, refreshSummaries],
  );

  return useMemo(
    () => ({
      // A selected session can accept input while history loads. Without the
      // workspace plugin a settled, empty catalog also supports first send.
      reviews,
      waitingForSession: !activeSessionId && (workspace?.draft ? !session : restoring || !!restoreIssue),
      localSession: !activeSessionId && workspace?.draft ? session ?? undefined : undefined,
      editDraft: edit,
      copyEnvironment,
      restoreIssue,
      retryRestore: () => {
        if (restoreIssue === 'history' && activeSessionId) void selectAndHydrate(activeSessionId);
        else setRestoreAttempt(n => n + 1);
      },
      handleNewSession,
      selectAndHydrate,
      handleLoadOlderEvents,
      handleRenameSession,
      handleUpdateSessionMeta,
      handleDeleteSession,
      handleSendMessage,
      handleSteer,
      handleCancel,
      handleFork,
      handleResolveApproval,
    }),
    [
      activeSessionId, workspace, session, edit, copyEnvironment,
      reviews, restoreIssue, restoring,
      handleCancel,
      handleDeleteSession,
      handleFork,
      handleLoadOlderEvents,
      handleNewSession,
      handleRenameSession,
      handleResolveApproval,
      handleSendMessage,
      handleSteer,
      handleUpdateSessionMeta,
      selectAndHydrate,
    ],
  );
}
