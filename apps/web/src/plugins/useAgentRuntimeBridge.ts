import { useCallback, useEffect, useRef } from 'react';
import { useShallow } from 'zustand/react/shallow';

import type { HostSessionBridgeArgs, HostSessionBridgeState } from '@/host/PluginUiSdk';
import { AgiStackWsClient, apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { UpdateSessionMetaRequest } from '@/generated/UpdateSessionMetaRequest';

/**
 * Packaged `agistack.agent-runtime` frontend plugin bridge: manages the 3-frame
 * multiplexed WebSocket client, reconnect delta catch-up (`Subscribe { after_seq }`),
 * and session hydration. Degrades gracefully when `agistack.agent-runtime` is disabled.
 */
export function useAgentRuntimeBridge({
  onNotify,
  onNavigateView,
  onOpenCommandPalette,
  onOpenSettings,
  onBootstrapHost,
}: HostSessionBridgeArgs): HostSessionBridgeState {
  const wsRef = useRef<AgiStackWsClient | null>(null);
  const bootstrapRef = useRef(onBootstrapHost);
  bootstrapRef.current = onBootstrapHost;

  const {
    health,
    wsConnected,
    workspaceInfo,
    sessions,
    activeSessionId,
    selectedPresetId,
    activeSnapshot,
    lastError,
    setHealth,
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
    clearError,
  } = useSessionStore(
    useShallow((s) => ({
      health: s.health,
      wsConnected: s.wsConnected,
      workspaceInfo: s.workspaceInfo,
      sessions: s.sessions,
      activeSessionId: s.activeSessionId,
      selectedPresetId: s.selectedPresetId,
      activeSnapshot: s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined,
      lastError: s.lastError,
      setHealth: s.setHealth,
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
      clearError: s.clearError,
    })),
  );

  const refreshSummaries = useCallback(async () => {
    try {
      const meta = await apiClient.listSessionSummaries();
      setSessionSummaries(meta);
    } catch {
      // Optional when agent-runtime plugin is disabled
    }
  }, [setSessionSummaries]);

  const hydrateAuxState = useCallback(
    async (sessionId: string) => {
      const [approvals, modeDto, plan, todos, deliverables, attachments] = await Promise.all([
        apiClient.listApprovals(sessionId).catch(() => null),
        apiClient.getSessionMode(sessionId).catch(() => null),
        apiClient.getSessionPlan(sessionId).catch(() => null),
        apiClient.listSessionTodos(sessionId).catch(() => null),
        apiClient.listSessionDeliverables(sessionId).catch(() => null),
        apiClient.listSessionAttachments(sessionId).catch(() => null),
      ]);
      if (approvals) setApprovals(sessionId, approvals);
      if (modeDto) setSessionMode(sessionId, modeDto.mode);
      if (plan !== undefined) setSessionPlan(sessionId, plan);
      if (todos) setSessionTodos(sessionId, todos);
      if (deliverables) setSessionDeliverables(sessionId, deliverables);
      if (attachments) setSessionAttachments(sessionId, attachments);
    },
    [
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
      setActiveSession(sessionId);
      wsRef.current?.send({ type: 'subscribe', session_id: sessionId });
      try {
        const [events, snapshot] = await Promise.all([
          apiClient.getEvents(sessionId),
          apiClient.getSnapshot(sessionId),
        ]);
        hydrateSession(sessionId, events, snapshot);
      } catch {
        // Fresh session
      }
      await hydrateAuxState(sessionId);
    },
    [hydrateAuxState, hydrateSession, setActiveSession],
  );

  const completedToolCount = activeSnapshot
    ? activeSnapshot.tool_cards.filter((c) => c.status !== 'running').length
    : 0;
  const lastTurnEndReason = activeSnapshot?.last_turn_end_reason ?? null;
  const pendingHitlCount = activeSnapshot?.pending_hitl_calls.length ?? 0;

  useEffect(() => {
    if (!activeSessionId || !activeSnapshot) return;
    if (completedToolCount === 0 && lastTurnEndReason === null && pendingHitlCount === 0) {
      return;
    }
    const timer = setTimeout(() => {
      void hydrateAuxState(activeSessionId);
      if (lastTurnEndReason !== null) {
        void refreshSummaries();
      }
    }, 120);
    return () => clearTimeout(timer);
    // Intentionally keyed on state transitions (tool completions, HITL changes, turn end)
    // rather than raw event_count to prevent 6-GET bursts on every event tick.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    activeSessionId,
    completedToolCount,
    lastTurnEndReason,
    pendingHitlCount,
    hydrateAuxState,
    refreshSummaries,
  ]);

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

  useEffect(() => {
    const ws = new AgiStackWsClient(ingestWireFrame, setWsConnected);
    wsRef.current = ws;
    ws.connect();

    void (async () => {
      const [h, asm, wsInfo] = await Promise.all([
        apiClient.getHealth().catch(() => null),
        bootstrapRef.current().catch(() => null),
        apiClient.getWorkspaceInfo().catch(() => null),
      ]);
      if (h) setHealth(h);
      if (wsInfo) setWorkspaceInfo(wsInfo);

      const agentActive = asm?.active_plugins.includes('agistack.agent-runtime') ?? false;
      if (!agentActive) return;

      try {
        const [presets, summaries, perm] = await Promise.all([
          apiClient.listPresets(),
          apiClient.listSessionSummaries().catch(() => [] as SessionSummaryDto[]),
          apiClient.getPermissionPreset(),
        ]);
        const existing = summaries.map((s) => s.session_id);
        setPresets(presets);
        setSessions(existing);
        setSessionSummaries(summaries);
        setPermissionPreset(perm.preset);
        if (existing.length > 0) {
          await selectAndHydrate(existing[0]);
        } else {
          const created = await apiClient.createSession({
            workspace_root: wsInfo?.current_root ?? null,
          });
          addSession(created.session_id);
          await selectAndHydrate(created.session_id);
          await refreshSummaries();
        }
      } catch {
        // Agent runtime unavailable
      }
    })();

    return () => {
      ws.close();
      wsRef.current = null;
    };
  }, [
    addSession,
    ingestWireFrame,
    refreshSummaries,
    selectAndHydrate,
    setHealth,
    setPermissionPreset,
    setPresets,
    setSessionSummaries,
    setSessions,
    setWorkspaceInfo,
    setWsConnected,
  ]);

  const handleNewSession = useCallback(
    async (workspaceRoot?: string): Promise<void> => {
      const effectiveRoot = workspaceRoot ?? workspaceInfo?.current_root ?? null;
      const created = await apiClient.createSession({
        title: null,
        preset_id: selectedPresetId,
        workspace_root: effectiveRoot,
      });
      addSession(created.session_id);
      await selectAndHydrate(created.session_id);
      await refreshSummaries();
      onNavigateView('agistack.agent-runtime:chat');
    },
    [
      addSession,
      onNavigateView,
      refreshSummaries,
      selectAndHydrate,
      selectedPresetId,
      workspaceInfo?.current_root,
    ],
  );

  useEffect(() => {
    const unsub = window.agistackDesktop?.onMenuCommand?.((cmd) => {
      if (cmd === 'new-session') {
        void handleNewSession();
      } else if (cmd === 'command-palette') {
        onOpenCommandPalette();
      } else if (cmd === 'open-settings') {
        onOpenSettings?.();
      }
    });
    return () => {
      unsub?.();
    };
  }, [handleNewSession, onOpenCommandPalette, onOpenSettings]);

  const handleRenameSession = useCallback(
    async (sessionId: string, title: string): Promise<void> => {
      try {
        await apiClient.renameSession(sessionId, { title });
        updateSessionTitle(sessionId, title);
      } catch (err) {
        onNotify(`Rename failed: ${String(err)}`);
      }
    },
    [onNotify, updateSessionTitle],
  );

  const handleUpdateSessionMeta = useCallback(
    async (sessionId: string, update: Partial<UpdateSessionMetaRequest>): Promise<void> => {
      try {
        await apiClient.updateSessionMeta(sessionId, update);
        updateSessionMetaLocal(sessionId, update);
      } catch (err) {
        onNotify(`Update session metadata failed: ${String(err)}`);
      }
    },
    [onNotify, updateSessionMetaLocal],
  );

  const handleDeleteSession = useCallback(
    async (sessionId: string): Promise<void> => {
      try {
        await apiClient.deleteSession(sessionId);
        const remaining = sessions.filter((id) => id !== sessionId);
        removeSessionLocal(sessionId);
        if (activeSessionId === sessionId && remaining.length > 0) {
          await selectAndHydrate(remaining[0]);
        }
      } catch (err) {
        onNotify(`Delete failed: ${String(err)}`);
      }
    },
    [activeSessionId, onNotify, removeSessionLocal, selectAndHydrate, sessions],
  );

  const handleSendMessage = useCallback(
    async (message: string, attachmentIds: string[] = []): Promise<void> => {
      let sid = activeSessionId;
      if (!sid) {
        const created = await apiClient.createSession();
        sid = created.session_id;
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
    const forked = await apiClient.forkSession(activeSessionId);
    addSession(forked.session_id);
    await selectAndHydrate(forked.session_id);
    await refreshSummaries();
  }, [activeSessionId, addSession, refreshSummaries, selectAndHydrate]);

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
        await apiClient.resolveApproval(sid, callId, {
          decision,
          text: text ?? null,
        });
      } catch (err) {
        clearApprovalResolving(sid, callId);
        onNotify(`Failed to resolve approval: ${String(err)}`);
      } finally {
        await hydrateAuxState(sid);
        void refreshSummaries();
      }
    },
    [
      activeSessionId,
      clearApprovalResolving,
      hydrateAuxState,
      markApprovalResolving,
      onNotify,
      refreshSummaries,
    ],
  );

  const handleChangePermissionPreset = useCallback(
    async (preset: string): Promise<void> => {
      const updated = await apiClient.setPermissionPreset({ preset });
      setPermissionPreset(updated.preset);
    },
    [setPermissionPreset],
  );

  const handleChangeExecutionMode = useCallback(
    async (mode: 'execute' | 'plan'): Promise<void> => {
      if (!activeSessionId) return;
      const res = await apiClient.setSessionMode(activeSessionId, { mode });
      setSessionMode(activeSessionId, res.mode);
    },
    [activeSessionId, setSessionMode],
  );

  const handleApprovePlan = useCallback(
    async (approve: boolean, feedback?: string): Promise<void> => {
      if (!activeSessionId) return;
      const sid = activeSessionId;
      try {
        const res = await apiClient.approveSessionPlan(sid, {
          approve,
          feedback: feedback ?? null,
        });
        setSessionPlan(sid, res.plan);
        if (approve) setSessionMode(sid, 'execute');
        await selectAndHydrate(sid);
        void refreshSummaries();
      } catch (err) {
        onNotify(`Plan approval failed: ${String(err)}`);
      }
    },
    [activeSessionId, onNotify, refreshSummaries, selectAndHydrate, setSessionMode, setSessionPlan],
  );

  const handleReloadWorkspace = useCallback(async (): Promise<void> => {
    try {
      const res = await apiClient.reloadWorkspaceExtensions();
      onNotify(
        `Reloaded workspace: ${res.skills_count} skills, ${res.workflows_count} workflows, ${res.rules_count} project rules.`,
      );
    } catch (err) {
      onNotify(`Workspace reload failed: ${String(err)}`);
    }
  }, [onNotify]);

  return {
    health,
    wsConnected,
    activeSessionId,
    lastError,
    clearError,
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
  };
}
