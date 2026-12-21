import React, { useCallback, useEffect, useState } from 'react';
import { Bell, Cloud, Laptop, Server } from 'lucide-react';
import { subscribeCoordinatorState } from '@/host/leaseCoordinator';
import { useI18n } from '@/i18n/localeRuntime';
import {
  hostEventStream,
  type HostEventConnectionState,
} from '@/services/hostEventStream';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';

export type WorkspaceConnectionStatus = 'live' | 'reconnecting' | 'offline' | 'auth_expired';

export interface WorkspaceExecutionTarget {
  readonly mode: 'local' | 'cloud' | 'remote';
  readonly label?: string;
}

export interface WorkspaceAttentionItem {
  readonly id: string;
  readonly viewId: string;
}

export const WORKSPACE_STATUS_TOPICS = [
  'approval.requested',
  'approval.resolved',
  'workflow.approval.requested',
  'workflow.approval.resolved',
  'agent.run.failed',
  'agent.turn.completed',
  'sandbox.config.updated',
  'execution.target.changed',
] as const;

const WORKSPACE_STATUS_TOPIC_SET = new Set<string>(WORKSPACE_STATUS_TOPICS);

export function isWorkspaceStatusTopic(topic: string): boolean {
  return WORKSPACE_STATUS_TOPIC_SET.has(topic);
}

/**
 * Tracks execution target and global attention queue items from the single
 * multiplexed Host Event Bus SSE stream (zero extra EventSource connections).
 */
export function useWorkspaceStatusEvents(profile: string) {
  const [executionTarget, setExecutionTarget] = useState<WorkspaceExecutionTarget>(() => ({
    mode: profile === 'cloud' ? 'cloud' : 'local',
  }));
  const [attentionItems, setAttentionItems] = useState<WorkspaceAttentionItem[]>([]);

  useEffect(() => {
    setExecutionTarget((prev) =>
      prev.label ? prev : { mode: profile === 'cloud' ? 'cloud' : 'local' },
    );
  }, [profile]);

  const handleStatusFrame = useCallback((frame: EventStreamFrameDto) => {
    const payload = frame.payload ?? {};
    if (frame.topic === 'sandbox.config.updated' || frame.topic === 'execution.target.changed') {
      const targetName =
        typeof payload.device_name === 'string' && payload.device_name.trim()
          ? payload.device_name.trim()
          : typeof payload.target_name === 'string' && payload.target_name.trim()
            ? payload.target_name.trim()
            : undefined;
      const backend = typeof payload.backend === 'string' ? payload.backend.toLowerCase() : '';
      if (targetName) {
        setExecutionTarget({ mode: 'remote', label: targetName });
      } else if (backend === 'docker' || backend === 'cubesandbox' || backend === 'cloud') {
        setExecutionTarget({ mode: 'cloud' });
      } else if (backend === 'local') {
        setExecutionTarget({ mode: 'local' });
      }
      return;
    }

    const rawId =
      (typeof payload.approval_call_id === 'string' && payload.approval_call_id) ||
      (typeof payload.call_id === 'string' && payload.call_id) ||
      (typeof payload.run_id === 'string' && payload.run_id) ||
      (typeof payload.session_id === 'string' && payload.session_id) ||
      String(frame.seq ?? frame.topic);

    if (frame.topic === 'approval.requested' || frame.topic === 'workflow.approval.requested') {
      const viewId =
        frame.topic === 'workflow.approval.requested'
          ? 'agistack.orchestration:schedules'
          : 'agistack.agent-runtime:chat';
      setAttentionItems((prev) =>
        prev.some((entry) => entry.id === rawId) ? prev : [...prev, { id: rawId, viewId }],
      );
    } else if (frame.topic === 'agent.run.failed') {
      setAttentionItems((prev) =>
        prev.some((entry) => entry.id === rawId)
          ? prev
          : [...prev, { id: rawId, viewId: 'agistack.agent-runtime:chat' }],
      );
    } else if (
      frame.topic === 'approval.resolved' ||
      frame.topic === 'workflow.approval.resolved' ||
      frame.topic === 'agent.turn.completed'
    ) {
      setAttentionItems((prev) => prev.filter((entry) => entry.id !== rawId));
    }
  }, []);

  return { executionTarget, attentionItems, handleStatusFrame };
}

