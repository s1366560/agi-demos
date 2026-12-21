import { usePluginScope } from '@agistack/plugin-ui-sdk';
import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  ClientPluginViewProps,
  ClientUiContributions,
  PluginSettingsViewProps,
  PluginUiSdk,
} from '@agistack/plugin-ui-sdk';
import { Cloud, Laptop, Monitor, RefreshCw, Send, Trash2, Unplug } from 'lucide-react';

type ExecutionTarget =
  | { mode: 'local' }
  | { mode: 'cloud' }
  | { mode: 'device'; device_id: string };

interface UserDevice {
  device_id: string;
  device_name: string;
  kind: 'desktop' | 'web' | 'headless';
  platform: string;
  arch: string;
  app_version: string;
  capabilities: string[];
  workspaces: string[];
  status: 'online' | 'busy' | 'offline';
  connected_at_ms: number;
  last_seen_at_ms: number;
  active_tasks: number;
}

interface DispatchedTask {
  task_id: string;
  target_device_id: string;
  prompt: string;
  status: string;
  final_text?: string;
  error?: string;
  created_at_ms: number;
  updated_at_ms: number;
}

interface CloudStatus {
  runtime_profile: string;
  connected: boolean;
  tunnel_state: string;
  cloud_url: string;
  device_id: string;
  device_name: string;
  user_email?: string;
  tenant_id?: string;
  allow_remote_dispatch: boolean;
  last_error?: string;
}

/**
 * Composer toolbar slot (`composer.toolbar`): lets the user choose Local, Cloud,
 * or any online device belonging to the current user for the active session.
 */
export function ExecutionTargetSelector({
  sdk,
  sessionId,
}: {
  sdk: PluginUiSdk;
  sessionId?: string | null;
}) {
  const effectiveSessionId = sessionId ?? sdk.scope.getSnapshot().sessionId ?? null;
  const [target, setTarget] = useState<ExecutionTarget>({ mode: 'local' });
  const [devices, setDevices] = useState<UserDevice[]>([]);
  const [cloudConnected, setCloudConnected] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const [st, devData] = await Promise.all([
        sdk.routes.fetch<CloudStatus>('/cloud/status'),
        sdk.routes.fetch<{ devices?: UserDevice[] }>('/devices'),
      ]);
      if (st) {
        setCloudConnected(st.connected);
      }
      setDevices(Array.isArray(devData?.devices) ? devData.devices : []);
      if (effectiveSessionId) {
        const tData = await sdk.routes.fetch<{ target?: ExecutionTarget }>(
          `/sessions/${encodeURIComponent(effectiveSessionId)}/target`,
        );
        if (tData?.target?.mode) {
          setTarget(tData.target);
        }
      }
    } catch {
      // Non-fatal toolbar poll failure.
    }
  }, [sdk, effectiveSessionId]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const encodedValue =
    target.mode === 'device' ? `device:${target.device_id}` : target.mode;

  const onChange = async (value: string) => {
    const next: ExecutionTarget =
      value === 'cloud'
        ? { mode: 'cloud' }
        : value.startsWith('device:')
          ? { mode: 'device', device_id: value.slice('device:'.length) }
          : { mode: 'local' };
    setTarget(next);
    if (!effectiveSessionId) return;
    await sdk.routes.fetch(`/sessions/${encodeURIComponent(effectiveSessionId)}/target`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(next),
    });
  };

  const onlineDevices = devices.filter((d) => d.status !== 'offline' && d.kind !== 'web');

  return (
    <label
      className="session-action-btn"
      title="Execution target (Local / Cloud / Device)"
      style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 12 }}
    >
      {target.mode === 'cloud' ? <Cloud size={13} /> : <Laptop size={13} />}
      <select
        aria-label="Execution target"
        value={encodedValue}
        onChange={(e) => void onChange(e.target.value)}
        style={{ background: 'transparent', border: 'none', color: 'inherit', fontSize: 12 }}
      >
        <option value="local">Local</option>
        <option value="cloud">Cloud{cloudConnected ? '' : ' (Disconnected)'}</option>
        {onlineDevices.map((d) => (
          <option key={d.device_id} value={`device:${d.device_id}`}>
            Device: {d.device_name} ({d.platform})
          </option>
        ))}
      </select>
    </label>
  );
}

/**
 * Main view (`cloud-edge-devices`): lists all logged-in devices of the current user
 * and lets the user dispatch and monitor Cloud-to-Client tasks.
 */
