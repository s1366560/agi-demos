import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Brain,
  CalendarClock,
  FileDiff,
  GitBranch,
  MessageSquare,
  Plus,
  Search,
  Settings,
  Terminal,
  Wifi,
  WifiOff,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ChangesDeliverablesPanel } from '@/components/ChangesDeliverablesPanel';
import { ChatWorkbench } from '@/components/ChatWorkbench';
import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { MemoryGraphPanel } from '@/components/MemoryGraphPanel';
import { SchedulesPanel } from '@/components/SchedulesPanel';
import { TeamBoardPanel } from '@/components/TeamBoardPanel';
import { TerminalWorkspacesPanel } from '@/components/TerminalWorkspacesPanel';
import { apiClient, AgiStackWsClient } from '@/services/apiClient';
import { SlotHost } from '@/slots/SlotRegistry';
import { useSessionStore } from '@/stores/sessionStore';

import type { SessionSearchHitDto } from '@/generated/SessionSearchHitDto';

type ActiveTab = 'chat' | 'changes' | 'terminal' | 'team' | 'memory' | 'schedules' | 'settings';

export function App(): React.JSX.Element {
  const [tab, setTab] = useState<ActiveTab>('chat');
  const [searchQuery, setSearchQuery] = useState('');
  const [searchHits, setSearchHits] = useState<SessionSearchHitDto[]>([]);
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

  const hydrateAuxState = useCallback(
    async (sessionId: string) => {
      try {
        const [approvals, modeDto, plan, todos, deliverables, attachments] = await Promise.all([
          apiClient.listApprovals(sessionId),
          apiClient.getSessionMode(sessionId),
          apiClient.getSessionPlan(sessionId),
          apiClient.listSessionTodos(sessionId),
          apiClient.listSessionDeliverables(sessionId),
          apiClient.listSessionAttachments(sessionId),
        ]);
        setApprovals(sessionId, approvals);
        setSessionMode(sessionId, modeDto.mode);
        setSessionPlan(sessionId, plan);
        setSessionTodos(sessionId, todos);
        setSessionDeliverables(sessionId, deliverables);
        setSessionAttachments(sessionId, attachments);
      } catch {
        // Optional auxiliary metadata for brand-new or offline sessions
      }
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
        // Fresh session with no persisted events yet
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
    const trimmed = searchQuery.trim();
    if (!trimmed) {
      setSearchHits([]);
      return;
    }
    const timer = setTimeout(() => {
      void apiClient
        .searchSessions(trimmed, 12)
        .then(setSearchHits)
        .catch(() => setSearchHits([]));
    }, 180);
    return () => clearTimeout(timer);
  }, [searchQuery]);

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

  const handleSend = (message: string, attachmentIds?: string[]): void => {
    if (!activeSessionId) return;
    wsRef.current?.send({
      type: 'send_message',
      session_id: activeSessionId,
      message,
      preset_id: selectedPresetId,
      attachment_ids: attachmentIds ?? [],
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
    await hydrateAuxState(activeSessionId);
  };

  const handleChangePermissionPreset = async (preset: string): Promise<void> => {
    const updated = await apiClient.setPermissionPreset({ preset });
    setPermissionPreset(updated.preset);
  };

  const handleChangeExecutionMode = async (mode: 'execute' | 'plan'): Promise<void> => {
    if (!activeSessionId) return;
    const updated = await apiClient.setSessionMode(activeSessionId, { mode });
    setSessionMode(activeSessionId, updated.mode);
  };

  const handleApprovePlan = async (approve: boolean, feedback?: string): Promise<void> => {
    if (!activeSessionId) return;
    const res = await apiClient.approveSessionPlan(activeSessionId, {
      approve,
      feedback: feedback ?? null,
    });
    setSessionPlan(activeSessionId, res.plan);
    if (approve) {
      setSessionMode(activeSessionId, 'execute');
    }
    await selectAndHydrate(activeSessionId);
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
            className={`nav-btn ${tab === 'changes' ? 'active' : ''}`}
            onClick={() => setTab('changes')}
          >
            <FileDiff size={15} />
            Changes &amp; Deliverables
          </button>
          <button
            type="button"
            className={`nav-btn ${tab === 'terminal' ? 'active' : ''}`}
            onClick={() => setTab('terminal')}
          >
            <Terminal size={15} />
            Terminal &amp; Workspaces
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
            Schedules &amp; Workflows
          </button>
          <button
            type="button"
            className={`nav-btn ${tab === 'settings' ? 'active' : ''}`}
            onClick={() => setTab('settings')}
          >
            <Settings size={15} />
            Skills, MCP &amp; Settings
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

        <div style={{ position: 'relative', padding: '0 4px' }}>
          <Search
            size={12}
            style={{
              position: 'absolute',
              left: 12,
              top: 10,
              color: 'var(--text-muted)',
              pointerEvents: 'none',
            }}
          />
          <input
            aria-label="Search sessions (FTS5)"
            className="text-input"
            style={{ width: '100%', paddingLeft: 28, fontSize: 12 }}
            placeholder="Search sessions..."
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
          />
        </div>

        <div className="session-list">
          {searchQuery.trim() ? (
            searchHits.length === 0 ? (
              <div style={{ padding: '6px 10px', fontSize: 12, color: 'var(--text-muted)' }}>
                No FTS matches
              </div>
            ) : (
              searchHits.map((hit, idx) => (
                <button
                  key={`${hit.session_id}-${hit.seq}-${idx}`}
                  type="button"
                  className={`session-item ${hit.session_id === activeSessionId ? 'active' : ''}`}
                  style={{ flexDirection: 'column', alignItems: 'flex-start', gap: 2 }}
                  onClick={() => {
                    void selectAndHydrate(hit.session_id);
                    setTab('chat');
                  }}
                >
                  <span className="mono" style={{ fontSize: 11 }}>
                    {hit.session_id} #{hit.seq}
                  </span>
                  <span style={{ fontSize: 11, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', maxWidth: '100%' }}>
                    {hit.snippet}
                  </span>
                </button>
              ))
            )
          ) : (
            sessions.map((sid) => (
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
            ))
          )}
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
            onChangeExecutionMode={(mode) => void handleChangeExecutionMode(mode)}
            onApprovePlan={(approve, feedback) => void handleApprovePlan(approve, feedback)}
          />
        )}

        {tab === 'changes' && (
          <div className="workspace-body">
            <ChangesDeliverablesPanel />
          </div>
        )}

        {tab === 'terminal' && (
          <div className="workspace-body">
            <TerminalWorkspacesPanel />
          </div>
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
