import { useCallback, useEffect, useState } from 'react';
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
  const [error, setError] = useState<string | null>(null);

  const loadAll = useCallback(async () => {
    try {
      setError(null);
      const [d, t] = await Promise.all([
        sdk.routes.fetch<{ devices?: UserDevice[] }>('/devices'),
        sdk.routes.fetch<{ tasks?: DispatchedTask[] }>('/tasks'),
      ]);
      const list: UserDevice[] = Array.isArray(d?.devices) ? d.devices : [];
      setDevices(list);
      if (!selectedDevice && list.length > 0) {
        const online = list.find((x) => x.status !== 'offline');
        if (online) setSelectedDevice(online.device_id);
      }
      setTasks(Array.isArray(t?.tasks) ? t.tasks : []);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [sdk, selectedDevice]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const handleDispatch = async () => {
    if (!selectedDevice || !prompt.trim()) return;
    setError(null);
    try {
      await sdk.routes.fetch('/tasks', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ device_id: selectedDevice, prompt: prompt.trim() }),
      });
      setPrompt('');
      await loadAll();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleForget = async (deviceId: string) => {
    await sdk.routes.fetch(`/devices/${encodeURIComponent(deviceId)}`, { method: 'DELETE' });
    await loadAll();
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16, padding: 16 }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Monitor size={18} />
          <h3 style={{ margin: 0 }}>Logged-In Devices & Remote Tasks</h3>
        </div>
        <button type="button" onClick={() => void loadAll()}>
          <RefreshCw size={14} /> Refresh
        </button>
      </div>

      {error && <div style={{ color: '#ef4444', fontSize: 13 }}>{error}</div>}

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
                <button type="button" title="Forget device" onClick={() => void handleForget(d.device_id)}>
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
          rows={3}
          value={prompt}
          onChange={(e) => setPrompt(e.target.value)}
          placeholder="Describe the task to execute on the selected client device..."
        />
        <button type="button" onClick={() => void handleDispatch()} disabled={!selectedDevice || !prompt.trim()}>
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
            {t.error && <div style={{ color: '#ef4444', fontSize: 12, marginTop: 4 }}>{t.error}</div>}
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
export function CloudEdgeSettingsView({ sdk }: PluginSettingsViewProps) {
  const [status, setStatus] = useState<CloudStatus | null>(null);
  const [cloudUrl, setCloudUrl] = useState('');
  const [deviceName, setDeviceName] = useState('');
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadStatus = useCallback(async () => {
    try {
      const st = await sdk.routes.fetch<CloudStatus>('/cloud/status');
      if (st) {
        setStatus(st);
        if (st.cloud_url) setCloudUrl(st.cloud_url);
        if (st.device_name) setDeviceName(st.device_name);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [sdk]);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  const handleConnect = async () => {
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
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleDisconnect = async () => {
    setBusy(true);
    try {
      await sdk.routes.fetch('/cloud/disconnect', { method: 'POST' });
      await loadStatus();
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14, padding: 16 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <Cloud size={18} />
        <h3 style={{ margin: 0 }}>Cloud-Edge Connection</h3>
      </div>

      {status && (
        <div style={{ fontSize: 13, padding: 10, border: '1px solid var(--border-color, #333)', borderRadius: 6 }}>
          <div>Profile: <strong>{status.runtime_profile}</strong> · Tunnel: <strong>{status.tunnel_state}</strong></div>
          <div>Device ID: <code>{status.device_id}</code> ({status.device_name})</div>
          {status.user_email && <div>Account: {status.user_email} (Tenant: {status.tenant_id})</div>}
          {status.last_error && <div style={{ color: '#ef4444' }}>{status.last_error}</div>}
        </div>
      )}

      {error && <div style={{ color: '#ef4444', fontSize: 13 }}>{error}</div>}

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
        <button type="button" disabled={busy || !cloudUrl.trim()} onClick={() => void handleConnect()}>
          {busy ? 'Connecting...' : 'Connect to Cloud'}
        </button>
        {status?.connected && (
          <button type="button" disabled={busy} onClick={() => void handleDisconnect()}>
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

