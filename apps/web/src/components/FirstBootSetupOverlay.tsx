import React from 'react';
import { CheckCircle2, Download, Loader2, RefreshCw, XCircle } from 'lucide-react';

import type { BootstrapStateDto } from '@/generated/BootstrapStateDto';

export interface FirstBootSetupOverlayProps {
  bootstrap: BootstrapStateDto;
  retrying?: boolean;
  onRetry: () => Promise<void>;
  onOpenMarket: () => void;
  onOpenCustom: () => void;
}

export function FirstBootSetupOverlay({
  bootstrap,
  retrying = false,
  onRetry,
  onOpenMarket,
  onOpenCustom,
}: FirstBootSetupOverlayProps): React.JSX.Element | null {
  if (bootstrap.status !== 'running' && bootstrap.status !== 'failed') {
    return null;
  }

  const total = bootstrap.requested_plugins.length;
  const done = bootstrap.installed_plugins.length;
  const pct = total > 0 ? Math.round((done / total) * 100) : 0;
  const failedEntries = Object.entries(bootstrap.failed_plugins);

  return (
    <div
      className="card"
      data-testid="first-boot-setup-overlay"
      style={{
        marginBottom: 14,
        borderColor: bootstrap.status === 'failed' ? 'var(--danger, #e5484d)' : 'var(--accent)',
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
          <strong>
            {bootstrap.status === 'running'
              ? `Initializing Core Agent Plugins (${done}/${total})`
              : `Core Agent Initialization Incomplete (${done}/${total})`}
          </strong>
        </div>
        <span style={{ fontSize: 12, opacity: 0.75 }}>{pct}%</span>
      </div>

      <div
        style={{
          height: 6,
          borderRadius: 999,
          background: 'var(--bg-muted, rgba(127,127,127,0.2))',
          overflow: 'hidden',
          marginBottom: 10,
        }}
      >
        <div
          style={{
            width: `${pct}%`,
            height: '100%',
            background: bootstrap.status === 'failed' ? 'var(--danger, #e5484d)' : 'var(--accent)',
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
              title={err ?? pid}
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

      {failedEntries.length > 0 && (
        <div style={{ fontSize: 12, opacity: 0.85, marginBottom: 10 }}>
          {failedEntries.map(([pid, msg]) => (
            <div key={pid}>
              <code>{pid}</code>: {msg}
            </div>
          ))}
        </div>
      )}

      {bootstrap.status === 'failed' && (
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <button
            type="button"
            className="btn sm primary"
            disabled={retrying}
            onClick={() => void onRetry()}
          >
            <RefreshCw size={13} />
            <span>{retrying ? 'Retrying...' : 'Retry Core Setup'}</span>
          </button>
          <button type="button" className="btn sm ghost" onClick={onOpenMarket}>
            Browse Market
          </button>
          <button type="button" className="btn sm ghost" onClick={onOpenCustom}>
            Import Local .agipkg
          </button>
        </div>
      )}
    </div>
  );
}
