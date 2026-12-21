import type { CloudConnectionStatusDto as CloudStatus } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { ConnectCloudRequest } from '@agistack/cloud-edge-contracts/generated/ConnectCloudRequest';
import type { ClientUiContributions, PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import { usePluginScope } from '@agistack/plugin-ui-sdk';
import { Cloud, RefreshCw, Unplug } from 'lucide-react';
import { useCallback, useEffect, useRef, useState } from 'react';
import { DevicesAndTasksView } from './DevicesAndTasksView';
import { ExecutionTargetSelector } from './ExecutionTargetSelector';
import { can, post, useRefresh, useWebPresence } from './edge';

export { ExecutionTargetSelector, DevicesAndTasksView };

function endpoint(value: string) {
  try {
    const url = new URL(value.trim());
    if (url.username || url.password || url.search || url.hash) return '';
    const local = ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname);
    if (url.protocol !== 'https:' && !(local && url.protocol === 'http:')) return '';
    return url.href.replace(/\/+$/, '');
  } catch {
    return '';
  }
}

const field = { display: 'grid', gap: 4 };

export function CloudEdgeSettingsView({ sdk, registerCloseGuard, reportIssue }: PluginSettingsViewProps) {
  const zh = usePluginScope(sdk).locale.startsWith('zh');
  const [status, setStatus] = useState<CloudStatus>();
  const [cloudUrl, setCloudUrl] = useState('');
  const [deviceName, setDeviceName] = useState<string>();
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<'read' | 'write'>();
  const [loading, setLoading] = useState(true);
  const writing = useRef(false);
  const cloud = status?.runtime_profile === 'cloud';
  const bound = !!status?.connected || !!status?.cloud_url;
  const locked = !status || loading || busy || !!error || !can(sdk, 'connect');
  useWebPresence(sdk, cloud);
  useEffect(() => registerCloseGuard?.(() => !writing.current), [registerCloseGuard]);

  const loadStatus = useCallback(async () => {
    const request = ++generation.current;
    try {
      const next = await sdk.routes.fetch<CloudStatus>('/cloud/status');
      if (request !== generation.current) return;
      if (typeof next?.connected !== 'boolean') throw Error('Incomplete status');
      reportIssue?.('read', false);
      reportIssue?.('write', false);
      setError(undefined);
      setStatus(next);
      if (next.cloud_url) setCloudUrl(endpoint(next.cloud_url));
      setDeviceName(previous => previous ?? next.device_name);
    } catch {
      if (request !== generation.current) return;
      reportIssue?.('read', true);
      setError(previous => previous ?? 'read');
    } finally {
      if (request === generation.current) setLoading(false);
    }
  }, [sdk, reportIssue]);
  const generation = useRefresh(loadStatus, !cloud && bound && !busy && !error ? status?.connected ? 5000 : 1500 : null);

  async function update(connect: boolean) {
    const url = endpoint(cloudUrl);
    if (locked || cloud || writing.current || (connect && (!url || !token.trim()))) return;
    const request = ++generation.current;
    writing.current = true;
    setBusy(true);
    const body: ConnectCloudRequest = {
      cloud_url: url, device_name: deviceName?.trim() || null, token: token.trim(), email: null, password: null,
    };
    setToken('');
    try {
      const result = connect
        ? await sdk.routes.fetch<CloudStatus>('/cloud/connect', post(body))
        : await sdk.routes.fetch<CloudStatus>('/cloud/disconnect', { method: 'POST' });
      if (request !== generation.current) return;
      if (typeof result?.connected !== 'boolean' ||
        (connect ? endpoint(result.cloud_url) !== url : result.connected || result.cloud_url)) {
        throw Error('Connection change unconfirmed');
      }
      setStatus(result);
      await loadStatus();
    } catch {
      if (request !== generation.current) return;
      reportIssue?.('write', true);
      setError('write');
    } finally {
      writing.current = false;
      setBusy(false);
    }
  }

  return <div style={{ display: 'grid', gap: 14, padding: 16, overflowWrap: 'anywhere' }}>
    <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
      <Cloud size={18} />
      <h3 style={{ margin: 0 }}>{zh ? '端云连接' : 'Cloud-Edge Connection'}</h3>
      <button type="button" data-testid="edge-refresh" disabled={busy || loading} onClick={() => { setLoading(true); void loadStatus(); }}>
        <RefreshCw size={14} /> {zh ? '刷新' : 'Refresh'}
      </button>
    </div>
    {error && <div role="alert" className="pill err">
      {error === 'write'
        ? zh ? '尚未确认连接更改结果，请刷新并核对当前状态。' : 'Connection change unconfirmed. Refresh to check the current state.'
        : zh ? '无法读取连接状态，请刷新后重试。' : 'Could not load connection status. Refresh to try again.'}
    </div>}
    {cloud ? <p>{zh
      ? '当前运行在云端。请在桌面端连接此云端，然后在「设备与远程任务」中查看已连接的设备。'
      : 'This is the Cloud host. Connect from the desktop app, then open Devices & Remote Tasks to see your devices.'}</p>
      : status && <>
        <div style={{ fontSize: 13, padding: 10, border: '1px solid var(--border-color, currentColor)', borderRadius: 6 }}>
          <div data-testid="edge-status">{zh ? '连接状态' : 'Connection'} · <strong>
            {status.connected ? zh ? '已连接' : 'Connected'
              : bound ? zh ? '等待建立连接' : 'Waiting for connection' : zh ? '未连接' : 'Disconnected'}
          </strong></div>
          {bound && <div>{endpoint(status.cloud_url)}</div>}
          <div>{zh ? '设备' : 'Device'} · {status.device_name} · <code>{status.device_id}</code></div>
          {bound && status.runtime_profile === 'desktop' && typeof status.allow_remote_dispatch === 'boolean'
            && <div data-testid="edge-dispatch-policy">
              {status.allow_remote_dispatch
                ? zh ? '已开启远程派发' : 'Remote dispatch enabled'
                : zh ? '已关闭远程派发' : 'Remote dispatch disabled'}
            </div>}
          {status.user_email && <div>{zh ? '账号' : 'Account'} · {status.user_email} ({status.tenant_id})</div>}
          {status.last_error && !error && <div role="status" className="pill warn">
            {zh ? '云端连接异常，请检查连接设置。' : 'Cloud connection issue. Check connection settings.'}
          </div>}
        </div>
        {can(sdk, 'connect') && (bound
          ? <button data-testid="edge-disconnect" type="button" disabled={locked} onClick={() => void update(false)}>
              <Unplug size={14} /> {zh ? '断开连接' : 'Disconnect'}
            </button>
          : <>
            <label style={field}>
              <span>{zh ? '云端地址' : 'Cloud Host URL'}</span>
              <input data-testid="edge-url" type="url" disabled={busy} value={cloudUrl}
                onChange={e => { setCloudUrl(e.target.value); setToken(''); }} placeholder="https://cloud.example.com" />
            </label>
            {cloudUrl.trim() && !endpoint(cloudUrl) && <div role="alert">
              {zh ? '请使用 HTTPS 地址或本机回环地址，不包含凭据或查询参数。'
                : 'Use an HTTPS or loopback URL without credentials or query parameters.'}
            </div>}
            <label style={field}>
              <span>{zh ? '设备名称' : 'Device Display Name'}</span>
              <input data-testid="edge-name" disabled={busy} value={deviceName ?? ''} onChange={e => setDeviceName(e.target.value)} />
            </label>
            <label style={field}>
              <span>{zh ? '云端 API 密钥或会话令牌' : 'Cloud API Key / Session Token'}</span>
              <input data-testid="edge-token" autoComplete="off" type="password" disabled={busy}
                value={token} onChange={e => setToken(e.target.value)} />
            </label>
            <button data-testid="edge-connect" type="button" disabled={locked || !endpoint(cloudUrl) || !token.trim()}
              onClick={() => void update(true)}>
              {busy ? zh ? '正在连接…' : 'Connecting…' : zh ? '连接云端' : 'Connect to Cloud'}
            </button>
          </>)}
      </>}
  </div>;
}

export const agistackUi = {
  sdkVersion: 1,
  views: {
    'execution-target-selector': ExecutionTargetSelector,
    'cloud-edge-devices': DevicesAndTasksView,
  },
  settings: { 'cloud-edge-settings': CloudEdgeSettingsView },
} satisfies ClientUiContributions;
