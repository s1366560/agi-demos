import type { CloudConnectionStatusDto } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { ExecutionTarget } from '@agistack/cloud-edge-contracts/generated/ExecutionTarget';
import type { UserDeviceDto } from '@agistack/cloud-edge-contracts/generated/UserDeviceDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import { Cloud, Laptop, Monitor } from 'lucide-react';
import { useCallback, useState } from 'react';
import {
  account,
  available,
  can,
  canReach,
  deviceLabel,
  post,
  useRefresh,
  useWebPresence,
} from './edge';
import { translateCloudEdge, type CloudEdgeI18nKey } from './locale';

type Props = { sdk: PluginUiSdk; sessionId?: string | null };
type Selection = { session_id: string; target: ExecutionTarget };

function encode(target: ExecutionTarget): string {
  if (target?.mode === 'device' && target.device_id) return 'device:' + target.device_id;
  if (target?.mode === 'cloud' || target?.mode === 'local') return target.mode;
  throw Error('Invalid execution target');
}

/**
 * Composer toolbar slot (`composer.toolbar`): chooses Local, Cloud, or a reachable
 * user device for the active session, preserving confirmed server state across polls.
 */
export function ExecutionTargetSelector({ sdk, sessionId }: Props) {
  const scope = usePluginScope(sdk);
  const id = sessionId === undefined ? scope.sessionId : sessionId;
  return (
    <SessionTarget
      key={JSON.stringify([account(sdk), id])}
      sdk={sdk}
      id={id}
      scopeLocale={scope.locale}
    />
  );
}

function SessionTarget({
  sdk,
  id,
  scopeLocale,
}: {
  sdk: PluginUiSdk;
  id: string | null;
  scopeLocale: string;
}) {
  const { t, locale } = useI18n();
  const effectiveLocale = scopeLocale || locale;
  const zh = effectiveLocale.startsWith('zh');
  const hostT = locale === effectiveLocale ? t : undefined;
  const tr = (key: CloudEdgeI18nKey, params?: Record<string, string | number>) =>
    translateCloudEdge(key, effectiveLocale, hostT, params);

  const [state, setState] = useState<{
    status: CloudConnectionStatusDto;
    devices: UserDeviceDto[];
    value: string;
  }>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<'read' | 'write'>();
  const path = id ? '/sessions/' + encodeURIComponent(id) + '/target' : null;

  const refresh = useCallback(async () => {
    const request = ++generation.current;
    try {
      const [status, data, selection] = await Promise.all([
        sdk.routes.fetch<CloudConnectionStatusDto>('/cloud/status'),
        sdk.routes.fetch<{ devices: UserDeviceDto[] }>('/devices'),
        path ? sdk.routes.fetch<Selection>(path) : null,
      ]);
      if (request !== generation.current) return;
      if (
        typeof status?.connected !== 'boolean' ||
        !Array.isArray(data?.devices) ||
        (path && selection?.session_id !== id)
      ) {
        throw Error('Missing selection');
      }
      setState({
        status,
        devices: available(data.devices, status),
        value: selection ? encode(selection.target) : '',
      });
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
  const missing = value.startsWith('device:') && !devices.some((d) => 'device:' + d.device_id === value);
  const locked = !id || !state || !!error || saving || !can(sdk, 'dispatch');

  async function change(next: string) {
    if (locked || !path || next === value || (next === 'cloud' && !online)) return;
    if (next !== 'cloud' && next !== 'local' && !devices.some((d) => 'device:' + d.device_id === next)) {
      return;
    }
    const target: ExecutionTarget =
      next === 'cloud' || next === 'local'
        ? { mode: next }
        : { mode: 'device', device_id: next.slice(7) };
    const request = ++generation.current;
    setSaving(true);
    try {
      const saved = await sdk.routes.fetch<Selection>(path, { ...post(target), method: 'PUT' });
      if (saved?.session_id !== id || encode(saved.target) !== next) {
        throw Error('Target not confirmed');
      }
      if (generation.current === request) {
        setState((previous) => previous && { ...previous, value: next });
      }
    } catch {
      if (generation.current === request) setError('write');
    } finally {
      if (generation.current === request) setSaving(false);
    }
  }

  const label = tr('cloudEdge.targetAria');
  const Icon = value.startsWith('device:') ? Monitor : value === 'cloud' || cloud ? Cloud : Laptop;

  return (
    <>
      <label
        className="session-action-btn"
        title={tr('cloudEdge.targetTitle')}
        style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 12, minWidth: 0 }}
      >
        <Icon size={13} />
        <select
          data-testid="edge-target"
          aria-label={label}
          disabled={locked}
          value={value}
          onChange={(e) => void change(e.target.value)}
          style={{
            background: 'transparent',
            border: 'none',
            color: 'inherit',
            fontSize: 12,
            maxWidth: 170,
          }}
        >
          {!value && (
            <option value="">
              {!id ? tr('cloudEdge.startSession') : tr('cloudEdge.targetPlaceholder')}
            </option>
          )}
          <option value="local">{cloud ? tr('cloudEdge.cloud') : tr('cloudEdge.local')}</option>
          {(!cloud || value === 'cloud') && (
            <option value="cloud" disabled={!online}>
              {online ? tr('cloudEdge.cloud') : tr('cloudEdge.cloudDisconnected')}
            </option>
          )}
          {missing && (
            <option disabled value={value}>
              {tr('cloudEdge.deviceUnavailable')}
            </option>
          )}
          {devices.map((d) => {
            const name = deviceLabel(d, state?.status, zh);
            return (
              <option key={d.device_id} value={'device:' + d.device_id}>
                {d.platform
                  ? tr('cloudEdge.deviceOption', { name, platform: d.platform })
                  : tr('cloudEdge.deviceOptionNoPlatform', { name })}
              </option>
            );
          })}
        </select>
      </label>
      {error && (
        <span
          role="alert"
          className="pill err"
          style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}
        >
          {error === 'write'
            ? tr('cloudEdge.targetWriteUnconfirmed')
            : tr('cloudEdge.targetUnavailable')}
          <button type="button" className="btn sm" onClick={() => void refresh()}>
            {tr('cloudEdge.refresh')}
          </button>
        </span>
      )}
    </>
  );
}