export interface WorkspaceStatusBarProps {
  profile: string;
  runtimeConnected: boolean | null;
  hasHealth: boolean;
  unavailableCount: number;
  executionTarget?: WorkspaceExecutionTarget;
  attentionItems?: readonly WorkspaceAttentionItem[];
  onJumpToView: (viewId: string) => void;
}

export function WorkspaceStatusBar({
  profile,
  runtimeConnected,
  hasHealth,
  unavailableCount,
  executionTarget,
  attentionItems = [],
  onJumpToView,
}: WorkspaceStatusBarProps): React.JSX.Element {
  const { t } = useI18n();
  const [sseState, setSseState] = useState<HostEventConnectionState>(() =>
    hostEventStream.getConnectionState(),
  );
  const [leaseRecovering, setLeaseRecovering] = useState(false);
  const [browserOnline, setBrowserOnline] = useState(() =>
    typeof navigator === 'undefined' ? true : navigator.onLine !== false,
  );

  useEffect(() => {
    const unsubSse = hostEventStream.onConnectionState(setSseState);
    const unsubLease = subscribeCoordinatorState((state) => setLeaseRecovering(state.recovering));
    const onOnline = () => setBrowserOnline(true);
    const onOffline = () => setBrowserOnline(false);
    if (typeof window !== 'undefined') {
      window.addEventListener('online', onOnline);
      window.addEventListener('offline', onOffline);
    }
    return () => {
      unsubSse();
      unsubLease();
      if (typeof window !== 'undefined') {
        window.removeEventListener('online', onOnline);
        window.removeEventListener('offline', onOffline);
      }
    };
  }, []);

  let connectionStatus: WorkspaceConnectionStatus = 'live';
  if (sseState === 'auth_expired') {
    connectionStatus = 'auth_expired';
  } else if (!browserOnline || sseState === 'offline' || (runtimeConnected === false && !leaseRecovering && !hasHealth)) {
    connectionStatus = 'offline';
  } else if (leaseRecovering || sseState === 'reconnecting' || runtimeConnected === false) {
    connectionStatus = 'reconnecting';
  }

  const connectionTone =
    connectionStatus === 'live' ? 'ok' : connectionStatus === 'reconnecting' ? 'warn' : 'err';
  const connectionLabel =
    connectionStatus === 'live'
      ? t('status.connection.live')
      : connectionStatus === 'reconnecting'
        ? t('status.connection.reconnecting')
        : connectionStatus === 'auth_expired'
          ? t('status.connection.authExpired')
          : t('status.connection.offline');

  const resolvedTarget: WorkspaceExecutionTarget = executionTarget ?? {
    mode: profile === 'cloud' ? 'cloud' : 'local',
  };
  const executionTargetLabel = resolvedTarget.label
    ? t('status.execution.target', { name: resolvedTarget.label })
    : resolvedTarget.mode === 'cloud'
      ? t('status.execution.cloudRemote')
      : t('status.execution.localDesktop');

  const attentionCount = attentionItems.length + unavailableCount;
  const attentionTargetView =
    attentionItems[0]?.viewId ?? (unavailableCount > 0 ? 'host:plugins' : 'agistack.agent-runtime:chat');

  return (
    <div className="workspace-status-bar" data-testid="workspace-status-bar">
      <span
        className={`pill ${connectionTone} workspace-status-pill`}
        data-testid="workspace-connection-pill"
        data-connection-state={connectionStatus}
        role="status"
      >
        <span className={`status-dot ${connectionTone}`} aria-hidden="true" />
        <span>{connectionLabel}</span>
      </span>

      <span
        className="pill workspace-status-pill"
        data-testid="workspace-execution-target"
        data-target-mode={resolvedTarget.mode}
      >
        {resolvedTarget.mode === 'cloud' ? (
          <Cloud size={11} aria-hidden="true" />
        ) : resolvedTarget.mode === 'remote' ? (
          <Server size={11} aria-hidden="true" />
        ) : (
          <Laptop size={11} aria-hidden="true" />
        )}
        <span>{executionTargetLabel}</span>
      </span>

      <button
        type="button"
        className={`pill workspace-status-pill workspace-attention-btn ${attentionCount > 0 ? 'warn' : ''}`}
        data-testid="workspace-attention-pill"
        aria-label={t('status.attention.label')}
        onClick={() => onJumpToView(attentionTargetView)}
      >
        <Bell size={11} aria-hidden="true" />
        <span>
          {attentionCount > 0
            ? t('status.attention.pending', { count: attentionCount })
            : t('status.attention.none')}
        </span>
      </button>
    </div>
  );
}
