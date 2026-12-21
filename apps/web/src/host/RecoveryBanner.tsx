import { useEffect, useState } from 'react';
import { useI18n, type I18nKey } from '@/i18n/localeRuntime';
import { retryIdentity } from '@/services/httpBase';

export function RecoveryBanner({ stale, refresh }: { stale: boolean; refresh: () => Promise<void> }) {
  const [local, setLocal] = useState<'' | 'receipt' | 'draft'>('');
  const [paused, setPaused] = useState(false);
  const { t } = useI18n();
  useEffect(() => {
    const lost = (event: Event) => setLocal(prev =>
      (event as CustomEvent).detail?.receipt || prev === 'receipt' ? 'receipt' : 'draft');
    const pause = () => setPaused(true);
    const resume = () => { setPaused(false); void refresh(); };
    window.addEventListener('agistack:draft-unavailable', lost);
    window.addEventListener('agistack:identity-check', pause);
    window.addEventListener('agistack:identity-ok', resume);
    return () => {
      window.removeEventListener('agistack:draft-unavailable', lost);
      window.removeEventListener('agistack:identity-check', pause);
      window.removeEventListener('agistack:identity-ok', resume);
    };
  }, [refresh]);
  if (!paused && !stale && !local) return null;
  const messageKey: I18nKey = paused
    ? 'shell.recovery.verifying'
    : stale
      ? 'shell.recovery.refreshFailed'
      : local === 'receipt'
        ? 'shell.recovery.receiptUnavailable'
        : 'shell.recovery.draftLocalOnly';
  return (
    <div role="status" className="host-banner-strip">
      <span>{t(messageKey)}</span>
      <button className="btn sm" onClick={() => paused ? retryIdentity() : stale ? void refresh() : setLocal('')}>
        {paused || stale ? t('auth.retry') : t('common.dismiss')}
      </button>
    </div>
  );
}
