import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  Brain,
  CalendarClock,
  Command,
  FileDiff,
  GitBranch,
  MessageSquare,
  PanelLeft,
  Search,
  Settings,
  SquarePen,
  Terminal,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ChangesDeliverablesPanel } from '@/components/ChangesDeliverablesPanel';
import { ChatWorkbench } from '@/components/ChatWorkbench';
import { CommandPalette, type CommandAction } from '@/components/CommandPalette';
import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { MemoryGraphPanel } from '@/components/MemoryGraphPanel';
import { ObservabilityPanel } from '@/components/ObservabilityPanel';
import { SchedulesPanel } from '@/components/SchedulesPanel';
import { SessionSidebarList } from '@/components/SessionSidebarList';
import { TeamBoardPanel } from '@/components/TeamBoardPanel';
import { TerminalWorkspacesPanel } from '@/components/TerminalWorkspacesPanel';
import { WorkspaceSwitcher } from '@/components/WorkspaceSwitcher';
import { apiClient, AgiStackWsClient } from '@/services/apiClient';
import { SlotHost } from '@/slots/SlotRegistry';
import { useSessionStore } from '@/stores/sessionStore';

import type { SessionSearchHitDto } from '@/generated/SessionSearchHitDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';

type ActiveTab =
  | 'chat'
  | 'changes'
  | 'terminal'
  | 'team'
  | 'memory'
  | 'schedules'
  | 'observability'
  | 'settings';

