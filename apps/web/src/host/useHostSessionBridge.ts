import { useCallback, useEffect, useRef } from 'react';
import { useShallow } from 'zustand/react/shallow';

import { AgiStackWsClient, apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';

export interface HostSessionBridgeArgs {
  onNotify: (msg: string) => void;
  onNavigateView: (viewId: string) => void;
  onOpenCommandPalette: () => void;
  onBootstrapHost: () => Promise<UiAssemblyDto | null>;
}

/**
 * Host 3-frame multiplexed WebSocket client and optional session hydration
 * bridge. When `agistack.agent-runtime` is enabled in the assembled UI, it
 * hydrates sessions and routes WS frames; when disabled, every call degrades
 * gracefully without crashing the Host shell.
 */
export function useHostSessionBridge({
  onNotify,
  onNavigateView,
  onOpenCommandPalette,
  onBootstrapHost,
}: HostSessionBridgeArgs) {
  const wsRef = useRef<AgiStackWsClient | null>(null);
  const bootstrapRef = useRef(onBootstrapHost);
  bootstrapRef.current = onBootstrapHost;

  const {
    health,
    wsConnected,
    sessions,
    activeSessionId,
    selectedPresetId,
    activeSnapshot,
    lastError,
    setHealth,
    setWsConnected,
    setSessions,
    setSessionSummaries,
    updateSessionTitle,
    removeSessionLocal,
    addSession,
    setActiveSession,
    setPresets,
    setPermissionPreset,
    setApprovals,
    setSessionMode,
    setSessionPlan,
    setSessionTodos,
    setSessionDeliverables,
    setSessionAttachments,
    hydrateSession,
    ingestWireFrame,
    clearError,
  } = useSessionStore(
    useShallow((s) => ({
      health: s.health,
      wsConnected: s.wsConnected,
      sessions: s.sessions,
      activeSessionId: s.activeSessionId,
      selectedPresetId: s.selectedPresetId,
      activeSnapshot: s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined,
      lastError: s.lastError,
      setHealth: s.setHealth,
      setWsConnected: s.setWsConnected,
      setSessions: s.setSessions,
      setSessionSummaries: s.setSessionSummaries,
      updateSessionTitle: s.updateSessionTitle,
      removeSessionLocal: s.removeSessionLocal,
      addSession: s.addSession,
      setActiveSession: s.setActiveSession,
      setPresets: s.setPresets,
      setPermissionPreset: s.setPermissionPreset,
      setApprovals: s.setApprovals,
      setSessionMode: s.setSessionMode,
      setSessionPlan: s.setSessionPlan,
      setSessionTodos: s.setSessionTodos,
      setSessionDeliverables: s.setSessionDeliverables,
      setSessionAttachments: s.setSessionAttachments,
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

  useEffect(() => {
    if (!activeSessionId || !activeSnapshot) return;
    void hydrateAuxState(activeSessionId);
  }, [
    activeSessionId,
    activeSnapshot?.event_count,
    activeSnapshot?.last_turn_end_reason,
    activeSnapshot?.pending_hitl_calls.length,
    hydrateAuxState,
  ]);

  useEffect(() => {
    const ws = new AgiStackWsClient(ingestWireFrame, setWsConnected);
    wsRef.current = ws;
    ws.connect();

    void (async () => {
      const [h, asm] = await Promise.all([
        apiClient.getHealth().catch(() => null),
        bootstrapRef.current().catch(() => null),
      ]);
      if (h) setHealth(h);

      const agentActive = asm?.active_plugins.includes('agistack.agent-runtime') ?? false;
      if (!agentActive) return;

      try {
        const [presets, existing, summaries, perm] = await Promise.all([
          apiClient.listPresets(),
          apiClient.listSessions(),
          apiClient.listSessionSummaries().catch(() => [] as SessionSummaryDto[]),
          apiClient.getPermissionPreset(),
        ]);
        setPresets(presets);
        setSessions(existing);
        setSessionSummaries(summaries);
        setPermissionPreset(perm.preset);
        if (existing.length > 0) {
          await selectAndHydrate(existing[0]);
        } else {
          const created = await apiClient.createSession();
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
    setWsConnected,
  ]);

  const handleNewSession = useCallback(async (): Promise<void> => {
    const created = await apiClient.createSession({ title: null, preset_id: selectedPresetId });
    addSession(created.session_id);
    await selectAndHydrate(created.session_id);
    await refreshSummaries();
    onNavigateView('agistack.agent-runtime:chat');
  }, [addSession, onNavigateView, refreshSummaries, selectAndHydrate, selectedPresetId]);

  useEffect(() => {
    const unsub = window.agistackDesktop?.onMenuCommand?.((cmd) => {
      if (cmd === 'new-session') {
        void handleNewSession();
      } else if (cmd === 'command-palette') {
        onOpenCommandPalette();
      }
    });
    return () => {
      unsub?.();
    };
  }, [handleNewSession, onOpenCommandPalette]);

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
      wsRef.current?.send({
        type: 'send_message',
        session_id: sid,
        message,
        preset_id: selectedPresetId,
        attachment_ids: attachmentIds,
      });
    },
    [activeSessionId, addSession, selectedPresetId, setActiveSession],
  );

  const handleSteer = useCallback(
    async (message: string): Promise<void> => {
      if (!activeSessionId) return;
      wsRef.current?.send({ type: 'steer', session_id: activeSessionId, message });
    },
    [activeSessionId],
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
      await apiClient.resolveApproval(activeSessionId, callId, {
        decision,
        text: text ?? null,
      });
      await hydrateAuxState(activeSessionId);
    },
    [activeSessionId, hydrateAuxState],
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
      const res = await apiClient.approveSessionPlan(activeSessionId, {
        approve,
        feedback: feedback ?? null,
      });
      setSessionPlan(activeSessionId, res.plan);
      if (approve) setSessionMode(activeSessionId, 'execute');
      await selectAndHydrate(activeSessionId);
    },
    [activeSessionId, selectAndHydrate, setSessionMode, setSessionPlan],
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
