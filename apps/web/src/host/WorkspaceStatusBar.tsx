import React, { createRef, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { Cloud, Laptop, Server } from 'lucide-react';
import { leaseCoordinator, subscribeCoordinatorState } from '@/host/leaseCoordinator';
import type { NotificationStore } from './notifications/store';
import { localeRuntime, useI18n } from '@/i18n/localeRuntime';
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

function identifier(value: unknown) {
  return typeof value === 'string' && value.trim() ? value : undefined;
}

function connectWorkspaceEvents(store: NotificationStore, signal: AbortSignal, jump: (viewId: string) => void) {
  const channels = new Map<string, ReturnType<NotificationStore['connect']>>();
  // Keep only the translation callbacks for live notices, never SSE payloads.
  const captions = new Map<string, () => void>();

  function receive({ topic, tenant_id, source_plugin, payload }: EventStreamFrameDto) {
    if (!payload || !source_plugin || !tenant_id || (payload.tenant_id && payload.tenant_id !== tenant_id)) return;
    const workflow = topic === 'workflow.approval.requested' || topic === 'workflow.approval.resolved';
    const run = topic === 'agent.run.failed' || topic === 'agent.turn.completed';
    if (!workflow && !run && topic !== 'approval.requested' && topic !== 'approval.resolved') return;
    const key = workflow ? 'notice.workflowApproval' : run ? 'notice.runFailed' : 'notice.approval';
    const sessionId = identifier(payload.session_id);
    const call = run ? undefined : identifier(payload.approval_call_id) ?? identifier(payload.call_id);
    const correlation = call ?? identifier(payload.run_id) ?? sessionId;
    // A stream sequence cannot identify the corresponding resolution event.
    if (!correlation) return;
    const id = JSON.stringify([tenant_id, source_plugin, identifier(payload.project_id), sessionId, key, correlation]);
    if (topic === 'agent.turn.completed' || topic === 'approval.resolved' || topic === 'workflow.approval.resolved') {
      captions.delete(id);
      channels.get(source_plugin)?.withdrawNotice(id, 'resolved');
      return;
    }
    if (captions.has(id)) return;
    const channel = channels.get(source_plugin) ?? store.connect(source_plugin, signal);
    channels.set(source_plugin, channel);
    const viewId = workflow ? 'agistack.orchestration:schedules' : 'agistack.agent-runtime:chat';
    const publish = () => channel.publishNotice({
      id, sessionId, viewId, title: localeRuntime.translate(key),
      action: { label: localeRuntime.translate('notice.openPanel'), run: () => jump(viewId) },
    });
    captions.set(id, publish);
    publish();
  }

  return { receive, translate: () => captions.forEach(publish => publish()) };
}

/** The shell filters by tenant and supplies a store only while event access is granted. */
export function useWorkspaceStatusEvents(
  profile: string, store: NotificationStore | undefined, onJumpToView: (viewId: string) => void,
) {
  const { locale } = useI18n();
  const jump = useRef(onJumpToView);
  useLayoutEffect(() => { jump.current = onJumpToView; }, [onJumpToView]);
  // An old stream callback must never forward events to a replacement identity.
  const channel = useMemo(() => createRef<ReturnType<typeof connectWorkspaceEvents>>(), [store]);
  useLayoutEffect(() => {
    if (!store) return;
    const controller = new AbortController();
    channel.current = connectWorkspaceEvents(store, controller.signal, id => jump.current(id));
    return () => {
      channel.current = null;
      controller.abort();
    };
  }, [channel, store]);
  useLayoutEffect(() => { channel.current?.translate(); }, [channel, locale]);
  const [executionTarget, setExecutionTarget] = useState<WorkspaceExecutionTarget>(() => ({
    mode: profile === 'cloud' ? 'cloud' : 'local',
  }));

  useEffect(() => {
    setExecutionTarget({ mode: profile === 'cloud' ? 'cloud' : 'local' });
  }, [profile, store]);

  const handleStatusFrame = useCallback((frame: EventStreamFrameDto) => {
    if (!channel.current) return;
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

    channel.current.receive(frame);
  }, [channel]);

  return { executionTarget, handleStatusFrame };
}

export interface WorkspaceStatusBarProps {
  profile: string;
  runtimeConnected: boolean | null;
  hasHealth: boolean;
  executionTarget?: WorkspaceExecutionTarget;
}

export function WorkspaceStatusBar({
  profile,
  runtimeConnected,
  hasHealth,
  executionTarget,
}: WorkspaceStatusBarProps): React.JSX.Element {
  const { t } = useI18n();
  const [sseState, setSseState] = useState<HostEventConnectionState>(() =>
    hostEventStream.getConnectionState(),
  );
  const leaseRecovering = useSyncExternalStore(subscribeCoordinatorState, () => leaseCoordinator.isRecovering());
  const [browserOnline, setBrowserOnline] = useState(() =>
    typeof navigator === 'undefined' ? true : navigator.onLine !== false,
  );

  useEffect(() => {
    const unsubSse = hostEventStream.onConnectionState(setSseState);
    const onOnline = () => setBrowserOnline(true);
    const onOffline = () => setBrowserOnline(false);
    if (typeof window !== 'undefined') {
      window.addEventListener('online', onOnline);
      window.addEventListener('offline', onOffline);
    }
    return () => {
      unsubSse();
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
    </div>
  );
}
