import { useCallback, useEffect, useRef, useState } from 'react';
import { Check, Monitor, RefreshCw, Send, Square, Trash2, X } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { useI18n, type ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import type { DispatchedTaskDto } from '@agistack/cloud-edge-contracts/generated/DispatchedTaskDto';
import type { UserDeviceDto } from '@agistack/cloud-edge-contracts/generated/UserDeviceDto';
import { translateCloudEdge, type CloudEdgeI18nKey } from './locale';

const ACTIVE_TASK_STATUSES = new Set(['queued', 'dispatched', 'running', 'waiting_approval']);

type PendingConfirm =
  | { kind: 'forget'; device: UserDeviceDto }
  | { kind: 'cancelTask'; task: DispatchedTaskDto };

/**
 * Main view (`cloud-edge-devices`): lists all logged-in devices of the current user,
 * subscribes to live device/task updates, and lets the user dispatch, approve, or cancel tasks.
 */
export function DevicesAndTasksView({ sdk }: ClientPluginViewProps) {
  const { t, locale } = useI18n();
  const tr = (key: CloudEdgeI18nKey, params?: Record<string, string | number>) =>
    translateCloudEdge(key, locale, t, params);
  const [devices, setDevices] = useState<UserDeviceDto[]>([]);
  const [tasks, setTasks] = useState<DispatchedTaskDto[]>([]);
  const [selectedDevice, setSelectedDevice] = useState('');
  const [prompt, setPrompt] = useState('');
  const [error, setError] = useState<'read' | 'dispatch' | 'forget' | null>(null);
  const [busy, setBusy] = useState(true);
  const [busyTaskId, setBusyTaskId] = useState<string | null>(null);
  const [pendingConfirm, setPendingConfirm] = useState<PendingConfirm | null>(null);
  const locked = busy || error !== null;
  const request = useRef(0);

  const loadAll = useCallback(async () => {
    const seq = ++request.current;
    setBusy(true);
    try {
      const [d, tResp] = await Promise.all([
        sdk.routes.fetch<{ devices?: UserDeviceDto[] }>('/devices'),
        sdk.routes.fetch<{ tasks?: DispatchedTaskDto[] }>('/tasks'),
      ]);
      if (seq !== request.current) return;
      if (!Array.isArray(d?.devices) || !Array.isArray(tResp?.tasks)) {
        throw new Error('Incomplete device list');
      }
      const list = d.devices;
      setDevices(list);
      setSelectedDevice((prev) => {
        const online = list.filter((x) => x.status !== 'offline');
        if (prev) return online.some((x) => x.device_id === prev) ? prev : '';
        return online[0]?.device_id ?? '';
      });
      setTasks(tResp.tasks);
      setError(null);
    } catch {
      if (seq === request.current) {
        setError((prev) => prev ?? 'read');
      }
    } finally {
      if (seq === request.current) setBusy(false);
    }
  }, [sdk]);

  useEffect(() => {
    void loadAll();
    const unsubTask = sdk.events.subscribe('cloud_edge.task.updated', () => {
      void loadAll();
    });
    const unsubDevice = sdk.events.subscribe('cloud_edge.device.changed', () => {
      void loadAll();
    });
    return () => {
      request.current++;
      unsubTask();
      unsubDevice();
    };
  }, [loadAll, sdk.events]);

  const handleDispatch = async () => {
    if (locked || !selectedDevice || !prompt.trim()) return;
    setBusy(true);
    try {
      await sdk.routes.fetch('/tasks', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ device_id: selectedDevice, prompt: prompt.trim() }),
      });
      setPrompt('');
      await loadAll();
    } catch {
      setError('dispatch');
      setBusy(false);
    }
  };

  const handleForget = async (deviceId: string) => {
    if (locked) return;
    setBusy(true);
    try {
      await sdk.routes.fetch(`/devices/${encodeURIComponent(deviceId)}`, { method: 'DELETE' });
      await loadAll();
    } catch {
      setError('forget');
      setBusy(false);
    }
  };

  const handleCancelTask = async (taskId: string) => {
    if (locked) return;
    setBusyTaskId(taskId);
    try {
      await sdk.routes.fetch(`/tasks/${encodeURIComponent(taskId)}/cancel`, {
        method: 'POST',
      });
      await loadAll();
    } catch {
      setError('dispatch');
    } finally {
      setBusyTaskId(null);
    }
  };

  const resolveApproval = async (taskId: string, decision: 'approve_once' | 'deny') => {
    if (locked) return;
    setBusyTaskId(taskId);
    try {
      await sdk.routes.fetch(`/tasks/${encodeURIComponent(taskId)}/approve`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ decision }),
      });
      await loadAll();
    } catch {
      setError('dispatch');
    } finally {
      setBusyTaskId(null);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16, padding: 16 }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Monitor size={18} />
          <h3 style={{ margin: 0 }}>{tr('cloudEdge.devicesTitle')}</h3>
        </div>
        <button type="button" className="btn sm" disabled={busy} onClick={() => void loadAll()}>
          <RefreshCw size={14} /> {tr('cloudEdge.refresh')}
        </button>
      </div>

      {error && (
        <div role="alert" className="pill err">
          {error === 'dispatch'
            ? tr('cloudEdge.dispatchUnconfirmed')
            : error === 'forget'
              ? tr('cloudEdge.forgetUnconfirmed')
              : tr('cloudEdge.devicesLoadFailed')}
        </div>
      )}

      <div>
        <h4 style={{ margin: '4px 0 8px' }}>
          {tr('cloudEdge.yourDevices', { count: devices.length })}
        </h4>
        {devices.length === 0 ? (
          <div style={{ opacity: 0.7, fontSize: 13 }}>{tr('cloudEdge.noDevices')}</div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {devices.map((d) => (
              <div
                key={d.device_id}
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  padding: 10,
                  border: '1px solid var(--border-subtle)',
                  borderRadius: 6,
                }}
              >
                <div>
                  <div style={{ fontWeight: 600 }}>
                    {d.device_name} ·{' '}
                    <span style={{ textTransform: 'uppercase', fontSize: 11 }}>{d.status}</span>
                  </div>
                  <div style={{ fontSize: 12, opacity: 0.75 }}>
                    {d.kind} · {d.platform}/{d.arch} · ID: {d.device_id}
                  </div>
                </div>
                <button
                  type="button"
                  className="btn sm danger"
                  disabled={locked}
                  title={tr('cloudEdge.forgetDevice')}
                  aria-label={tr('cloudEdge.forgetDevice')}
                  onClick={() => setPendingConfirm({ kind: 'forget', device: d })}
                >
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      <div
        style={{
          display: 'flex',
          flexDirection: 'column',
          gap: 8,
          padding: 12,
          border: '1px solid var(--border-subtle)',
          borderRadius: 8,
        }}
      >
        <h4 style={{ margin: 0 }}>{tr('cloudEdge.dispatchTitle')}</h4>
        <select
          className="select-input"
          value={selectedDevice}
          onChange={(e) => setSelectedDevice(e.target.value)}
        >
          <option value="">{tr('cloudEdge.selectDevice')}</option>
          {devices
            .filter((d) => d.status !== 'offline')
            .map((d) => (
              <option key={d.device_id} value={d.device_id}>
                {d.device_name} ({d.platform} - {d.status})
              </option>
            ))}
        </select>
        <textarea
          className="text-input"
          disabled={busy}
          rows={3}
          value={prompt}
          onChange={(e) => setPrompt(e.target.value)}
          placeholder={tr('cloudEdge.promptPlaceholder')}
        />
        <button
          type="button"
          className="btn primary"
          onClick={() => void handleDispatch()}
          disabled={locked || !selectedDevice || !prompt.trim()}
        >
          <Send size={14} /> {tr('cloudEdge.dispatchBtn')}
        </button>
      </div>

      <div>
        <h4 style={{ margin: '4px 0 8px' }}>
          {tr('cloudEdge.tasksTitle', { count: tasks.length })}
        </h4>
        {tasks.map((task) => {
          const isBusy = busyTaskId === task.task_id || locked;
          return (
            <div
              key={task.task_id}
              style={{
                padding: 10,
                marginBottom: 8,
                border: '1px solid var(--border-subtle)',
                borderRadius: 6,
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
              }}
            >
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                <div style={{ fontWeight: 600 }}>
                  {task.task_id} → {task.target_device_id}
                </div>
                <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  <span
                    className={
                      task.status === 'completed'
                        ? 'pill ok'
                        : task.status === 'failed' || task.status === 'cancelled'
                          ? 'pill err'
                          : 'pill warn'
                    }
                  >
                    {task.status === 'waiting_approval'
                      ? tr('cloudEdge.awaitingApproval')
                      : task.status}
                  </span>
                  {ACTIVE_TASK_STATUSES.has(task.status) && (
                    <button
                      type="button"
                      className="btn sm danger"
                      disabled={isBusy}
                      onClick={() => setPendingConfirm({ kind: 'cancelTask', task })}
                    >
                      <Square size={11} />
                      {tr('cloudEdge.cancelTask')}
                    </button>
                  )}
                </div>
              </div>
              <div style={{ fontSize: 13 }}>{task.prompt}</div>
              {task.status === 'waiting_approval' && (
                <div style={{ display: 'flex', gap: 8 }}>
                  <button
                    type="button"
                    className="btn sm primary"
                    disabled={isBusy}
                    onClick={() => void resolveApproval(task.task_id, 'approve_once')}
                  >
                    <Check size={12} />
                    {tr('cloudEdge.approveTask')}
                  </button>
                  <button
                    type="button"
                    className="btn sm danger"
                    disabled={isBusy}
                    onClick={() => void resolveApproval(task.task_id, 'deny')}
                  >
                    <X size={12} />
                    {tr('cloudEdge.denyTask')}
                  </button>
                </div>
              )}
              {task.final_text && (
                <pre style={{ fontSize: 12, margin: 0, whiteSpace: 'pre-wrap' }}>
                  {task.final_text}
                </pre>
              )}
              {task.error && (
                <div className="pill warn">{tr('cloudEdge.taskIssue')}</div>
              )}
            </div>
          );
        })}
      </div>

      <ConfirmDialog
        open={pendingConfirm !== null}
        destructive
        title={
          pendingConfirm?.kind === 'forget'
            ? tr('cloudEdge.forgetDeviceTitle')
            : tr('cloudEdge.cancelTaskTitle')
        }
        description={
          pendingConfirm?.kind === 'forget'
            ? tr('cloudEdge.forgetDeviceDesc', { name: pendingConfirm.device.device_name })
            : pendingConfirm?.kind === 'cancelTask'
              ? tr('cloudEdge.cancelTaskDesc', {
                  id: pendingConfirm.task.task_id,
                  device: pendingConfirm.task.target_device_id,
                })
              : ''
        }
        confirmLabel={tr('cloudEdge.confirm')}
        cancelLabel={tr('cloudEdge.cancel')}
        onCancel={() => setPendingConfirm(null)}
        onConfirm={() => {
          const item = pendingConfirm;
          setPendingConfirm(null);
          if (item?.kind === 'forget') void handleForget(item.device.device_id);
          if (item?.kind === 'cancelTask') void handleCancelTask(item.task.task_id);
        }}
      />
    </div>
  );
}
