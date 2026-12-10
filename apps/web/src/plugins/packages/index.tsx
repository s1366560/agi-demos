import React, { useEffect, useState } from 'react';
import { Search, SquarePen } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ChangesDeliverablesPanel } from '@/components/ChangesDeliverablesPanel';
import { ChatWorkbench } from '@/components/ChatWorkbench';
import { McpSettingsPanel } from '@/components/McpSettingsPanel';
import { MemoryGraphPanel } from '@/components/MemoryGraphPanel';
import { ObservabilityPanel } from '@/components/ObservabilityPanel';
import { SchedulesPanel } from '@/components/SchedulesPanel';
import { SessionSidebarList } from '@/components/SessionSidebarList';
import { TeamBoardPanel } from '@/components/TeamBoardPanel';
import { TerminalWorkspacesPanel } from '@/components/TerminalWorkspacesPanel';
import { WorkspaceSwitcher } from '@/components/WorkspaceSwitcher';
import {
  clientPluginRegistry,
  type ClientPluginViewProps,
  type PluginSettingsActionProps,
} from '@/host/PluginUiSdk';
import { apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

import type { SessionSearchHitDto } from '@/generated/SessionSearchHitDto';

function AgentChatPluginView({ host }: ClientPluginViewProps): React.JSX.Element {
  return (
    <ChatWorkbench
      onSend={(msg, attachments) => void host.onSendMessage(msg, attachments)}
      onSteer={(msg) => void host.onSteer(msg)}
      onCancel={() => void host.onCancel()}
      onFork={() => void host.onFork()}
      onResolveApproval={(callId, decision, text) =>
        void host.onResolveApproval(callId, decision, text)
      }
      onChangePermissionPreset={(preset) => void host.onChangePermissionPreset(preset)}
      onChangeExecutionMode={(mode) => void host.onChangeExecutionMode(mode)}
      onApprovePlan={(approve, feedback) => void host.onApprovePlan(approve, feedback)}
      onSelectSession={(sid) => void host.onSelectSession(sid)}
      onReloadWorkspace={() => void host.onReloadWorkspace()}
      onOpenCommandPalette={host.onOpenCommandPalette}
      sidebarOpen={host.sidebarOpen}
      onToggleSidebar={host.onToggleSidebar}
    />
  );
}

function DeliverablesChangesPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <ChangesDeliverablesPanel />
    </div>
  );
}

function DevWorkspaceTerminalPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <TerminalWorkspacesPanel />
    </div>
  );
}

function SubagentTeamPluginView(): React.JSX.Element {
  const activeSnapshot = useSessionStore(
    useShallow((s) => (s.activeSessionId ? s.snapshotsBySession[s.activeSessionId] : undefined)),
  );
  return (
    <div className="workspace-body">
      <TeamBoardPanel tasks={activeSnapshot?.team_tasks ?? []} />
    </div>
  );
}

function MemoryGraphPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <MemoryGraphPanel />
    </div>
  );
}

function OrchestrationSchedulesPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <SchedulesPanel />
    </div>
  );
}

function McpServersPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <McpSettingsPanel />
    </div>
  );
}

function ObservabilityPluginView(): React.JSX.Element {
  return (
    <div className="workspace-body">
      <ObservabilityPanel />
    </div>
  );
}

function DevWorkspaceSidebarWidget({ host }: ClientPluginViewProps): React.JSX.Element {
  return (
    <WorkspaceSwitcher
      onSwitched={(res) => {
        host.onNotify(
          `Switched workspace to ${res.current_root} (${res.skills_count} skills, ${res.workflows_count} workflows, ${res.rules_count} rules${res.lsp_active ? `, LSP: ${res.lsp_language ?? 'active'}` : ''}).`,
        );
      }}
      onError={(msg) => host.onNotify(msg)}
    />
  );
}

