import { useCallback, useEffect, useMemo, useRef } from 'react';
import { useShallow } from 'zustand/react/shallow';

import { defaultSessionWorkspaceRoot } from '@/components/workspace/workspaceUtils';
import { createAgentRuntimeClient } from '@/plugins/agent-runtime/agentRuntimeClient';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { AgiStackWsClient } from '@/services/httpBase';

import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';
import type { HostRuntimeBridgeApi, PluginUiSdk } from '@/host/PluginUiSdk';

export interface AgentRuntimeActions {
  readonly handleNewSession: (workspaceRoot?: string) => Promise<void>;
  readonly selectAndHydrate: (sessionId: string) => Promise<void>;
  readonly handleRenameSession: (sessionId: string, title: string) => Promise<void>;
  readonly handleUpdateSessionMeta: (
    sessionId: string,
    update: Partial<UpdateSessionMetaRequest>,
  ) => Promise<void>;
  readonly handleDeleteSession: (sessionId: string) => Promise<void>;
  readonly handleSendMessage: (message: string, attachmentIds?: string[]) => Promise<void>;
  readonly handleSteer: (message: string) => Promise<void>;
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
  readonly handleReloadWorkspace: () => Promise<void>;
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
 *   `plan.approved`, `workspace.switched`) cleanly disposed on unmount/disable.
 */
