import { useCallback, useEffect, useState } from 'react';
import { Cloud, Unplug } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { useI18n, type PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { CloudConnectionStatusDto } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { ConnectCloudRequest } from '@agistack/cloud-edge-contracts/generated/ConnectCloudRequest';
import { translateCloudEdge, type CloudEdgeI18nKey } from './locale';

/**
 * Settings view (`cloud-edge-settings`): connects Desktop client to a Cloud Host
 * via token or email+password login and configures remote task dispatch policy.
 */
export function CloudEdgeSettingsView({ sdk, section, onSave }: PluginSettingsViewProps) {
  const { t, locale } = useI18n();
  const tr = (key: CloudEdgeI18nKey, params?: Record<string, string | number>) =>
    translateCloudEdge(key, locale, t, params);
  const [status, setStatus] = useState<CloudConnectionStatusDto | null>(null);
  const [cloudUrl, setCloudUrl] = useState('');
  const [deviceName, setDeviceName] = useState('');
  const [authMode, setAuthMode] = useState<'token' | 'account'>('account');
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [token, setToken] = useState('');
  const [allowRemoteDispatch, setAllowRemoteDispatch] = useState<boolean>(
    section?.value?.allow_remote_dispatch !== false,
  );
  const [busy, setBusy] = useState(false);
  const [confirmDisconnect, setConfirmDisconnect] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const loadStatus = useCallback(async () => {
    try {
      const st = await sdk.routes.fetch<CloudConnectionStatusDto>('/cloud/status');
      if (st) {
        setStatus(st);
        if (st.cloud_url) setCloudUrl(st.cloud_url);
        if (st.device_name) setDeviceName(st.device_name);
        if (st.user_email) setEmail(st.user_email);
        setAllowRemoteDispatch(st.allow_remote_dispatch);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [sdk]);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  const handleToggleRemoteDispatch = async (next: boolean) => {
    setAllowRemoteDispatch(next);
    setError(null);
    try {
      if (section && onSave) {
        await onSave(section.plugin_id, {
          ...section.value,
          allow_remote_dispatch: next,
        });
      } else {
        await sdk.settings.update({ allow_remote_dispatch: next });
      }
    } catch (e) {
      setAllowRemoteDispatch(!next);
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleConnect = async () => {
    setBusy(true);
    setError(null);
    try {
      const body: ConnectCloudRequest = {
        cloud_url: cloudUrl.trim(),
        token: authMode === 'token' ? (token.trim() || null) : null,
        email: authMode === 'account' ? (email.trim() || null) : null,
        password: authMode === 'account' ? (password || null) : null,
        device_name: deviceName.trim() || null,
      };
      await sdk.routes.fetch('/cloud/connect', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
      });
      setToken('');
      setPassword('');
      await loadStatus();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleDisconnect = async () => {
    setBusy(true);
    setError(null);
    try {
      await sdk.routes.fetch('/cloud/disconnect', { method: 'POST' });
      await loadStatus();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14, padding: 16 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <Cloud size={18} />
        <h3 style={{ margin: 0 }}>{tr('cloudEdge.settingsTitle')}</h3>
      </div>

      {status && (
        <div
          style={{
            fontSize: 13,
            padding: 10,
            border: '1px solid var(--border-subtle)',
            borderRadius: 6,
          }}
        >
          <div>
            {tr('cloudEdge.profileLabel')}: <strong>{status.runtime_profile}</strong> ·{' '}
            {tr('cloudEdge.tunnelLabel')}: <strong>{status.tunnel_state}</strong>
          </div>
          <div>
            {tr('cloudEdge.deviceIdLabel')}: <code>{status.device_id}</code> ({status.device_name})
          </div>
          {status.user_email && (
            <div>
              {tr('cloudEdge.accountLabel')}: {status.user_email} ({tr('cloudEdge.tenantLabel')}:{' '}
              {status.tenant_id})
            </div>
          )}
          {status.last_error && (
            <div style={{ color: 'var(--danger-text)' }}>{status.last_error}</div>
          )}
        </div>
      )}

      {error && (
        <div role="alert" style={{ color: 'var(--danger-text)', fontSize: 13 }}>
          {error}
        </div>
      )}

      <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
        <span>{tr('cloudEdge.cloudUrlLabel')}</span>
        <input
          className="text-input"
          value={cloudUrl}
          onChange={(e) => setCloudUrl(e.target.value)}
          placeholder={tr('cloudEdge.cloudUrlPlaceholder')}
        />
      </label>
      <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
        <span>{tr('cloudEdge.deviceNameLabel')}</span>
        <input
          className="text-input"
          value={deviceName}
          onChange={(e) => setDeviceName(e.target.value)}
          placeholder={tr('cloudEdge.deviceNamePlaceholder')}
        />
      </label>

      <div className="segmented-control" role="tablist">
        <button
          type="button"
          role="tab"
          aria-selected={authMode === 'account'}
          className={authMode === 'account' ? 'active' : ''}
          onClick={() => setAuthMode('account')}
        >
          {tr('cloudEdge.authModeAccount')}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={authMode === 'token'}
          className={authMode === 'token' ? 'active' : ''}
          onClick={() => setAuthMode('token')}
        >
          {tr('cloudEdge.authModeToken')}
        </button>
      </div>

      {authMode === 'account' ? (
        <>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudEdge.emailLabel')}</span>
            <input
              type="email"
              className="text-input"
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder={tr('cloudEdge.emailPlaceholder')}
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudEdge.passwordLabel')}</span>
            <input
              type="password"
              className="text-input"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder={tr('cloudEdge.passwordPlaceholder')}
            />
          </label>
        </>
      ) : (
        <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          <span>{tr('cloudEdge.tokenLabel')}</span>
          <input
            type="password"
            className="text-input"
            value={token}
            onChange={(e) => setToken(e.target.value)}
            placeholder={tr('cloudEdge.tokenPlaceholder')}
          />
        </label>
      )}

      <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13 }}>
        <input
          type="checkbox"
          checked={allowRemoteDispatch}
          disabled={busy}
          onChange={(e) => void handleToggleRemoteDispatch(e.target.checked)}
        />
        <span>{tr('cloudEdge.allowRemoteDispatch')}</span>
      </label>

      <div style={{ display: 'flex', gap: 8 }}>
        <button
          type="button"
          className="btn primary"
          disabled={busy || !cloudUrl.trim()}
          onClick={() => void handleConnect()}
        >
          {busy ? tr('cloudEdge.connecting') : tr('cloudEdge.connect')}
        </button>
        {status?.connected && (
          <button
            type="button"
            className="btn danger"
            disabled={busy}
            onClick={() => setConfirmDisconnect(true)}
          >
            <Unplug size={14} /> {tr('cloudEdge.disconnect')}
          </button>
        )}
      </div>

      <ConfirmDialog
        open={confirmDisconnect}
        destructive
        title={tr('cloudEdge.disconnectTitle')}
        description={tr('cloudEdge.disconnectDesc')}
        confirmLabel={tr('cloudEdge.disconnect')}
        cancelLabel={tr('cloudEdge.cancel')}
        onCancel={() => setConfirmDisconnect(false)}
        onConfirm={() => {
          setConfirmDisconnect(false);
          void handleDisconnect();
        }}
      />
    </div>
  );
}
