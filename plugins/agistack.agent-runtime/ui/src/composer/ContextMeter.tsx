import React from 'react';
import { Minimize2 } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { ActionPopover } from '../ActionPopover';
import { translateLocal } from '../locale';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';

const DEFAULT_CONTEXT_WINDOW = 128_000;

export interface ContextMeterProps {
  snapshot?: SessionSnapshotDto;
  canCompact?: boolean;
  onCompact?: () => void;
}

function formatTokens(n: number): string {
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n);
}

export function ContextMeter({
  snapshot,
  canCompact = false,
  onCompact,
}: ContextMeterProps): React.JSX.Element | null {
  const { t, locale } = useI18n();
  if (!snapshot) return null;

  const usage = snapshot.total_usage;
  const totalTokens = usage.prompt_tokens + usage.completion_tokens;
  const contextWindow = DEFAULT_CONTEXT_WINDOW;
  const contextRatio = Math.min(1, totalTokens / contextWindow);
  const contextPercent = Math.round(contextRatio * 100);
  const count = formatTokens(totalTokens);
  const meterLabel = translateLocal('composer.contextMeter', locale, t);
  const ratioLabel = translateLocal('composer.contextWindowUsed', locale, t, {
    used: count,
    limit: formatTokens(contextWindow),
    percent: contextPercent,
  });

  const barTone =
    contextPercent >= 85
      ? 'var(--danger-text)'
      : contextPercent >= 65
        ? 'var(--warning-text)'
        : 'var(--accent)';

  return (
    <ActionPopover
      label={`${meterLabel} · ${ratioLabel}`}
      trigger={
        <span
          className="composer-context-ring"
          aria-hidden="true"
          style={{ '--context-fill': `${contextRatio * 100}%`, color: barTone } as React.CSSProperties}
        />
      }
    >
      {(close) => (
        <div
          className="composer-context-popover"
          data-testid="context-meter-popover"
          style={{ display: 'flex', flexDirection: 'column', gap: 8, minWidth: 210 }}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12 }}>
            <span>{meterLabel}</span>
            <span className="mono">{contextPercent}%</span>
          </div>
          <span className="mono" data-testid="context-meter-count">{count} / {formatTokens(contextWindow)}</span>
          <div
            role="progressbar"
            aria-label={meterLabel}
            aria-valuenow={contextPercent}
            aria-valuemin={0}
            aria-valuemax={100}
            style={{
              height: 6,
              borderRadius: 4,
              background: 'var(--bg-elevated)',
              overflow: 'hidden',
            }}
          >
            <div
              style={{
                width: `${contextPercent}%`,
                height: '100%',
                background: barTone,
              }}
            />
          </div>
          <dl className="composer-usage" tabIndex={-1}>
            <dt>{t('timeline.turnNavLabel', { turn: snapshot.current_turn })}</dt>
            <dd>{totalTokens}</dd>
            <dt>{t('timeline.usagePrompt')}</dt>
            <dd>{usage.prompt_tokens}</dd>
            <dt>{t('timeline.usageCompletion')}</dt>
            <dd>{usage.completion_tokens}</dd>
            <dt>{t('timeline.usageCacheRead')}</dt>
            <dd>{usage.cached_tokens}</dd>
            <dt>{t('timeline.usageCacheWrite')}</dt>
            <dd>{usage.cache_write_tokens}</dd>
          </dl>
          {onCompact && (
            <button
              type="button"
              className="btn sm"
              data-testid="context-meter-compact-btn"
              disabled={!canCompact}
              onClick={() => {
                close();
                onCompact();
              }}
            >
              <Minimize2 size={13} />
              <span>{translateLocal('composer.compactNow', locale, t)}</span>
            </button>
          )}
        </div>
      )}
    </ActionPopover>
  );
}
