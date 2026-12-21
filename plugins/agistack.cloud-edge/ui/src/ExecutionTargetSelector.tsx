import { useCallback, useEffect, useState } from 'react';
import { Cloud, Laptop } from 'lucide-react';
import { useI18n, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { CloudConnectionStatusDto } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { ExecutionTarget } from '@agistack/cloud-edge-contracts/generated/ExecutionTarget';
import type { UserDeviceDto } from '@agistack/cloud-edge-contracts/generated/UserDeviceDto';
import { translateCloudEdge, type CloudEdgeI18nKey } from './locale';

const DRAFT_TARGET_STORAGE_KEY = 'agistack.cloud_edge.draft_target';

function readDraftTarget(): ExecutionTarget {
  try {
    const raw = window.localStorage.getItem(DRAFT_TARGET_STORAGE_KEY);
    if (!raw) return { mode: 'local' };
    const parsed = JSON.parse(raw) as Partial<ExecutionTarget> & { device_id?: string };
    if (parsed.mode === 'cloud') return { mode: 'cloud' };
    if (parsed.mode === 'device' && typeof parsed.device_id === 'string' && parsed.device_id) {
      return { mode: 'device', device_id: parsed.device_id };
    }
  } catch {
    // Ignore storage unavailability in restricted contexts.
  }
  return { mode: 'local' };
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
  const { t, locale } = useI18n();
  const tr = (key: CloudEdgeI18nKey, params?: Record<string, string | number>) =>
    translateCloudEdge(key, locale, t, params);
  const effectiveSessionId = sessionId ?? sdk.scope.getSnapshot().sessionId ?? null;
  const [draftTarget, setDraftTarget] = useState<ExecutionTarget>(() => readDraftTarget());
  const [target, setTarget] = useState<ExecutionTarget>(draftTarget);
  const [devices, setDevices] = useState<UserDeviceDto[]>([]);
  const [cloudConnected, setCloudConnected] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const persistDraftTarget = useCallback((next: ExecutionTarget) => {
    setDraftTarget(next);
    try {
      window.localStorage.setItem(DRAFT_TARGET_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // Ignore storage unavailability in restricted contexts.
    }
  }, []);

  const refresh = useCallback(async () => {
    try {
      const [st, devData] = await Promise.all([
        sdk.routes.fetch<CloudConnectionStatusDto>('/cloud/status'),
        sdk.routes.fetch<{ devices?: UserDeviceDto[] }>('/devices'),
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
      } else {
        setTarget(readDraftTarget());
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
    const previousTarget = target;
    const next: ExecutionTarget =
      value === 'cloud'
        ? { mode: 'cloud' }
        : value.startsWith('device:')
          ? { mode: 'device', device_id: value.slice('device:'.length) }
          : { mode: 'local' };
    setError(null);
    setTarget(next);
    if (!effectiveSessionId) {
      persistDraftTarget(next);
      return;
    }
    try {
      await sdk.routes.fetch(`/sessions/${encodeURIComponent(effectiveSessionId)}/target`, {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(next),
      });
      persistDraftTarget(next);
    } catch {
      setTarget(previousTarget);
      setError(tr('cloudEdge.targetUpdateFailed'));
    }
  };

  const onlineDevices = devices.filter((d) => d.status !== 'offline' && d.kind !== 'web');

  return (
    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
      <label
        className="session-action-btn"
        title={tr('cloudEdge.targetTitle')}
        style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 12 }}
      >
        {target.mode === 'cloud' ? <Cloud size={13} /> : <Laptop size={13} />}
        <select
          aria-label={tr('cloudEdge.targetAria')}
          value={encodedValue}
          onChange={(e) => void onChange(e.target.value)}
          style={{ background: 'transparent', border: 'none', color: 'inherit', fontSize: 12 }}
        >
          <option value="local">{tr('cloudEdge.local')}</option>
          <option value="cloud">
            {cloudConnected ? tr('cloudEdge.cloud') : tr('cloudEdge.cloudDisconnected')}
          </option>
          {onlineDevices.map((d) => (
            <option key={d.device_id} value={`device:${d.device_id}`}>
              {tr('cloudEdge.deviceOption', { name: d.device_name, platform: d.platform })}
            </option>
          ))}
        </select>
      </label>
      {error && (
        <span role="alert" style={{ color: 'var(--danger-text)', fontSize: 11.5 }}>
          {error}
        </span>
      )}
    </span>
  );
}
