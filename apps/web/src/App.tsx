import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Brain,
  CalendarClock,
  GitBranch,
  MessageSquare,
  Plus,
  Settings,
  Wifi,
  WifiOff,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ChatWorkbench } from '@/components/ChatWorkbench';
import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { MemoryGraphPanel } from '@/components/MemoryGraphPanel';
import { SchedulesPanel } from '@/components/SchedulesPanel';
import { TeamBoardPanel } from '@/components/TeamBoardPanel';
import { apiClient, AgiStackWsClient } from '@/services/apiClient';
import { SlotHost } from '@/slots/SlotRegistry';
import { useSessionStore } from '@/stores/sessionStore';

type ActiveTab = 'chat' | 'team' | 'memory' | 'schedules' | 'settings';

export function App(): React.JSX.Element {
  const [tab, setTab] = useState<ActiveTab>('chat');
  const wsRef = useRef<AgiStackWsClient | null>(null);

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
    addSession,
    setActiveSession,
    setPresets,
    setPermissionPreset,
    setApprovals,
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
      addSession: s.addSession,
      setActiveSession: s.setActiveSession,
      setPresets: s.setPresets,
      setPermissionPreset: s.setPermissionPreset,
      setApprovals: s.setApprovals,
      hydrateSession: s.hydrateSession,
      ingestWireFrame: s.ingestWireFrame,
      clearError: s.clearError,
    })),
  );

  const selectAndHydrate = useCallback(
    async (sessionId: string) => {
      setActiveSession(sessionId);
      wsRef.current?.send({ type: 'subscribe', session_id: sessionId });
      try {
        const [events, snapshot, approvals] = await Promise.all([
          apiClient.getEvents(sessionId),
          apiClient.getSnapshot(sessionId),
          apiClient.listApprovals(sessionId),
        ]);
        hydrateSession(sessionId, events, snapshot);
        setApprovals(sessionId, approvals);
      } catch {
        // Fresh session with no persisted events yet
      }
    },
    [hydrateSession, setActiveSession, setApprovals],
  );

  useEffect(() => {
    if (!activeSessionId) return;
    if (
      activeSnapshot?.last_turn_end_reason === 'awaiting_human' ||
      (activeSnapshot?.pending_hitl_calls.length ?? 0) > 0
    ) {
      void apiClient
        .listApprovals(activeSessionId)
        .then((items) => setApprovals(activeSessionId, items))
        .catch(() => {});
    }
  }, [activeSessionId, activeSnapshot?.last_turn_end_reason, activeSnapshot?.pending_hitl_calls.length, setApprovals]);

  useEffect(() => {
    const ws = new AgiStackWsClient(ingestWireFrame, setWsConnected);
    wsRef.current = ws;
    ws.connect();

    void (async () => {
      try {
        const [h, presets, existing, perm] = await Promise.all([
          apiClient.getHealth(),
          apiClient.listPresets(),
          apiClient.listSessions(),
          apiClient.getPermissionPreset(),
        ]);
        setHealth(h);
        setPresets(presets);
        setSessions(existing);
        setPermissionPreset(perm.preset);
        if (existing.length > 0) {
          await selectAndHydrate(existing[0]);
        } else {
          const created = await apiClient.createSession();
          addSession(created.session_id);
          await selectAndHydrate(created.session_id);
        }
      } catch {
        // Offline / host starting
      }
    })();

    return () => {
      ws.close();
      wsRef.current = null;
    };
  }, [
    addSession,
    ingestWireFrame,
    selectAndHydrate,
    setHealth,
    setPermissionPreset,
    setPresets,
    setSessions,
    setWsConnected,
  ]);

  const handleNewSession = async (): Promise<void> => {
    const created = await apiClient.createSession({
      title: null,
      preset_id: selectedPresetId,
    });
    addSession(created.session_id);
    await selectAndHydrate(created.session_id);
    setTab('chat');
  };

  const handleSend = (message: string): void => {
    if (!activeSessionId) return;
    wsRef.current?.send({
      type: 'send_message',
      session_id: activeSessionId,
      message,
      preset_id: selectedPresetId,
    });
  };

  const handleSteer = (message: string): void => {
    if (!activeSessionId) return;
    wsRef.current?.send({
      type: 'steer',
      session_id: activeSessionId,
      message,
    });
  };

  const handleCancel = (): void => {
    if (!activeSessionId) return;
    wsRef.current?.send({
      type: 'cancel',
      session_id: activeSessionId,
    });
  };

  const handleFork = async (): Promise<void> => {
    if (!activeSessionId) return;
    const forked = await apiClient.forkSession(activeSessionId);
    addSession(forked.session_id);
    await selectAndHydrate(forked.session_id);
  };

  const handleResolveApproval = async (
    callId: string,
    decision: string,
    text?: string,
  ): Promise<void> => {
    if (!activeSessionId) return;
    await apiClient.resolveApproval(activeSessionId, callId, {
      decision,
      text: text ?? null,
    });
    const remaining = await apiClient.listApprovals(activeSessionId);
    setApprovals(activeSessionId, remaining);
  };

  const handleChangePermissionPreset = async (preset: string): Promise<void> => {
    const updated = await apiClient.setPermissionPreset({ preset });
    setPermissionPreset(updated.preset);
  };

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand-header">
          <span className="brand-title">AGI Stack</span>
          <span className={wsConnected ? 'pill ok' : 'pill err'}>
            {wsConnected ? <Wifi size={11} /> : <WifiOff size={11} />}
            {health?.profile ?? (wsConnected ? 'live' : 'offline')}
          </span>
        </div>

        <nav className="nav-group" aria-label="Primary navigation">
          <button
            type="button"
            className={`nav-btn ${tab === 'chat' ? 'active' : ''}`}
            onClick={() => setTab('chat')}
          >
            <MessageSquare size={15} />
            Agent Workbench
          </button>
          <button
            type="button"
            className={`nav-btn ${tab === 'team' ? 'active' : ''}`}
            onClick={() => setTab('team')}
          >
            <GitBranch size={15} />
            Team DAG Board
          </button>
          <button
            type="button"
            className={`nav-btn ${tab === 'memory' ? 'active' : ''}`}
            onClick={() => setTab('memory')}
          >
            <Brain size={15} />
            Memory &amp; Graph
          </button>
          <button
            type="button"
            className={`nav-btn ${tab === 'schedules' ? 'active' : ''}`}
            onClick={() => setTab('schedules')}
          >
            <CalendarClock size={15} />
            Schedules
          </button>
          <button
            type="button"
            className={`nav-btn ${tab === 'settings' ? 'active' : ''}`}
            onClick={() => setTab('settings')}
          >
            <Settings size={15} />
            MCP &amp; Settings
          </button>
        </nav>

        <div className="section-label">
          <span>Sessions</span>
          <button
            type="button"
            className="btn"
            style={{ padding: '2px 7px', fontSize: 11 }}
            onClick={() => void handleNewSession()}
          >
            <Plus size={12} />
            New
          </button>
        </div>

        <div className="session-list">
          {sessions.map((sid) => (
            <button
              key={sid}
              type="button"
              className={`session-item ${sid === activeSessionId ? 'active' : ''}`}
              onClick={() => {
                void selectAndHydrate(sid);
                setTab('chat');
              }}
            >
              <span className="mono" style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>
                {sid}
              </span>
            </button>
          ))}
        </div>

        <SlotHost
          name="sidebar.footer"
          props={{ health }}
          fallback={
            <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', padding: '0 8px' }}>
              v{health?.version ?? '0.2.0'} · {health?.active_seams.length ?? 0} seams
            </div>
          }
        />
      </aside>

      <main className="main-pane">
        {lastError && (
          <div
            style={{
              padding: '8px 20px',
              background: 'var(--danger-soft)',
              borderBottom: '1px solid rgba(239, 68, 68, 0.35)',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
            }}
          >
            <span style={{ color: '#fca5a5' }}>{lastError}</span>
            <button type="button" className="btn" onClick={clearError}>
              Dismiss
            </button>
          </div>
        )}

        {tab === 'chat' && (
          <ChatWorkbench
            onSend={handleSend}
            onSteer={handleSteer}
            onCancel={handleCancel}
            onFork={() => void handleFork()}
            onResolveApproval={(callId, decision, text) =>
              void handleResolveApproval(callId, decision, text)
            }
            onChangePermissionPreset={(preset) => void handleChangePermissionPreset(preset)}
          />
        )}

        {tab === 'team' && (
          <div className="workspace-body">
            <TeamBoardPanel tasks={activeSnapshot?.team_tasks ?? []} />
          </div>
        )}

        {tab === 'memory' && (
          <div className="workspace-body">
            <MemoryGraphPanel />
          </div>
        )}

        {tab === 'schedules' && (
          <div className="workspace-body">
            <SchedulesPanel />
          </div>
        )}

        {tab === 'settings' && (
          <div className="workspace-body">
            <McpSettingsPanel />
          </div>
        )}
      </main>
    </div>
  );
}