export function App(): React.JSX.Element {
  const [tab, setTab] = useState<ActiveTab>('chat');
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [searchQuery, setSearchQuery] = useState('');
  const [searchHits, setSearchHits] = useState<SessionSearchHitDto[]>([]);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const wsRef = useRef<AgiStackWsClient | null>(null);

  const {
    health,
    wsConnected,
    sessions,
    sessionSummaries,
    activeSessionId,
    selectedPresetId,
    activeSnapshot,
    activeMode,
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
      sessionSummaries: s.sessionSummaries,
      activeSessionId: s.activeSessionId,
      selectedPresetId: s.selectedPresetId,
      activeSnapshot: s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined,
      activeMode: s.activeSessionId ? (s.modeBySession[s.activeSessionId] ?? 'execute') : 'execute',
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
      // Optional metadata endpoint
    }
  }, [setSessionSummaries]);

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
    const onKeyDown = (e: KeyboardEvent): void => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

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
        const [h, presets, existing, summaries, perm] = await Promise.all([
          apiClient.getHealth(),
          apiClient.listPresets(),
          apiClient.listSessions(),
          apiClient.listSessionSummaries().catch(() => [] as SessionSummaryDto[]),
          apiClient.getPermissionPreset(),
        ]);
        setHealth(h);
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
    const created = await apiClient.createSession({
      title: null,
      preset_id: selectedPresetId,
    });
    addSession(created.session_id);
    await selectAndHydrate(created.session_id);
    await refreshSummaries();
    setTab('chat');
  }, [addSession, refreshSummaries, selectAndHydrate, selectedPresetId]);

  useEffect(() => {
    const unsub = window.agistackDesktop?.onMenuCommand?.((cmd) => {
      if (cmd === 'new-session') {
        void handleNewSession();
      } else if (cmd === 'command-palette') {
        setPaletteOpen(true);
      }
    });
    return () => {
      unsub?.();
    };
  }, [handleNewSession]);

  const handleRenameSession = async (sessionId: string, nextTitle: string): Promise<void> => {
    try {
      await apiClient.renameSession(sessionId, { title: nextTitle });
      updateSessionTitle(sessionId, nextTitle);
    } catch (err) {
      setNotice(`Rename failed: ${String(err)}`);
    }
  };

  const handleDeleteSession = async (sessionId: string): Promise<void> => {
    try {
      await apiClient.deleteSession(sessionId);
      const remaining = sessions.filter((id) => id !== sessionId);
      removeSessionLocal(sessionId);
      if (activeSessionId === sessionId && remaining.length > 0) {
        await selectAndHydrate(remaining[0]);
      }
    } catch (err) {
      setNotice(`Delete failed: ${String(err)}`);
    }
  };

  const handleReloadWorkspace = useCallback(async (): Promise<void> => {
    try {
      const res = await apiClient.reloadWorkspaceExtensions();
      setNotice(
        `Reloaded workspace: ${res.skills_count} skills, ${res.workflows_count} workflows, ${res.rules_count} project rules.`,
      );
      setTimeout(() => setNotice(null), 4000);
    } catch (err) {
      setNotice(`Workspace reload failed: ${String(err)}`);
    }
  }, []);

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

  const handleFork = useCallback(async (): Promise<void> => {
    if (!activeSessionId) return;
    const forked = await apiClient.forkSession(activeSessionId);
    addSession(forked.session_id);
    await selectAndHydrate(forked.session_id);
    await refreshSummaries();
  }, [activeSessionId, addSession, refreshSummaries, selectAndHydrate]);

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
      const updated = await apiClient.setSessionMode(activeSessionId, { mode });
      setSessionMode(activeSessionId, updated.mode);
    },
    [activeSessionId, setSessionMode],
  );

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

  const commandActions = useMemo<CommandAction[]>(() => {
    const actions: CommandAction[] = [
      {
        id: 'session-new',
        group: 'Session',
        label: 'New Session',
        keywords: 'create chat',
        run: () => void handleNewSession(),
      },
      {
        id: 'session-fork',
        group: 'Session',
        label: 'Fork Active Session',
        keywords: 'branch clone zero-copy',
        run: () => void handleFork(),
      },
      {
        id: 'mode-toggle',
        group: 'Mode',
        label:
          activeMode === 'plan'
            ? 'Switch to Execute Mode'
            : 'Switch to Plan Mode (Read-Only)',
        keywords: 'plan execute readonly',
        run: () => void handleChangeExecutionMode(activeMode === 'plan' ? 'execute' : 'plan'),
      },
      {
        id: 'workspace-reload',
        group: 'Workspace',
        label: 'Rescan Skills, Workflows & Project Rules',
        keywords: 'reload agents.md skill.md',
        run: () => void handleReloadWorkspace(),
      },
      {
        id: 'perm-readonly',
        group: 'Security',
        label: 'Set Permission Tier: Read Only',
        run: () => void handleChangePermissionPreset('read_only'),
      },
      {
        id: 'perm-write',
        group: 'Security',
        label: 'Set Permission Tier: Workspace Write',
        run: () => void handleChangePermissionPreset('workspace_write'),
      },
      {
        id: 'perm-full',
        group: 'Security',
        label: 'Set Permission Tier: Full Access',
        run: () => void handleChangePermissionPreset('full_access'),
      },
      { id: 'tab-chat', group: 'Navigate', label: 'Agent Workbench', run: () => setTab('chat') },
      {
        id: 'tab-changes',
        group: 'Navigate',
        label: 'Changes & Deliverables',
        run: () => setTab('changes'),
      },
      {
        id: 'tab-terminal',
        group: 'Navigate',
        label: 'Terminal & Workspaces',
        run: () => setTab('terminal'),
      },
      { id: 'tab-team', group: 'Navigate', label: 'Team DAG Board', run: () => setTab('team') },
      {
        id: 'tab-memory',
        group: 'Navigate',
        label: 'Memory & Graph',
        run: () => setTab('memory'),
      },
      {
        id: 'tab-schedules',
        group: 'Navigate',
        label: 'Schedules & Workflows',
        run: () => setTab('schedules'),
      },
      {
        id: 'tab-observability',
        group: 'Navigate',
        label: 'Observability & Audit Ledger',
        keywords: 'telemetry cache audit capabilities distill',
        run: () => setTab('observability'),
      },
      {
        id: 'tab-settings',
        group: 'Navigate',
        label: 'Skills, MCP & Settings',
        run: () => setTab('settings'),
      },
    ];
    for (const sid of sessions.slice(0, 20)) {
      const title = sessionSummaries[sid]?.title;
      actions.push({
        id: `switch-${sid}`,
        group: 'Switch Session',
        label: title ? `${title} (${sid})` : sid,
        keywords: sid,
        run: () => {
          void selectAndHydrate(sid);
          setTab('chat');
        },
      });
    }
    return actions;
  }, [
    activeMode,
    handleChangeExecutionMode,
    handleChangePermissionPreset,
    handleFork,
    handleNewSession,
    handleReloadWorkspace,
    selectAndHydrate,
    sessionSummaries,
    sessions,
  ]);

  const TAB_META: Record<Exclude<ActiveTab, 'chat'>, { title: string; badge: string }> = {
    changes: { title: 'Changes & Deliverables', badge: 'git diff · deliverables' },
    terminal: { title: 'Terminal & Workspaces', badge: 'pty · worktrees · execd' },
    team: { title: 'Team DAG Board', badge: 'multi-agent orchestration' },
    memory: { title: 'Memory & Graph', badge: 'hybrid vector · knowledge graph' },
    schedules: { title: 'Schedules & Workflows', badge: 'civil-time · yaml pipelines' },
    observability: { title: 'Observability & Audit', badge: 'telemetry · audit · capabilities' },
    settings: { title: 'Skills, MCP & Settings', badge: 'skills · mcp · live volatile' },
  };

  return (
    <div className={`app-shell ${sidebarOpen ? '' : 'sidebar-collapsed'}`}>
      <aside className="sidebar" aria-hidden={!sidebarOpen}>
        <div className="brand-header">
          <div className="brand-identity">
            <button
              type="button"
              className="btn ghost icon-only"
              onClick={() => setSidebarOpen(false)}
              aria-label="Collapse sidebar"
              title="Collapse sidebar"
            >
              <PanelLeft size={16} />
            </button>
            <span className="brand-title">AGI Stack</span>
          </div>
          <button
            type="button"
            className="btn ghost icon-only"
            onClick={() => void handleNewSession()}
            aria-label="New session"
            title="New session"
          >
            <SquarePen size={15} />
          </button>
        </div>

        <div className="sidebar-search">
          <Search size={13} className="sidebar-search-icon" />
          <input
            aria-label="Search sessions (FTS5)"
            className="text-input sidebar-search-input"
            placeholder="Search sessions..."
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
          />
        </div>

        <WorkspaceSwitcher
          onSwitched={(res) => {
            setNotice(
              `Switched workspace to ${res.current_root} (${res.skills_count} skills, ${res.workflows_count} workflows, ${res.rules_count} rules${res.lsp_active ? `, LSP: ${res.lsp_language ?? 'active'}` : ''}).`,
            );
            setTimeout(() => setNotice(null), 5000);
          }}
          onError={(msg) => setNotice(msg)}
        />

        <nav className="nav-group" aria-label="Primary navigation">
          {(
            [
              ['chat', 'Agent Workbench', MessageSquare],
              ['changes', 'Changes & Deliverables', FileDiff],
              ['terminal', 'Terminal & Workspaces', Terminal],
              ['team', 'Team DAG Board', GitBranch],
              ['memory', 'Memory & Graph', Brain],
              ['schedules', 'Schedules & Workflows', CalendarClock],
              ['observability', 'Observability & Audit', Activity],
              ['settings', 'Skills, MCP & Settings', Settings],
            ] as const
          ).map(([id, label, Icon]) => (
            <button
              key={id}
              type="button"
              className={`nav-btn ${tab === id ? 'active' : ''}`}
              onClick={() => setTab(id)}
            >
              <Icon size={15} />
              <span className="nav-btn-label">{label}</span>
            </button>
          ))}
        </nav>

        <div className="section-label">
          <span>Recents</span>
        </div>

        <SessionSidebarList
          sessions={sessions}
          sessionSummaries={sessionSummaries}
          activeSessionId={activeSessionId}
          searchQuery={searchQuery}
          searchHits={searchHits}
          onSelect={(sid) => {
            void selectAndHydrate(sid);
            setTab('chat');
          }}
          onRename={handleRenameSession}
          onDelete={handleDeleteSession}
        />

        <SlotHost
          name="sidebar.footer"
          props={{ health }}
          fallback={
            <div className="sidebar-footer">
              <span className="sidebar-footer-status">
                <span className={`status-dot ${wsConnected ? 'ok' : 'err'}`} />
                {health?.profile ?? (wsConnected ? 'live' : 'offline')}
              </span>
              <span className="mono">
                v{health?.version ?? '0.2.0'} · {health?.active_seams.length ?? 0} seams
              </span>
            </div>
          }
        />
      </aside>

      <main className="main-pane">
        {notice && (
          <div className="notice-strip" role="status">
            <span>{notice}</span>
            <button type="button" className="btn ghost sm" onClick={() => setNotice(null)}>
              Close
            </button>
          </div>
        )}

        {lastError && (
          <div className="error-strip" role="status">
            <span>{lastError}</span>
            <button type="button" className="btn sm" onClick={clearError}>
              Dismiss
            </button>
          </div>
        )}

        {tab !== 'chat' && (
          <header className="topbar">
            <div className="topbar-left">
              {!sidebarOpen && (
                <button
                  type="button"
                  className="btn ghost icon-only"
                  onClick={() => setSidebarOpen(true)}
                  aria-label="Open sidebar"
                  title="Open sidebar"
                >
                  <PanelLeft size={16} />
                </button>
              )}
              <span className="topbar-title">{TAB_META[tab].title}</span>
              {activeSessionId && <span className="session-chip">{activeSessionId}</span>}
              <span className="pill">{TAB_META[tab].badge}</span>
            </div>
            <div className="topbar-right">
              <button
                type="button"
                className="btn ghost sm"
                disabled={!activeSessionId}
                onClick={() => void handleFork()}
                title="Zero-copy fork current session"
              >
                Fork
              </button>
              {activeSessionId && (
                <a
                  className="btn ghost sm"
                  href={apiClient.exportSessionUrl(activeSessionId, 'md')}
                  download={`${activeSessionId}.md`}
                  title="Export session transcript as Markdown"
                >
                  MD
                </a>
              )}
              <button
                type="button"
                className="btn ghost sm"
                onClick={() => setPaletteOpen(true)}
                title="Open Command Palette (Cmd/Ctrl+K)"
              >
                <Command size={12} />K
              </button>
            </div>
          </header>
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
            onSelectSession={(sid) => void selectAndHydrate(sid)}
            onReloadWorkspace={() => void handleReloadWorkspace()}
            onOpenCommandPalette={() => setPaletteOpen(true)}
            sidebarOpen={sidebarOpen}
            onToggleSidebar={() => setSidebarOpen((open) => !open)}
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

        {tab === 'observability' && (
          <div className="workspace-body">
            <ObservabilityPanel />
          </div>
        )}

        {tab === 'settings' && (
          <div className="workspace-body">
            <McpSettingsPanel />
          </div>
        )}
      </main>

      <CommandPalette
        open={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        actions={commandActions}
      />
    </div>
  );
}