export function useAgentRuntimeController(
  sdk: PluginUiSdk,
  hostRuntime: HostRuntimeBridgeApi,
): AgentRuntimeActions {
  const wsRef = useRef<AgiStackWsClient | null>(null);
  const client = useMemo(() => createAgentRuntimeClient(sdk), [sdk]);

  const selectSeqRef = useRef(0);
  const trackedSessionRef = useRef<string | null>(null);
  const seenCompletedToolIdsRef = useRef<Set<string>>(new Set());
  const prevPendingHitlKeyRef = useRef<string>('');
  const prevTurnEndKeyRef = useRef<string>('');
  const pendingRefreshRef = useRef<PendingTargetedRefresh | null>(null);
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const {
    wsConnected,
    workspaceInfo,
    sessions,
    activeSessionId,
    selectedPresetId,
    activeSnapshot,
    lastError,
    setWsConnected,
    setWorkspaceInfo,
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
    addPendingInput,
    hydrateSession,
    ingestWireFrame,
  } = useSessionStore(
    useShallow((s) => ({
      wsConnected: s.wsConnected,
      workspaceInfo: s.workspaceInfo,
      sessions: s.sessions,
      activeSessionId: s.activeSessionId,
      selectedPresetId: s.selectedPresetId,
      activeSnapshot: s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined,
      lastError: s.lastError,
      setWsConnected: s.setWsConnected,
      setWorkspaceInfo: s.setWorkspaceInfo,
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
      addPendingInput: s.addPendingInput,
      hydrateSession: s.hydrateSession,
      ingestWireFrame: s.ingestWireFrame,
    })),
  );

  // Report low-frequency runtime status to the pure Host shell.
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
        const [events, snapshot] = await Promise.all([
          client.getEvents(sessionId),
          client.getSnapshot(sessionId),
        ]);
        if (isStale()) return;
        seedSnapshotTracking(sessionId, snapshot);
        hydrateSession(sessionId, events, snapshot);
      } catch {
        if (isStale()) return;
        // Fresh session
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

    const unsubWorkspaceSwitched = sdk.events.subscribe('workspace.switched', () => {
      void client
        .getWorkspaceInfo()
        .then((info) => setWorkspaceInfo(info))
        .catch(() => {});
    });

    return () => {
      unsubPlanUpdated();
      unsubPlanApproved();
      unsubWorkspaceSwitched();
    };
  }, [client, refreshPlanAndMode, sdk, setSessionMode, setWorkspaceInfo]);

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
          currentEvents.length > 0 ? currentEvents[currentEvents.length - 1].seq : undefined;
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
      const wsInfo = await client.getWorkspaceInfo().catch(() => null);
      if (cancelled) return;
      if (wsInfo) setWorkspaceInfo(wsInfo);

      try {
        const [presets, summaries, perm] = await Promise.all([
          client.listPresets(),
          client.listSessionSummaries().catch(() => [] as SessionSummaryDto[]),
          client.getPermissionPreset(),
        ]);
        if (cancelled) return;
        const existing = summaries.map((s) => s.session_id);
        setPresets(presets);
        setSessions(existing);
        setSessionSummaries(summaries);
        setPermissionPreset(perm.preset);
        if (existing.length > 0) {
          await selectAndHydrate(existing[0]);
        } else {
          const created = await client.createSession({
            workspace_root: defaultSessionWorkspaceRoot(wsInfo),
          });
          if (cancelled) return;
          selectSeqRef.current += 1;
          seedSnapshotTracking(created.session_id);
          addSession(created.session_id);
          await selectAndHydrate(created.session_id);
          await refreshSummaries();
        }
      } catch {
        // Agent runtime unavailable
      }
    })();

    return () => {
      cancelled = true;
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
    setWorkspaceInfo,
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
    ],
  );

  // Desktop native menu 'new-session' command owned by agent-runtime plugin.
  useEffect(() => {
    const unsub = window.agistackDesktop?.onMenuCommand?.((cmd) => {
      if (cmd === 'new-session') {
        void handleNewSession();
      }
    });
    return () => {
      unsub?.();
    };
  }, [handleNewSession]);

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
    async (message: string, attachmentIds: string[] = []): Promise<void> => {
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
      addPendingInput(sid, {
        id: `pending-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        text: message,
        placement: 'turn',
        attachmentIds,
        createdAtMs: Date.now(),
      });
      wsRef.current?.send({
        type: 'send_message',
        session_id: sid,
        message,
        preset_id: selectedPresetId,
        attachment_ids: attachmentIds,
      });
    },
    [
      activeSessionId,
      addPendingInput,
      addSession,
      client,
      seedSnapshotTracking,
      selectedPresetId,
      setActiveSession,
      updateSessionTitle,
    ],
  );

  const handleSteer = useCallback(
    async (message: string): Promise<void> => {
      if (!activeSessionId) return;
      addPendingInput(activeSessionId, {
        id: `pending-steer-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
        text: message,
        placement: 'steering',
        attachmentIds: [],
        createdAtMs: Date.now(),
      });
      wsRef.current?.send({ type: 'steer', session_id: activeSessionId, message });
    },
    [activeSessionId, addPendingInput],
  );

  const handleCancel = useCallback(async (): Promise<void> => {
    if (!activeSessionId) return;
    wsRef.current?.send({ type: 'cancel', session_id: activeSessionId });
  }, [activeSessionId]);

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
      const toolName = approval?.tool_name ?? 'tool';
      markApprovalResolving(sid, callId, toolName, decision, text);
      try {
        await client.resolveApproval(sid, callId, {
          decision,
          text: text ?? null,
        });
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

  const handleReloadWorkspace = useCallback(async (): Promise<void> => {
    try {
      const res = await client.reloadWorkspaceExtensions();
      hostRuntime.notify(
        `Reloaded workspace: ${res.skills_count} skills, ${res.workflows_count} workflows, ${res.rules_count} project rules.`,
      );
    } catch (err) {
      hostRuntime.notify(`Workspace reload failed: ${String(err)}`);
    }
  }, [client, hostRuntime]);

  return useMemo(
    () => ({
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
      handleReloadWorkspace,
    }),
    [
      handleApprovePlan,
      handleCancel,
      handleChangeExecutionMode,
      handleChangePermissionPreset,
      handleDeleteSession,
      handleFork,
      handleNewSession,
      handleReloadWorkspace,
      handleRenameSession,
      handleResolveApproval,
      handleSendMessage,
      handleSteer,
      handleUpdateSessionMeta,
      selectAndHydrate,
    ],
  );
}
