import type { CloudConnectionStatusDto as CloudStatus } from '@agistack/cloud-edge-contracts/generated/CloudConnectionStatusDto';
import type { ConnectCloudRequest } from '@agistack/cloud-edge-contracts/generated/ConnectCloudRequest';
import type { PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { Cloud, RefreshCw, Unplug } from 'lucide-react';
import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import { can, post, useRefresh, useWebPresence } from './edge';
import { translateCloudEdge, type CloudEdgeI18nKey } from './locale';

function endpoint(value: string | null | undefined): string {
  if (!value) return '';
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

const fieldStyle = { display: 'grid', gap: 4 } as const;

/**
 * Settings view (`cloud-edge-settings`): connects Desktop client to a Cloud Host,
 * displays tunnel and remote-dispatch policy status, and confirms disconnect via dialog.
 */
export function CloudEdgeSettingsView({
  sdk,
  section,
  onSave,
  registerCloseGuard,
  reportIssue,
}: PluginSettingsViewProps) {
  const { t, locale } = useI18n();
  const scopeLocale = usePluginScope(sdk).locale;
  const effectiveLocale = scopeLocale || locale;
  const hostT = locale === effectiveLocale ? t : undefined;
  const tr = (key: CloudEdgeI18nKey, params?: Record<string, string | number>) =>
    translateCloudEdge(key, effectiveLocale, hostT, params);

  const [status, setStatus] = useState<CloudStatus>();
  const [cloudUrl, setCloudUrl] = useState('');
  const [deviceName, setDeviceName] = useState<string>();
  const [authMode, setAuthMode] = useState<'token' | 'account'>('token');
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [token, setToken] = useState('');
  const [allowRemoteDispatch, setAllowRemoteDispatch] = useState<boolean>(
    section?.value?.allow_remote_dispatch !== false,
  );
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [confirmDisconnect, setConfirmDisconnect] = useState(false);
  const [error, setError] = useState<'read' | 'write'>();
  const writing = useRef(false);

  const cloud = status?.runtime_profile === 'cloud';
  const bound = !!status?.connected || !!status?.cloud_url;
  const canConnect = can(sdk, 'connect');
  const canPersistSettings = Boolean((section && onSave) || sdk.settings?.update);
  const locked = !status || loading || busy || !!error || !canConnect;

  useWebPresence(sdk, cloud);
  // The frame bridge publishes the guard's value when it is registered.
  useLayoutEffect(() => registerCloseGuard?.(() => !busy), [registerCloseGuard, busy]);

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
      setDeviceName((previous) => previous ?? next.device_name);
      if (next.user_email) setEmail((previous) => previous || next.user_email || '');
      if (typeof next.allow_remote_dispatch === 'boolean') {
        setAllowRemoteDispatch(next.allow_remote_dispatch);
      }
    } catch {
      if (request !== generation.current) return;
      reportIssue?.('read', true);
      setError((previous) => previous ?? 'read');
    } finally {
      if (request === generation.current) setLoading(false);
    }
  }, [sdk, reportIssue]);

  const generation = useRefresh(
    loadStatus,
    !cloud && bound && !busy && !error ? (status?.connected ? 5000 : 1500) : null,
  );

  const hasCredentials =
    authMode === 'token' ? Boolean(token.trim()) : Boolean(email.trim() && password);

  async function update(connect: boolean) {
    const url = endpoint(cloudUrl);
    if (locked || cloud || writing.current || (connect && (!url || !hasCredentials))) return;
    const request = ++generation.current;
    writing.current = true;
    setBusy(true);
    const body: ConnectCloudRequest = {
      cloud_url: url,
      device_name: deviceName?.trim() || null,
      token: authMode === 'token' ? token.trim() : null,
      email: authMode === 'account' ? email.trim() : null,
      password: authMode === 'account' ? password : null,
    };
    setToken('');
    setPassword('');
    try {
      const result = connect
        ? await sdk.routes.fetch<CloudStatus>('/cloud/connect', post(body))
        : await sdk.routes.fetch<CloudStatus>('/cloud/disconnect', { method: 'POST' });
      if (request !== generation.current) return;
      if (
        typeof result?.connected !== 'boolean' ||
        (connect ? endpoint(result.cloud_url) !== url : result.connected || result.cloud_url)
      ) {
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

  async function handleToggleRemoteDispatch(next: boolean) {
    if (locked || cloud || writing.current || !canPersistSettings) return;
    const request = ++generation.current;
    writing.current = true;
    setAllowRemoteDispatch(next);
    setBusy(true);
    try {
      if (section && onSave) {
        await onSave(section.plugin_id, {
          ...section.value,
          allow_remote_dispatch: next,
        });
      } else {
        await sdk.settings.update({ allow_remote_dispatch: next });
      }
      if (request !== generation.current) return;
      reportIssue?.('write', false);
      await loadStatus();
    } catch {
      if (request !== generation.current) return;
      setAllowRemoteDispatch(!next);
      reportIssue?.('write', true);
      setError('write');
    } finally {
      writing.current = false;
      setBusy(false);
    }
  }

  return (
    <div style={{ display: 'grid', gap: 14, padding: 16, overflowWrap: 'anywhere' }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Cloud size={18} />
          <h3 style={{ margin: 0 }}>{tr('cloudEdge.settingsTitle')}</h3>
        </div>
        <button
          type="button"
          className="btn sm"
          data-testid="edge-refresh"
          disabled={busy || loading}
          onClick={() => {
            setLoading(true);
            void loadStatus();
          }}
        >
          <RefreshCw size={14} /> {tr('cloudEdge.refresh')}
        </button>
      </div>

      {error && (
        <div role="alert" className="pill err">
          {error === 'write'
            ? tr('cloudEdge.statusWriteUnconfirmed')
            : tr('cloudEdge.statusLoadFailed')}
        </div>
      )}

      {cloud ? (
        <p style={{ margin: 0 }}>{tr('cloudEdge.cloudHostHint')}</p>
      ) : (
        status && (
          <>
            <div
              style={{
                fontSize: 13,
                padding: 10,
                border: '1px solid var(--border-subtle)',
                borderRadius: 6,
                display: 'grid',
                gap: 4,
              }}
            >
              <div data-testid="edge-status">
                {tr('cloudEdge.connectionLabel')} ·{' '}
                <strong>
                  {status.connected
                    ? tr('cloudEdge.connected')
                    : bound
                      ? tr('cloudEdge.waitingConnection')
                      : tr('cloudEdge.disconnected')}
                </strong>
              </div>
              {bound && status.cloud_url && <div>{endpoint(status.cloud_url)}</div>}
              {(status.device_name || status.device_id) && (
                <div>
                  {tr('cloudEdge.deviceLabel')}
                  {status.device_name ? ` · ${status.device_name}` : ''}
                  {status.device_id && (
                    <>
                      {' · '}
                      <code>{status.device_id}</code>
                    </>
                  )}
                </div>
              )}
              {bound &&
                status.runtime_profile === 'desktop' &&
                typeof status.allow_remote_dispatch === 'boolean' && (
                  <div data-testid="edge-dispatch-policy">
                    {status.allow_remote_dispatch
                      ? tr('cloudEdge.remoteDispatchEnabled')
                      : tr('cloudEdge.remoteDispatchDisabled')}
                  </div>
                )}
              {status.user_email && (
                <div>
                  {tr('cloudEdge.accountLabel')} · {status.user_email}
                  {status.tenant_id ? ` (${status.tenant_id})` : ''}
                </div>
              )}
              {status.last_error && !error && (
                <div role="status" className="pill warn">
                  {tr('cloudEdge.connectionIssue')}
                </div>
              )}
            </div>

            {canConnect && canPersistSettings && (
              <label style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 13 }}>
                <input
                  type="checkbox"
                  checked={allowRemoteDispatch}
                  disabled={locked}
                  onChange={(e) => void handleToggleRemoteDispatch(e.target.checked)}
                />
                <span>{tr('cloudEdge.allowRemoteDispatch')}</span>
              </label>
            )}

            {canConnect &&
              (bound ? (
                <div>
                  <button
                    data-testid="edge-disconnect"
                    type="button"
                    className="btn danger"
                    disabled={locked}
                    onClick={() => setConfirmDisconnect(true)}
                  >
                    <Unplug size={14} /> {tr('cloudEdge.disconnect')}
                  </button>
                </div>
              ) : (
                <>
                  <label style={fieldStyle}>
                    <span>{tr('cloudEdge.cloudUrlLabel')}</span>
                    <input
                      data-testid="edge-url"
                      className="text-input"
                      type="url"
                      disabled={busy}
                      value={cloudUrl}
                      onChange={(e) => {
                        setCloudUrl(e.target.value);
                        setToken('');
                        setPassword('');
                      }}
                      placeholder={tr('cloudEdge.cloudUrlPlaceholder')}
                    />
                  </label>
                  {cloudUrl.trim() && !endpoint(cloudUrl) && (
                    <div role="alert" style={{ color: 'var(--danger-text)', fontSize: 12.5 }}>
                      {tr('cloudEdge.cloudUrlInvalid')}
                    </div>
                  )}
                  <label style={fieldStyle}>
                    <span>{tr('cloudEdge.deviceNameLabel')}</span>
                    <input
                      data-testid="edge-name"
                      className="text-input"
                      disabled={busy}
                      value={deviceName ?? ''}
                      onChange={(e) => setDeviceName(e.target.value)}
                      placeholder={tr('cloudEdge.deviceNamePlaceholder')}
                    />
                  </label>

                  <div className="segmented-control" role="tablist">
                    <button
                      type="button"
                      role="tab"
                      aria-selected={authMode === 'token'}
                      className={authMode === 'token' ? 'active' : ''}
                      disabled={busy}
                      onClick={() => setAuthMode('token')}
                    >
                      {tr('cloudEdge.authModeToken')}
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={authMode === 'account'}
                      className={authMode === 'account' ? 'active' : ''}
                      disabled={busy}
                      onClick={() => setAuthMode('account')}
                    >
                      {tr('cloudEdge.authModeAccount')}
                    </button>
                  </div>

                  {authMode === 'token' ? (
                    <label style={fieldStyle}>
                      <span>{tr('cloudEdge.tokenLabel')}</span>
                      <input
                        data-testid="edge-token"
                        className="text-input"
                        autoComplete="off"
                        type="password"
                        disabled={busy}
                        value={token}
                        onChange={(e) => setToken(e.target.value)}
                        placeholder={tr('cloudEdge.tokenPlaceholder')}
                      />
                    </label>
                  ) : (
                    <>
                      <label style={fieldStyle}>
                        <span>{tr('cloudEdge.emailLabel')}</span>
                        <input
                          type="email"
                          className="text-input"
                          disabled={busy}
                          value={email}
                          onChange={(e) => setEmail(e.target.value)}
                          placeholder={tr('cloudEdge.emailPlaceholder')}
                        />
                      </label>
                      <label style={fieldStyle}>
                        <span>{tr('cloudEdge.passwordLabel')}</span>
                        <input
                          type="password"
                          className="text-input"
                          autoComplete="off"
                          disabled={busy}
                          value={password}
                          onChange={(e) => setPassword(e.target.value)}
                          placeholder={tr('cloudEdge.passwordPlaceholder')}
                        />
                      </label>
                    </>
                  )}

                  <div>
                    <button
                      data-testid="edge-connect"
                      type="button"
                      className="btn primary"
                      disabled={locked || !endpoint(cloudUrl) || !hasCredentials}
                      onClick={() => void update(true)}
                    >
                      {busy ? tr('cloudEdge.connecting') : tr('cloudEdge.connect')}
                    </button>
                  </div>
                </>
              ))}
          </>
        )
      )}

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
          void update(false);
        }}
      />
    </div>
  );
}
