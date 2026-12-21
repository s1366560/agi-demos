import React, { useCallback, useEffect, useState } from 'react';
import { Hand, Monitor, RefreshCw } from 'lucide-react';
import { useI18n, usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { CuaStatusDto } from '@agistack/cua-contracts/generated/CuaStatusDto';
import { fetchCuaStatus, resetCuaSession } from './cuaApi';
import { translateCua, type CuaI18nKey } from './locale';

export interface CuaLiveTabProps {
  sdk: PluginUiSdk;
}

export function CuaLiveTab({ sdk }: CuaLiveTabProps): React.JSX.Element {
  const { locale: scopeLocale, sessionId } = usePluginScope(sdk);
  const { t, locale: i18nLocale } = useI18n();
  const activeLocale = scopeLocale || i18nLocale || 'en';
  const tr = (key: CuaI18nKey) => translateCua(key, activeLocale, t);

  const [status, setStatus] = useState<CuaStatusDto | null>(null);
  const [loading, setLoading] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadStatus = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const next = await fetchCuaStatus(sdk);
      setStatus(next);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [sdk]);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  const handleStopAndTakeOver = async (): Promise<void> => {
    if (stopping) return;
    setStopping(true);
    setError(null);
    setNotice(null);
    try {
      await resetCuaSession(sdk, sessionId);
      setNotice(tr('cua.live.resetDone'));
      await loadStatus();
    } catch {
      setError(tr('cua.live.resetFailed'));
    } finally {
      setStopping(false);
    }
  };

  return (
    <div
      data-testid="cua-live-tab"
      style={{ display: 'flex', flexDirection: 'column', gap: 12, padding: 12 }}
    >
      <div
        style={{
          display: 'flex',
          justifyContent: 'space-between',
          alignItems: 'center',
          gap: 8,
          flexWrap: 'wrap',
        }}
      >
        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
          <Monitor size={16} />
          <strong>{tr('cua.live.title')}</strong>
          <span className={status?.connected ? 'pill ok' : 'pill'}>
            {status?.connected ? tr('cua.live.connected') : tr('cua.live.disconnected')}
          </span>
        </div>

        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          <button
            type="button"
            className="btn sm"
            disabled={loading || stopping}
            onClick={() => void loadStatus()}
          >
            <RefreshCw size={12} />
            {tr('cua.refresh')}
          </button>
          <button
            type="button"
            className="btn sm danger"
            data-testid="cua-stop-takeover-btn"
            disabled={stopping}
            onClick={() => void handleStopAndTakeOver()}
          >
            <Hand size={12} />
            {stopping ? tr('cua.live.stopping') : tr('cua.live.stopTakeOver')}
          </button>
        </div>
      </div>

      {notice && (
        <div role="status" className="cua-notice">
          {notice}
        </div>
      )}

      {error && (
        <div role="alert" className="cua-error-banner">
          {error}
        </div>
      )}

      <div
        className="mono"
        style={{
          display: 'flex',
          flexDirection: 'column',
          gap: 4,
          fontSize: 12,
          padding: 10,
          border: '1px solid var(--border-subtle)',
          borderRadius: 6,
          background: 'var(--bg-subcard)',
        }}
      >
        <div>
          {tr('cua.live.providerLabel')}:{' '}
          <strong>{status?.provider_name ?? tr('cua.providerNone')}</strong>
        </div>
        <div>
          {tr('cua.live.platformLabel')}: <strong>{status?.platform ?? 'unknown'}</strong>
        </div>
        <div>
          {tr('cua.live.inputPolicyLabel')}:{' '}
          <strong>
            {status?.system_input_blocked ? tr('cua.live.inputBlocked') : tr('cua.live.inputAllowed')}
          </strong>
        </div>
        <div>
          {tr('cua.live.activeSessionsLabel')}: <strong>{status?.active_sessions ?? 0}</strong>
        </div>
      </div>

      <div
        style={{
          padding: 20,
          border: '1px dashed var(--border-subtle)',
          borderRadius: 8,
          color: 'var(--text-muted)',
          fontSize: 12.5,
          textAlign: 'center',
        }}
      >
        {tr('cua.live.noPreview')}
      </div>
    </div>
  );
}