export function DevicesAndTasksView({ sdk }: ClientPluginViewProps) {
  const [devices, setDevices] = useState<UserDevice[]>([]);
  const [tasks, setTasks] = useState<DispatchedTask[]>([]);
  const [selectedDevice, setSelectedDevice] = useState('');
  const [prompt, setPrompt] = useState('');
  const zh = usePluginScope(sdk).locale.startsWith('zh');
  const [error, setError] = useState<'read' | 'dispatch' | 'forget'>();
  const [busy,setBusy] = useState(true);
  const locked = busy || !!error;
  const request = useRef(0);

  const loadAll = useCallback(async () => {
    const token = ++request.current;
    setBusy(true);
    try {
      const [d, t] = await Promise.all([
        sdk.routes.fetch<{ devices?: UserDevice[] }>('/devices'),
        sdk.routes.fetch<{ tasks?: DispatchedTask[] }>('/tasks'),
      ]);
      if (request.current !== token) return;
      if (!Array.isArray(d?.devices) || !Array.isArray(t?.tasks)) throw new Error('Incomplete device list');
      const list = d.devices;
      setDevices(list);
      setSelectedDevice(previous => {
        const online = list.filter(device => device.status !== 'offline');
        if (previous) return online.some(device => device.device_id === previous) ? previous : '';
        return online[0]?.device_id ?? '';
      });
      setTasks(t.tasks);
      setError(undefined);
    } catch {
      if (request.current === token) setError(previous => previous ?? 'read');
    } finally {
      if (request.current === token) setBusy(false);
    }
  }, [sdk]);

  useEffect(() => {
    void loadAll();
    return () => { request.current++; };
  }, [loadAll]);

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

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16, padding: 16 }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Monitor size={18} />
          <h3 style={{ margin: 0 }}>Logged-In Devices & Remote Tasks</h3>
        </div>
        <button type="button" disabled={busy} onClick={() => void loadAll()}>
          <RefreshCw size={14} /> Refresh
        </button>
      </div>

      {error && <div role="alert" className="pill err">
        {error === 'dispatch'
          ? zh ? '尚未确认任务是否已派发，请刷新后核对任务列表。' : 'Dispatch unconfirmed. Refresh to check the task list.'
          : error === 'forget'
            ? zh ? '尚未确认设备是否已移除，请刷新后核对设备列表。' : 'Removal unconfirmed. Refresh to check the device list.'
            : zh ? '无法加载设备和任务，请刷新后重试。' : 'Could not load devices and tasks. Refresh to try again.'}
      </div>}

      <div>
        <h4 style={{ margin: '4px 0 8px' }}>Your Devices ({devices.length})</h4>
        {devices.length === 0 ? (
          <div style={{ opacity: 0.7, fontSize: 13 }}>No devices registered for this account yet.</div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {devices.map((d) => (
              <div key={d.device_id} style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', padding: 10, border: '1px solid var(--border-color, #333)', borderRadius: 6 }}>
                <div>
                  <div style={{ fontWeight: 600 }}>
                    {d.device_name} · <span style={{ textTransform: 'uppercase', fontSize: 11 }}>{d.status}</span>
                  </div>
                  <div style={{ fontSize: 12, opacity: 0.75 }}>
                    {d.kind} · {d.platform}/{d.arch} · ID: {d.device_id}
                  </div>
                </div>
                <button type="button" title="Forget device" disabled={locked} onClick={() => void handleForget(d.device_id)}>
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 8, padding: 12, border: '1px solid var(--border-color, #333)', borderRadius: 8 }}>
        <h4 style={{ margin: 0 }}>Dispatch Task to Device</h4>
        <select value={selectedDevice} onChange={(e) => setSelectedDevice(e.target.value)}>
          <option value="">Select target device...</option>
          {devices
            .filter((d) => d.status !== 'offline')
            .map((d) => (
              <option key={d.device_id} value={d.device_id}>
                {d.device_name} ({d.platform} - {d.status})
              </option>
            ))}
        </select>
        <textarea
          disabled={busy}
          rows={3}
          value={prompt}
          onChange={(e) => setPrompt(e.target.value)}
          placeholder="Describe the task to execute on the selected client device..."
        />
        <button type="button" onClick={() => void handleDispatch()} disabled={locked || !selectedDevice || !prompt.trim()}>
          <Send size={14} /> Dispatch Task
        </button>
      </div>

      <div>
        <h4 style={{ margin: '4px 0 8px' }}>Dispatched Tasks ({tasks.length})</h4>
        {tasks.map((t) => (
          <div key={t.task_id} style={{ padding: 10, marginBottom: 8, border: '1px solid var(--border-color, #333)', borderRadius: 6 }}>
            <div style={{ fontWeight: 600 }}>
              {t.task_id} → {t.target_device_id} ({t.status})
            </div>
            <div style={{ fontSize: 13, marginTop: 4 }}>{t.prompt}</div>
            {t.final_text && <pre style={{ fontSize: 12, marginTop: 6, whiteSpace: 'pre-wrap' }}>{t.final_text}</pre>}
            {t.error && <div className="pill warn">
              {zh ? '任务异常，请核对目标设备上的执行记录。' : 'Task issue. Check the record on the target device.'}
            </div>}
          </div>
        ))}
      </div>
    </div>
  );
}

/**
 * Settings view (`cloud-edge-settings`): connects Desktop client to a Cloud Host
 * using encrypted ApplicationCredentialVault secret storage.
 */
export function CloudEdgeSettingsView({ sdk, registerCloseGuard, reportIssue }: PluginSettingsViewProps) {
  const [status, setStatus] = useState<CloudStatus | null>(null);
  const [cloudUrl, setCloudUrl] = useState('');
  const [deviceName, setDeviceName] = useState('');
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const zh = usePluginScope(sdk).locale.startsWith('zh');
  const [error, setError] = useState<'read'|'write'|null>(null);
  const [loading, setLoading] = useState(true);
  const locked = loading || busy || !!error;

  const request = useRef(0);
  useEffect(() => registerCloseGuard?.(() => !busy), [registerCloseGuard, busy]);
  const loadStatus = useCallback(async () => {
    const token = ++request.current;
    try {
      setLoading(true);
      const st = await sdk.routes.fetch<CloudStatus>('/cloud/status');
      if (token !== request.current) return;
      if (typeof st?.connected !== 'boolean') throw new Error('Incomplete cloud status');
      reportIssue?.('read', false);
      reportIssue?.('write', false);
      setError(null);
      setStatus(st);
      if (st.cloud_url) setCloudUrl(st.cloud_url);
      if (st.device_name) setDeviceName(st.device_name);
    } catch {
      if (token !== request.current) return;
      reportIssue?.('read', true);
      setError(previous => previous === 'write' ? previous : 'read');
    } finally {
      if (token === request.current) setLoading(false);
    }
  }, [sdk,reportIssue]);

  useEffect(() => {
    void loadStatus();
    return () => { request.current++; };
  }, [loadStatus]);

  const handleConnect = async () => {
    if (locked) return;
    setBusy(true);
    setError(null);
    try {
      await sdk.routes.fetch('/cloud/connect', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          cloud_url: cloudUrl,
          token: token.trim() || undefined,
          device_name: deviceName.trim() || undefined,
        }),
      });
      setToken('');
      await loadStatus();
    } catch {
      reportIssue?.('write', true);
      setError('write');
    } finally {
      setBusy(false);
    }
  };

  const handleDisconnect = async () => {
    if (locked) return;
    setBusy(true);
    try {
      await sdk.routes.fetch('/cloud/disconnect', { method: 'POST' });
      await loadStatus();
    } catch {
      reportIssue?.('write', true);
      setError('write');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14, padding: 16 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <Cloud size={18} />
        <h3 style={{ margin: 0 }}>Cloud-Edge Connection</h3>
        <button type="button" disabled={busy || loading} onClick={() => void loadStatus()}>
          <RefreshCw size={14}/> {zh ? '刷新' : 'Refresh'}
        </button>
      </div>

      {status && (
        <div style={{ fontSize: 13, padding: 10, border: '1px solid var(--border-color, #333)', borderRadius: 6 }}>
          <div>Profile: <strong>{status.runtime_profile}</strong> · Tunnel: <strong>{status.tunnel_state}</strong></div>
          <div>Device ID: <code>{status.device_id}</code> ({status.device_name})</div>
          {status.user_email && <div>Account: {status.user_email} (Tenant: {status.tenant_id})</div>}
          {status.last_error && !error && <div role="status" className="pill warn">
            {zh ? '云端连接异常，请检查连接设置。' : 'Cloud connection issue. Check connection settings.'}
          </div>}
        </div>
      )}

      {error && <div role="alert" className="pill err">
        {error === 'write'
          ? zh ? '尚未确认连接更改结果，请刷新并核对当前状态。' : 'Connection change unconfirmed. Refresh to check the current state.'
          : zh ? '无法读取连接状态，请刷新后重试。' : 'Could not load connection status. Refresh to try again.'}
      </div>}

      <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
        <span>Cloud Host URL</span>
        <input value={cloudUrl} onChange={(e) => setCloudUrl(e.target.value)} placeholder="https://cloud.example.com" />
      </label>
      <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
        <span>Device Display Name</span>
        <input value={deviceName} onChange={(e) => setDeviceName(e.target.value)} placeholder="My Workstation" />
      </label>
      <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
        <span>Cloud API Key / Session Token</span>
        <input type="password" value={token} onChange={(e) => setToken(e.target.value)} placeholder="as_sk_... or JWT token" />
      </label>

      <div style={{ display: 'flex', gap: 8 }}>
        <button type="button" disabled={locked || !cloudUrl.trim()} onClick={() => void handleConnect()}>
          {busy ? 'Connecting...' : 'Connect to Cloud'}
        </button>
        {status?.connected && (
          <button type="button" disabled={locked} onClick={() => void handleDisconnect()}>
            <Unplug size={14} /> Disconnect
          </button>
        )}
      </div>
    </div>
  );
}

export const agistackUi = {
  sdkVersion: 1,
  views: {
    'execution-target-selector': ExecutionTargetSelector,
    'cloud-edge-devices': DevicesAndTasksView,
  },
  settings: {
    'cloud-edge-settings': CloudEdgeSettingsView,
  },
} satisfies ClientUiContributions;

