import React, { createContext, useContext, useEffect, useRef, useState } from 'react';
import { usePanel } from '@/host/notifications/panels';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { CheckCircle2, Download, Loader2, RefreshCw, XCircle } from 'lucide-react';

import type { BootstrapStateDto } from '@/generated/BootstrapStateDto';

// Keep polling in the shell as tabs change. Render setup controls only in the
// plugin panel, so a partial install cannot displace the active workspace.
const Setup = createContext<React.ReactNode>(null);

export function SetupDetails() {
  return useContext(Setup);
}

/** Provisioning may still be incomplete when the first plugin has already mounted. */
export function FirstBootSetup({ manage, onRefresh, onOpen, emptyCanvas, activePluginCount, active = true, inspect = true, children }: {
  inspect?: boolean;
  children?: React.ReactNode;
  active?: boolean;
  activePluginCount?: number;
  emptyCanvas?: boolean;
  manage: boolean;
  onRefresh: () => Promise<void>;
  onOpen: (tab: 'market' | 'custom') => void;
}) {
  const { t } = useI18n();
  const visible = inspect && active;
  const panel = usePanel('setup', visible);
  const [state, setState] = useState<BootstrapStateDto>();
  const [retrying, setRetrying] = useState(false);
  const [error, setError] = useState<string>();
  const [attempt, recheck] = useState(0);
  const initiallyEmpty = useRef(emptyCanvas);
  const refresh = useRef(onRefresh);
  refresh.current = onRefresh;
  useEffect(() => {
    if (!inspect) return;
    const controller = new AbortController();
    let timer: number | undefined;
    let polling = attempt > 0;
    async function check() {
      try {
        const next = await hostApiClient.getBootstrapStatus(controller.signal);
        if (controller.signal.aborted) return;
        setState(next);
        if (next.status === 'running' || next.status === 'failed') {
          const done = next.requested_plugins.filter(id => next.installed_plugins.includes(id)).length;
          panel.report('boot', next.status === 'failed' ? 'notice.failedBoot' : 'notice.runningBoot',
            next.requested_plugins.length ? `${done}/${next.requested_plugins.length}` : undefined);
        } else if (panel.read().has('boot')) {
          panel.resolve('boot', 'removed');
          if (next.completed) panel.remember('notice.setupDone');
        }
        if (next.status === 'running') {
          polling = true;
          timer = window.setTimeout(check, 600);
        } else if (polling || initiallyEmpty.current) {
          // The initial assembly may predate the last successful install.
          await refresh.current();
        }
      } catch {
        if (polling && !controller.signal.aborted) timer = window.setTimeout(check, 2000);
      }
    }
    void check();
    return () => { controller.abort(); window.clearTimeout(timer); };
  }, [attempt, inspect, panel, activePluginCount]);

  async function retry() {
    if (!manage || retrying || state?.status !== 'failed') return;
    setRetrying(true);
    setError(undefined);
    try {
      const next = await hostApiClient.retryBootstrap();
      setState(next);
      recheck(previous => previous + 1);
    } catch {
      setError(t('notice.checkTask'));
    } finally {
      setRetrying(false);
    }
  }

  const details = state && visible ? <FirstBootSetupOverlay bootstrap={state} retrying={retrying} manage={manage}
    error={error} onRetry={retry} onOpenMarket={() => onOpen('market')} onOpenCustom={() => onOpen('custom')} /> : null;
  return children ? <Setup.Provider value={details}>{children}</Setup.Provider> : details;
}

export interface FirstBootSetupOverlayProps {
  manage: boolean;
  error?: string;
  bootstrap: BootstrapStateDto;
  retrying?: boolean;
  onRetry: () => Promise<void>;
  onOpenMarket: () => void;
  onOpenCustom: () => void;
}

export function FirstBootSetupOverlay({
  bootstrap, manage, error,
  retrying = false,
  onRetry,
  onOpenMarket,
  onOpenCustom,
}: FirstBootSetupOverlayProps): React.JSX.Element | null {
  const { t } = useI18n();
  if (bootstrap.status !== 'running' && bootstrap.status !== 'failed') {
    return null;
  }

  const total = bootstrap.requested_plugins.length;
  const done = bootstrap.requested_plugins.filter(id => bootstrap.installed_plugins.includes(id)).length;
  const pct = total > 0 ? Math.round((done / total) * 100) : 0;


  return (
    <div
      className="card"
      data-testid="first-boot-setup-overlay"
      style={{
        margin: '8px 16px',
        maxHeight: '40vh',
        overflow: 'auto',
        overflowWrap: 'anywhere',
        flexShrink: 0,
        borderColor: bootstrap.status === 'failed' ? 'var(--danger)' : 'var(--accent)',
      }}
    >
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 12,
          marginBottom: 8,
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          {bootstrap.status === 'running' ? (
            <Loader2 size={16} className="spin" />
          ) : (
            <XCircle size={16} />
          )}
          <strong role="status">
            {t(bootstrap.status === 'running' ? 'plugin.bootRunning' : 'plugin.bootIncomplete', { done, total })}
          </strong>
        </div>
        <span style={{ fontSize: 12, opacity: 0.75 }}>{pct}%</span>
      </div>

      <div
        style={{
          height: 6,
          borderRadius: 999,
          background: 'var(--bg-track)',
          overflow: 'hidden',
          marginBottom: 10,
        }}
      >
        <div
          style={{
            width: `${pct}%`,
            height: '100%',
            background: bootstrap.status === 'failed' ? 'var(--danger)' : 'var(--accent)',
            transition: 'width 200ms ease',
          }}
        />
      </div>

      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginBottom: 10 }}>
        {bootstrap.requested_plugins.map((pid) => {
          const isInstalled = bootstrap.installed_plugins.includes(pid);
          const isCurrent = bootstrap.current_plugin === pid;
          const err = bootstrap.failed_plugins[pid];
          return (
            <span
              key={pid}
              className="badge"
              title={err ? t('notice.pluginIssue') : pid}
              style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}
            >
              {isInstalled ? (
                <CheckCircle2 size={12} />
              ) : err ? (
                <XCircle size={12} />
              ) : isCurrent ? (
                <Loader2 size={12} className="spin" />
              ) : (
                <Download size={12} />
              )}
              <span>{pid}</span>
            </span>
          );
        })}
      </div>

      {error && manage && <div role="alert">{error}</div>}
      {manage && bootstrap.status === 'failed' && (
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <button
            type="button"
            className="btn sm primary"
            disabled={retrying}
            onClick={() => void onRetry()}
          >
            <RefreshCw size={13} />
            <span>{t(retrying ? 'plugin.bootRetrying' : 'plugin.bootRetry')}</span>
          </button>
          <button type="button" className="btn sm ghost" onClick={onOpenMarket}>
            {t('plugin.bootMarket')}
          </button>
          <button type="button" className="btn sm ghost" onClick={onOpenCustom}>
            {t('plugin.bootLocal')}
          </button>
        </div>
      )}
    </div>
  );
}
