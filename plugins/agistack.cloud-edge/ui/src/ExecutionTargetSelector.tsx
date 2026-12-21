import type { CloudConnectionStatusDto } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { ExecutionTarget } from '@agistack/cloud-edge-contracts/generated/ExecutionTarget';
import type { UserDeviceDto } from '@agistack/cloud-edge-contracts/generated/UserDeviceDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { usePluginScope } from '@agistack/plugin-ui-sdk';
import { Cloud, Laptop, Monitor } from 'lucide-react';
import { useCallback, useState } from 'react';
import { account, available, can, canReach, deviceLabel, post, useRefresh, useWebPresence } from './edge';

type Props = { sdk: PluginUiSdk; sessionId?: string | null };
type Selection = { session_id: string; target: ExecutionTarget };

function encode(target: ExecutionTarget) {
  if (target?.mode === 'device' && target.device_id) return 'device:' + target.device_id;
  if (target?.mode === 'cloud' || target?.mode === 'local') return target.mode;
  throw Error('Invalid execution target');
}

export function ExecutionTargetSelector({ sdk, sessionId }: Props) {
  const scope = usePluginScope(sdk);
  const id = sessionId === undefined ? scope.sessionId : sessionId;
  return <SessionTarget key={JSON.stringify([account(sdk), id])} sdk={sdk} id={id} zh={scope.locale.startsWith('zh')} />;
}

function SessionTarget({ sdk, id, zh }: { sdk: PluginUiSdk; id: string | null; zh: boolean }) {
  const [state, setState] = useState<{ status: CloudConnectionStatusDto; devices: UserDeviceDto[]; value: string }>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<'read' | 'write'>();
  const path = id && '/sessions/' + encodeURIComponent(id) + '/target';
  const refresh = useCallback(async () => {
    const request = ++generation.current;
    try {
      const [status, data, selection] = await Promise.all([
        sdk.routes.fetch<CloudConnectionStatusDto>('/cloud/status'),
        sdk.routes.fetch<{ devices: UserDeviceDto[] }>('/devices'),
        path ? sdk.routes.fetch<Selection>(path) : null,
      ]);
      if (request !== generation.current) return;
      if (typeof status?.connected !== 'boolean' || !Array.isArray(data?.devices) ||
          (path && selection?.session_id !== id)) throw Error('Missing selection');
      setState({ status, devices: available(data.devices, status), value: selection ? encode(selection.target) : '' });
      setError(undefined);
    } catch {
      if (request === generation.current) setError('read');
    }
  }, [sdk, path, id]);
  const generation = useRefresh(refresh, saving || error === 'write' ? null : 5000);
  const cloud = state?.status.runtime_profile === 'cloud';
  useWebPresence(sdk, cloud);
  const devices = state && canReach(state.status) ? state.devices : [];
  const online = !cloud && !!state?.status.connected;
  const value = state?.value ?? '';
  const missing = value.startsWith('device:') && !devices.some(d => 'device:' + d.device_id === value);
  const locked = !id || !state || !!error || saving || !can(sdk, 'dispatch');

  async function change(next: string) {
    if (locked || !path || next === value || (next === 'cloud' && !online)) return;
    if (next !== 'cloud' && next !== 'local' && !devices.some(d => 'device:' + d.device_id === next)) return;
    const target: ExecutionTarget = next === 'cloud' || next === 'local'
      ? { mode: next } : { mode: 'device', device_id: next.slice(7) };
    const request = ++generation.current;
    setSaving(true);
    try {
      const saved = await sdk.routes.fetch<Selection>(path, { ...post(target), method: 'PUT' });
      if (saved?.session_id !== id || encode(saved.target) !== next) throw Error('Target not confirmed');
      if (generation.current === request) setState(previous => previous && { ...previous, value: next });
    } catch {
      if (generation.current === request) setError('write');
    } finally {
      if (generation.current === request) setSaving(false);
    }
  }

  const label = zh ? '执行位置' : 'Execution target';
  const Icon = value.startsWith('device:') ? Monitor : value === 'cloud' || cloud ? Cloud : Laptop;
  return <>
    <label className="session-action-btn" title={label}
      style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 12, minWidth: 0 }}>
      <Icon size={13} />
      <select data-testid="edge-target" aria-label={label} disabled={locked} value={value}
        onChange={e => void change(e.target.value)}
        style={{ background: 'transparent', border: 'none', color: 'inherit', fontSize: 12, maxWidth: 170 }}>
        {!value && <option value="">{!id ? zh ? '先创建会话' : 'Start a session' : zh ? '执行位置' : 'Target'}</option>}
        <option value="local">{cloud ? zh ? '云端' : 'Cloud' : zh ? '本地' : 'Local'}</option>
        {(!cloud || value === 'cloud') && <option value="cloud" disabled={!online}>
          {online ? zh ? '云端' : 'Cloud' : zh ? '云端（未连接）' : 'Cloud (Disconnected)'}
        </option>}
        {missing && <option disabled value={value}>{zh ? '目标设备不可用' : 'Device unavailable'}</option>}
        {devices.map(d => <option key={d.device_id} value={'device:' + d.device_id}>
          {zh ? '设备' : 'Device'} · {deviceLabel(d, state?.status, zh)} ({d.platform})
        </option>)}
      </select>
    </label>
    {error && <span role="alert" className="pill err">
      {error === 'write' ? zh ? '执行位置更改未确认' : 'Change unconfirmed' : zh ? '无法确认执行位置' : 'Target unavailable'}
      <button type="button" onClick={() => void refresh()}>{zh ? '刷新' : 'Refresh'}</button>
    </span>}
  </>;
}