function AgentSessionsSidebarWidget({ host }: ClientPluginViewProps): React.JSX.Element {
  const [searchQuery, setSearchQuery] = useState('');
  const [searchHits, setSearchHits] = useState<SessionSearchHitDto[]>([]);

  const { sessions, sessionSummaries, activeSessionId } = useSessionStore(
    useShallow((s) => ({
      sessions: s.sessions,
      sessionSummaries: s.sessionSummaries,
      activeSessionId: s.activeSessionId,
    })),
  );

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

  return (
    <div style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0 }}>
      <div
        className="section-label"
        style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}
      >
        <span>Sessions</span>
        <button
          type="button"
          className="btn ghost icon-only"
          aria-label="New session"
          title="New session"
          onClick={() => void host.onNewSession()}
        >
          <SquarePen size={13} />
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
      <SessionSidebarList
        sessions={sessions}
        sessionSummaries={sessionSummaries}
        activeSessionId={activeSessionId}
        searchQuery={searchQuery}
        searchHits={searchHits}
        onSelect={(sid) => {
          void host.onSelectSession(sid);
          host.onNavigateView('agistack.agent-runtime:chat');
        }}
        onRename={host.onRenameSession}
        onDelete={host.onDeleteSession}
      />
    </div>
  );
}

function LlmRouterSettingsAction({ sdk, value }: PluginSettingsActionProps): React.JSX.Element {
  const [probing, setProbing] = useState(false);
  const [result, setResult] = useState<string | null>(null);

  const handleTest = async (): Promise<void> => {
    setProbing(true);
    setResult(null);
    try {
      const res = await sdk.routes.fetch<{ ok: boolean; latency_ms: number; message: string }>(
        '/test',
        {
          method: 'POST',
          body: JSON.stringify({
            provider: String(value.provider ?? 'local'),
            model: String(value.model ?? ''),
            base_url: value.base_url ? String(value.base_url) : null,
            api_key: value.api_key ? String(value.api_key) : null,
          }),
        },
      );
      setResult(`${res.ok ? 'OK' : 'ERR'} (${res.latency_ms}ms): ${res.message}`);
    } catch (err) {
      setResult(`Error: ${String(err)}`);
    } finally {
      setProbing(false);
    }
  };

  return (
    <>
      <button
        type="button"
        className="btn ghost sm"
        disabled={probing}
        onClick={() => void handleTest()}
      >
        {probing ? 'Testing...' : 'Test Connection'}
      </button>
      {result && (
        <span className="pill mono" style={{ fontSize: 11 }}>
          {result}
        </span>
      )}
    </>
  );
}

let registered = false;

/**
 * Registers all packaged zero-privilege frontend plugin views and sidebar
 * widgets into `clientPluginRegistry`. None of these are mounted unless the
 * corresponding backend plugin is enabled and emitted in `/api/v1/ui/assembly`.
 */
export function registerPackagedClientPlugins(): void {
  if (registered) return;
  registered = true;

  clientPluginRegistry.registerView('agistack.agent-runtime:chat', AgentChatPluginView);
  clientPluginRegistry.registerView('agistack.deliverables:changes', DeliverablesChangesPluginView);
  clientPluginRegistry.registerView(
    'agistack.dev-workspace:terminal',
    DevWorkspaceTerminalPluginView,
  );
  clientPluginRegistry.registerView('agistack.subagent-team:team', SubagentTeamPluginView);
  clientPluginRegistry.registerView('agistack.memory-graph:memory', MemoryGraphPluginView);
  clientPluginRegistry.registerView(
    'agistack.orchestration:schedules',
    OrchestrationSchedulesPluginView,
  );
  clientPluginRegistry.registerView('agistack.mcp:mcp', McpServersPluginView);
  clientPluginRegistry.registerView(
    'agistack.observability:observability',
    ObservabilityPluginView,
  );

  clientPluginRegistry.registerSidebarWidget({
    pluginId: 'agistack.dev-workspace',
    id: 'workspace-switcher',
    order: 10,
    component: DevWorkspaceSidebarWidget,
  });
  clientPluginRegistry.registerSidebarWidget({
    pluginId: 'agistack.agent-runtime',
    id: 'session-sidebar',
    order: 20,
    component: AgentSessionsSidebarWidget,
  });

  clientPluginRegistry.registerSettingsAction('agistack.llm-router', LlmRouterSettingsAction);
}
