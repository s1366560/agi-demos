import { useState } from 'react';

import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import { useI18n } from '@/i18n/localeRuntime';

const command = 'make plugin-local PLUGIN=agistack.plan-todo';

export function LocalMarketEmpty() {
  const { t } = useI18n();
  const [copyState, setCopyState] = useState<'idle' | 'copied' | 'manual'>('idle');
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(command);
      setCopyState('copied');
    } catch {
      setCopyState('manual');
    }
  };
  return (
    <div className="card">
      <div className="card-title">{t('plugin.localEmpty')}</div>
      <div>{t('plugin.localPackHint')}</div>
      <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: 8 }}>
        <code className="mono" style={{ userSelect: 'all', overflowWrap: 'anywhere' }}>{command}</code>
        <button type="button" className="btn sm" onClick={() => void copy()}>
          {copyState === 'copied' ? t('common.copied') : t('common.copy')}
        </button>
        {copyState === 'manual' && <span role="status">{t('plugin.manualCopy')}</span>}
      </div>
      <div style={{ color: 'var(--text-muted)' }}>{t('plugin.localDirectoryHint')}</div>
    </div>
  );
}

export function LocalBuildInfo({ item }: { item: MarketPluginSummaryDto }) {
  const { t, locale } = useI18n();
  const release = item.versions.find(v => v.version === item.version);
  const signedAt = release?.published_at ?? item.updated_at;
  const digest = release?.sha256;
  const key = release?.signer_key_id;
  return (
    <div style={{ display: 'grid', gap: 5, fontSize: 12, overflowWrap: 'anywhere' }}>
      <code>{item.id}</code>
      {signedAt && (
        <time dateTime={signedAt}>
          {t('plugin.buildSignedAt', { time: new Date(signedAt).toLocaleString(locale) })}
        </time>
      )}
      {digest && (
        <span>
          {t('plugin.archiveDigest')}{' '}
          <code title={digest}>{digest.length > 16 ? `${digest.slice(0, 16)}…` : digest}</code>
        </span>
      )}
      {key && (
        <span>
          {t('plugin.publisherKey')}{' '}
          <code title={key}>{key.length > 16 ? `${key.slice(0, 16)}…` : key}</code>
        </span>
      )}
    </div>
  );
}
