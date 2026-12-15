import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { restoreStage } from '@/host/restoreStage';
import { recoveryStore } from '@/host/useRecoveryStore';
import { lastContinuous, useAgentDelivery } from './useAgentDelivery';
import { useShallow } from 'zustand/react/shallow';

import { useWorkspaceRuntime } from '@/plugins/dev-workspace/WorkspaceProvider';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { defaultSessionWorkspaceRoot } from '@/components/workspace/workspaceUtils';
import { createAgentRuntimeClient } from '@/plugins/agent-runtime/agentRuntimeClient';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { AgiStackWsClient } from '@/services/httpBase';

import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';
import type { HostRuntimeBridgeApi, PluginUiSdk } from '@/host/PluginUiSdk';

type RestoreIssue = 'catalog' | 'history' | 'creation';

export interface AgentRuntimeActions {
  readonly restoreIssue?: RestoreIssue;
  readonly retryRestore?: () => void;
  readonly handleNewSession: (workspaceRoot?: string) => Promise<void>;
  readonly selectAndHydrate: (sessionId: string) => Promise<void>;
  readonly handleRenameSession: (sessionId: string, title: string) => Promise<void>;
  readonly handleUpdateSessionMeta: (
    sessionId: string,
    update: Partial<UpdateSessionMetaRequest>,
  ) => Promise<void>;
  readonly handleDeleteSession: (sessionId: string) => Promise<void>;
  readonly handleSendMessage: (message: string, attachmentIds?: string[]) => Promise<boolean | void>;
  readonly handleSteer: (message: string) => Promise<boolean | void>;
  readonly handleCancel: () => Promise<void>;
  readonly handleFork: () => Promise<void>;
  readonly handleResolveApproval: (
    callId: string,
    decision: string,
    text?: string,
  ) => Promise<void>;
  readonly handleChangePermissionPreset: (preset: string) => Promise<void>;
  readonly handleChangeExecutionMode: (mode: 'execute' | 'plan') => Promise<void>;
  readonly handleApprovePlan: (approve: boolean, feedback?: string) => Promise<void>;
}

