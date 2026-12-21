import React, { useCallback, useEffect, useState } from 'react';
import { Globe, Hand, Play, RefreshCw } from 'lucide-react';
import { useI18n, usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { translateBrowser, type BrowserI18nKey } from './locale';

interface BrowserStatusResponse {
  connected?: boolean;
  mounted?: boolean;
  bridge_url?: string;
  current_url?: string;
  page_title?: string;
  preview_data_url?: string;
  server?: string;
  error?: string;
}

export interface BrowserLiveTabProps {
  sdk: PluginUiSdk;
}

export function BrowserLiveTab({ sdk }: BrowserLiveTabProps): React.JSX.Element {
  const { t, locale } = useI18n();
  const { sessionId } = usePluginScope(sdk);
  const tr = (key: BrowserI18nKey) => translateBrowser(key, locale, t);

  const [status, setStatus] = useState<BrowserStatusResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [takenOver, setTakenOver] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadStatus = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await sdk.routes.fetch<BrowserStatusResponse>('/status');
      setStatus(data ?? null);
    } catch {
      setError(tr('browser.live.statusUnavailable'));
    } finally {
      setLoading(false);
    }
  }, [sdk, locale, t]);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  const handleStopAndTakeOver = async (): Promise<void> => {
    setTakenOver(true);
    setNotice(tr('browser.live.takeoverNotice'));
    setError(null);
    try {
      await sdk.events.publish('browser.automation.takeover', {
        session_id: sessionId,
        action: 'stop_and_take_over',
      });
    } catch {
      // Publishing takeover intent is best-effort if event topic is not declared.
    }
  };

  const handleResume = async (): Promise<void> => {
    setTakenOver(false);
    setNotice(tr('browser.live.resumedNotice'));
    await loadStatus();
  };

  const connected = Boolean(status?.connected);

  return (
    <div
      data-testid="browser-live-tab"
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
          <Globe size={16} />
          <strong>{tr('browser.live.title')}</strong>
          <span className={takenOver ? 'pill warn' : connected ? 'pill ok' : 'pill'}>
            {takenOver
              ? tr('browser.live.takenOver')
              : connected
                ? tr('browser.live.connected')
                : tr('browser.live.disconnected')}
          </span>
        </div>

        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          <button
            type="button"
            className="btn sm"
            disabled={loading}
            onClick={() => void loadStatus()}
          >
            <RefreshCw size={12} />
            {tr('browser.live.refresh')}
          </button>
          {takenOver ? (
            <button
              type="button"
              className="btn sm primary"
              data-testid="browser-resume-btn"
              onClick={() => void handleResume()}
            >
              <Play size={12} />
              {tr('browser.live.resumeAutomation')}
            </button>
          ) : (
            <button
              type="button"
              className="btn sm danger"
              data-testid="browser-stop-takeover-btn"
              onClick={() => void handleStopAndTakeOver()}
            >
              <Hand size={12} />
              {tr('browser.live.stopTakeOver')}
            </button>
          )}
        </div>
      </div>

      {notice && (
        <div role="status" className="pill warn">
          {notice}
        </div>
      )}

      {error && (
        <div role="alert" style={{ color: 'var(--danger-text)', fontSize: 12.5 }}>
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
          {tr('browser.live.sidecarStatus')}:{' '}
          <strong>{status?.server ?? 'agistack-browser-mcp'}</strong>
        </div>
        {status?.bridge_url && (
          <div>
            {tr('browser.live.bridgeUrl')}: <span>{status.bridge_url}</span>
          </div>
        )}
        <div>
          {tr('browser.live.sessionLabel')}:{' '}
          <span>{sessionId ?? tr('browser.live.noSession')}</span>
        </div>
        {status?.current_url && (
          <div style={{ color: 'var(--text-secondary)', wordBreak: 'break-all' }}>
            {status.page_title ? `${status.page_title} · ` : ''}
            {status.current_url}
          </div>
        )}
      </div>

      {status?.preview_data_url ? (
        <div
          style={{
            border: '1px solid var(--border-subtle)',
            borderRadius: 8,
            overflow: 'hidden',
            background: 'var(--bg-surface)',
          }}
        >
          <img
            src={status.preview_data_url}
            alt={tr('browser.live.previewAlt')}
            style={{ width: '100%', height: 'auto', display: 'block' }}
          />
        </div>
      ) : (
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
          {tr('browser.live.noPreview')}
        </div>
      )}
    </div>
  );
}