interface PendingTargetedRefresh {
  sessionId: string;
  planMode: boolean;
  todos: boolean;
  deliverables: boolean;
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
 * - Supplements additively with Host SSE subscriptions (`plan.updated`,
 *   `plan.approved`) cleanly disposed on unmount/disable.
 */
export function useAgentRuntimeController(
  sdk: PluginUiSdk,
  hostRuntime: HostRuntimeBridgeApi,
): AgentRuntimeActions {
  const workspace = useWorkspaceRuntime();
  const workspaceInfo = useWorkspaceStore((s) => s.workspaceInfo);
  const wsRef = useRef<AgiStackWsClient | null>(null);
  const client = useMemo(() => createAgentRuntimeClient(sdk), [sdk]);

  const [restoreIssue, setRestoreIssue] = useState<RestoreIssue>();
  const [restoreAttempt, setRestoreAttempt] = useState(0);
  const creationRequested = useRef(false);
  const selectSeqRef = useRef(0);
  const trackedSessionRef = useRef<string | null>(null);
  const seenCompletedToolIdsRef = useRef<Set<string>>(new Set());
  const prevPendingHitlKeyRef = useRef<string>('');
  const prevTurnEndKeyRef = useRef<string>('');
  const pendingRefreshRef = useRef<PendingTargetedRefresh | null>(null);
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const {
    wsConnected,
    sessions,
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
    setPermissionPreset,
    setApprovals,
    markApprovalResolving,
    clearApprovalResolving,
    setSessionMode,
    setSessionPlan,
    setSessionTodos,
    setSessionDeliverables,
    setSessionAttachments,
    hydrateSession,
  } = useSessionStore(
    useShallow((s) => ({
      wsConnected: s.wsConnected,
      sessions: s.sessions,
      activeSessionId: s.activeSessionId,
      selectedPresetId: s.selectedPresetId,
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
      setPermissionPreset: s.setPermissionPreset,
      setApprovals: s.setApprovals,
      markApprovalResolving: s.markApprovalResolving,
      clearApprovalResolving: s.clearApprovalResolving,
      setSessionMode: s.setSessionMode,
      setSessionPlan: s.setSessionPlan,
      setSessionTodos: s.setSessionTodos,
      setSessionDeliverables: s.setSessionDeliverables,
      setSessionAttachments: s.setSessionAttachments,
      hydrateSession: s.hydrateSession,
    })),
  );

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
      const meta = await client.listSessionSummaries();
      setSessionSummaries(meta);
    } catch {
      // Optional when agent-runtime plugin is unavailable
    }
  }, [client, setSessionSummaries]);

  const refreshPlanAndMode = useCallback(
    async (sessionId: string) => {
      const [modeDto, plan] = await Promise.all([
        client.getSessionMode(sessionId).catch(() => null),
        client.getSessionPlan(sessionId).catch(() => undefined),
      ]);
      if (modeDto) setSessionMode(sessionId, modeDto.mode);
      if (plan !== undefined) setSessionPlan(sessionId, plan);
    },
    [client, setSessionMode, setSessionPlan],
  );

  const refreshTodos = useCallback(
    async (sessionId: string) => {
      const todos = await client.listSessionTodos(sessionId).catch(() => null);
      if (todos) setSessionTodos(sessionId, todos);
    },
    [client, setSessionTodos],
  );

  const refreshDeliverables = useCallback(
    async (sessionId: string) => {
      const deliverables = await client.listSessionDeliverables(sessionId).catch(() => null);
      if (deliverables) setSessionDeliverables(sessionId, deliverables);
    },
    [client, setSessionDeliverables],
  );

  const refreshApprovals = useCallback(
    async (sessionId: string) => {
      const approvals = await client.listApprovals(sessionId).catch(() => null);
      if (approvals) setApprovals(sessionId, approvals);
    },
    [client, setApprovals],
  );

  const hydrateAuxState = useCallback(
    async (sessionId: string) => {
      const [approvals, modeDto, plan, todos, deliverables, attachments] = await Promise.all([
        client.listApprovals(sessionId).catch(() => null),
        client.getSessionMode(sessionId).catch(() => null),
        client.getSessionPlan(sessionId).catch(() => undefined),
        client.listSessionTodos(sessionId).catch(() => null),
        client.listSessionDeliverables(sessionId).catch(() => null),
        client.listSessionAttachments(sessionId).catch(() => null),
      ]);
      if (approvals) setApprovals(sessionId, approvals);
      if (modeDto) setSessionMode(sessionId, modeDto.mode);
      if (plan !== undefined) setSessionPlan(sessionId, plan);
      if (todos) setSessionTodos(sessionId, todos);
      if (deliverables) setSessionDeliverables(sessionId, deliverables);
      if (attachments) setSessionAttachments(sessionId, attachments);
    },
    [
      client,
      setApprovals,
      setSessionAttachments,
      setSessionDeliverables,
      setSessionMode,
      setSessionPlan,
      setSessionTodos,
    ],
  );

  const selectAndHydrate = useCallback(
    async (sessionId: string) => {
      const seq = ++selectSeqRef.current;
      const cached = useSessionStore.getState().snapshotsBySession[sessionId];
      if (cached) {
        seedSnapshotTracking(sessionId, cached);
      }
      setActiveSession(sessionId);
      wsRef.current?.send({ type: 'subscribe', session_id: sessionId });
      const isStale = (): boolean =>
        seq !== selectSeqRef.current || useSessionStore.getState().activeSessionId !== sessionId;
      try {
        const [events, snapshot] = await restoreStage('history', Promise.all([
          client.getEvents(sessionId),
          client.getSnapshot(sessionId),
        ]));
        if (isStale()) return;
        seedSnapshotTracking(sessionId, snapshot);
        hydrateSession(sessionId, events, snapshot);
        setRestoreIssue(undefined);
      } catch {
        if (isStale()) return;
        setRestoreIssue('history');
      }
      if (isStale()) return;
      await hydrateAuxState(sessionId);
    },
    [client, hydrateAuxState, hydrateSession, seedSnapshotTracking, setActiveSession],
  );

  // Targeted snapshot-transition hydration: 0 GETs for normal tools, targeted
  // fetches only for submit_plan / todo_write / present_deliverable / HITL / turn end.
  useEffect(() => {
    if (!activeSessionId || !activeSnapshot) return;

    if (trackedSessionRef.current !== activeSessionId) {
      seedSnapshotTracking(activeSessionId, activeSnapshot);
      return;
    }

    let needPlanMode = false;
    let needTodos = false;
    let needDeliverables = false;

    for (const card of activeSnapshot.tool_cards) {
      if (card.status === 'running') continue;
      if (seenCompletedToolIdsRef.current.has(card.call_id)) continue;
      seenCompletedToolIdsRef.current.add(card.call_id);
      if (card.name === 'submit_plan') {
        needPlanMode = true;
      } else if (card.name === 'todo_write') {
        needTodos = true;
      } else if (card.name === 'present_deliverable') {
        needDeliverables = true;
      }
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

    if (!needPlanMode && !needTodos && !needDeliverables && !needApprovals && !needSummaries) {
      return;
    }

    const existing = pendingRefreshRef.current;
    pendingRefreshRef.current = {
      sessionId: activeSessionId,
      planMode:
        (existing?.sessionId === activeSessionId ? existing.planMode : false) || needPlanMode,
      todos: (existing?.sessionId === activeSessionId ? existing.todos : false) || needTodos,
      deliverables:
        (existing?.sessionId === activeSessionId ? existing.deliverables : false) ||
        needDeliverables,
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
      if (batch.planMode) void refreshPlanAndMode(batch.sessionId);
      if (batch.todos) void refreshTodos(batch.sessionId);
      if (batch.deliverables) void refreshDeliverables(batch.sessionId);
      if (batch.approvals) void refreshApprovals(batch.sessionId);
      if (batch.summaries) void refreshSummaries();
    }, 120);
  }, [
    activeSessionId,
    activeSnapshot,
    refreshApprovals,
    refreshDeliverables,
    refreshPlanAndMode,
    refreshSummaries,
    refreshTodos,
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

  // Additive Host SSE subscriptions for cross-tab/plugin live updates.
  useEffect(() => {
    const extractSessionId = (payload: unknown): string | null => {
      if (payload && typeof payload === 'object' && !Array.isArray(payload)) {
        const sid = (payload as Record<string, unknown>).session_id;
        if (typeof sid === 'string' && sid.trim().length > 0) return sid;
      }
      return useSessionStore.getState().activeSessionId;
    };

    const unsubPlanUpdated = sdk.events.subscribe('plan.updated', (frame) => {
      const sid = extractSessionId(frame.payload);
      if (!sid) return;
      if (frame.payload && typeof frame.payload === 'object' && !Array.isArray(frame.payload)) {
        const mode = (frame.payload as Record<string, unknown>).mode;
        if (typeof mode === 'string') setSessionMode(sid, mode);
      }
      if (sid === useSessionStore.getState().activeSessionId) {
        void refreshPlanAndMode(sid);
      }
    });

    const unsubPlanApproved = sdk.events.subscribe('plan.approved', (frame) => {
      const sid = extractSessionId(frame.payload);
      if (sid && sid === useSessionStore.getState().activeSessionId) {
        void refreshPlanAndMode(sid);
      }
    });

    return () => {
      unsubPlanUpdated();
      unsubPlanApproved();
    };
  }, [refreshPlanAndMode, sdk, setSessionMode]);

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
    const ws = new AgiStackWsClient(ingestWireFrame, setWsConnected);
    wsRef.current = ws;
    ws.connect();

    void (async () => {
      setRestoreIssue(undefined);
      let failure: RestoreIssue = 'catalog';
      try {
        const wsInfo = workspace ? await restoreStage('workspace', workspace.ensure()) : null;
        if (cancelled) return;
        const [[presets, perm], summaries] = await Promise.all([
          restoreStage('configuration', Promise.all([client.listPresets(), client.getPermissionPreset()])),
          restoreStage('sessions', client.listSessionSummaries()),
        ]);
        if (cancelled) return;
        const existing = summaries.map((s) => s.session_id);
        setPresets(presets);
        setSessions(existing);
        setSessionSummaries(summaries);
        setPermissionPreset(perm.preset);
        if (existing.length > 0) {
          const active = useSessionStore.getState().activeSessionId;
          await selectAndHydrate(active && existing.includes(active) ? active : existing[0]);
        } else {
          // Rechecking the catalog must never replay a possibly accepted create.
          if (creationRequested.current) return setRestoreIssue('creation');
          creationRequested.current = true;
          failure = 'creation';
          const root = defaultSessionWorkspaceRoot(wsInfo ?? null);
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
    setPermissionPreset,
    setPresets,
    setSessionSummaries,
    setSessions,
    updateSessionMetaLocal,
    workspace,
    restoreAttempt,
    setWsConnected,
  ]);

  const defaultWorkspaceRoot = defaultSessionWorkspaceRoot(workspaceInfo);
  const handleNewSession = useCallback(
    async (workspaceRoot?: string): Promise<void> => {
      const created = await client.createSession({
        title: null,
        preset_id: selectedPresetId,
        workspace_root: workspaceRoot ?? defaultWorkspaceRoot,
      });
      selectSeqRef.current += 1;
      seedSnapshotTracking(created.session_id);
      addSession(created.session_id);
      const root = workspaceRoot ?? defaultWorkspaceRoot;
      if (root) updateSessionMetaLocal(created.session_id, { workspace_root: root });
      await selectAndHydrate(created.session_id);
      await refreshSummaries();
      hostRuntime.navigate('agistack.agent-runtime:chat');
    },
    [
      addSession,
      client,
      hostRuntime,
      refreshSummaries,
      seedSnapshotTracking,
      selectAndHydrate,
      selectedPresetId,
      defaultWorkspaceRoot,
      updateSessionMetaLocal,
    ],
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
      try {
        await client.renameSession(sessionId, { title });
        updateSessionTitle(sessionId, title);
      } catch (err) {
        hostRuntime.notify(`Rename failed: ${String(err)}`);
      }
    },
    [client, hostRuntime, updateSessionTitle],
  );

  const handleUpdateSessionMeta = useCallback(
    async (sessionId: string, update: Partial<UpdateSessionMetaRequest>): Promise<void> => {
      try {
        await client.updateSessionMeta(sessionId, update);
        updateSessionMetaLocal(sessionId, update);
      } catch (err) {
        hostRuntime.notify(`Update session metadata failed: ${String(err)}`);
      }
    },
    [client, hostRuntime, updateSessionMetaLocal],
  );

  const handleDeleteSession = useCallback(
    async (sessionId: string): Promise<void> => {
      try {
        await client.deleteSession(sessionId);
        const remaining = sessions.filter((id) => id !== sessionId);
        removeSessionLocal(sessionId);
        if (activeSessionId === sessionId && remaining.length > 0) {
          await selectAndHydrate(remaining[0]);
        }
      } catch (err) {
        hostRuntime.notify(`Delete failed: ${String(err)}`);
      }
    },
    [activeSessionId, client, hostRuntime, removeSessionLocal, selectAndHydrate, sessions],
  );

  const handleSendMessage = useCallback(
    async (message: string, attachmentIds: string[] = []): Promise<boolean> => {
      let sid = activeSessionId;
      if (!sid) {
        const created = await client.createSession();
        sid = created.session_id;
        selectSeqRef.current += 1;
        seedSnapshotTracking(sid);
        addSession(sid);
        setActiveSession(sid);
      }
      const trimmed = message.trim();
      if (trimmed) {
        const existingTitle = useSessionStore.getState().sessionSummaries[sid]?.title;
        if (!existingTitle) {
          updateSessionTitle(sid, trimmed.slice(0, 80));
        }
      }
      return send(sid, {id:crypto.randomUUID(),kind:'send',text:message,attachmentIds,preset:selectedPresetId});
    },
    [
      activeSessionId,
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
    async (message: string): Promise<boolean> => {
      if (!activeSessionId) return false;
      return send(activeSessionId, {id:crypto.randomUUID(),kind:'steer',text:message,
        turn:useSessionStore.getState().snapshotsBySession[activeSessionId]?.current_turn});
    },
    [activeSessionId, send],
  );

  const handleCancel = useCallback(async (): Promise<void> => {
    if (!activeSessionId) return;
    const turn = useSessionStore.getState().snapshotsBySession[activeSessionId]?.current_turn;
    if (turn === undefined) return;
    await send(activeSessionId, {id:crypto.randomUUID(),kind:'cancel',turn});
  }, [activeSessionId,send]);

  const handleFork = useCallback(async (): Promise<void> => {
    if (!activeSessionId) return;
    const forked = await client.forkSession(activeSessionId);
    addSession(forked.session_id);
    await selectAndHydrate(forked.session_id);
    await refreshSummaries();
  }, [activeSessionId, addSession, client, refreshSummaries, selectAndHydrate]);

  const handleResolveApproval = useCallback(
    async (callId: string, decision: string, text?: string): Promise<void> => {
      if (!activeSessionId) return;
      const sid = activeSessionId;
      const state = useSessionStore.getState();
      if (state.resolvingApprovalsBySession[sid]?.[callId]) {
        return;
      }
      const approval = state.approvalsBySession[sid]?.find((a) => a.call_id === callId);
      const turn = state.snapshotsBySession[sid]?.current_turn;
      if (!approval || turn === undefined) { await refreshApprovals(sid); return; }
      const storage = recoveryStore(owner, 'agistack.agent-runtime', sid);
      const id = crypto.randomUUID();
      const toolName = approval.tool_name;
      markApprovalResolving(sid, callId, toolName, decision, text);
      try {
        if (!await storage.remember({id,kind:'approval',turn})) {
          clearApprovalResolving(sid,callId);
          return;
        }
        if (useSessionStore.getState().resolvingApprovalsBySession[sid]?.[callId] === undefined) return;
        await client.resolveApproval(sid, callId, {
          decision, text: text ?? null, operation_id:id, expected_turn:turn, expected_approval_ms:approval.created_at_ms,
        });
        await storage.forget(id);
      } catch (err) {
        clearApprovalResolving(sid, callId);
        hostRuntime.notify(`Failed to resolve approval: ${String(err)}`);
      } finally {
        await refreshApprovals(sid);
        void refreshSummaries();
      }
    },
    [
      activeSessionId,
      clearApprovalResolving,
      owner,
      client,
      hostRuntime,
      markApprovalResolving,
      refreshApprovals,
      refreshSummaries,
    ],
  );

  const handleChangePermissionPreset = useCallback(
    async (preset: string): Promise<void> => {
      const updated = await client.setPermissionPreset({ preset });
      setPermissionPreset(updated.preset);
    },
    [client, setPermissionPreset],
  );

  const handleChangeExecutionMode = useCallback(
    async (mode: 'execute' | 'plan'): Promise<void> => {
      if (!activeSessionId) return;
      const res = await client.setSessionMode(activeSessionId, { mode });
      setSessionMode(activeSessionId, res.mode);
    },
    [activeSessionId, client, setSessionMode],
  );

  const handleApprovePlan = useCallback(
    async (approve: boolean, feedback?: string): Promise<void> => {
      if (!activeSessionId) return;
      const sid = activeSessionId;
      try {
        const res = await client.approveSessionPlan(sid, {
          approve,
          feedback: feedback ?? null,
        });
        setSessionPlan(sid, res.plan);
        if (approve) setSessionMode(sid, 'execute');
        await selectAndHydrate(sid);
        void refreshSummaries();
      } catch (err) {
        hostRuntime.notify(`Plan approval failed: ${String(err)}`);
      }
    },
    [
      activeSessionId,
      client,
      hostRuntime,
      refreshSummaries,
      selectAndHydrate,
      setSessionMode,
      setSessionPlan,
    ],
  );

  return useMemo(
    () => ({
      restoreIssue,
      retryRestore: () => {
        if (restoreIssue === 'history' && activeSessionId) void selectAndHydrate(activeSessionId);
        else setRestoreAttempt(n => n + 1);
      },
      handleNewSession,
      selectAndHydrate,
      handleRenameSession,
      handleUpdateSessionMeta,
      handleDeleteSession,
      handleSendMessage,
      handleSteer,
      handleCancel,
      handleFork,
      handleResolveApproval,
      handleChangePermissionPreset,
      handleChangeExecutionMode,
      handleApprovePlan,
    }),
    [
      activeSessionId,
      restoreIssue,
      handleApprovePlan,
      handleCancel,
      handleChangeExecutionMode,
      handleChangePermissionPreset,
      handleDeleteSession,
      handleFork,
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
