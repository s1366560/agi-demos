import { useEffect, useState } from 'react';
import { useI18n } from '@/i18n/localeRuntime';
import { retryIdentity } from '@/services/httpBase';

export function useIdentityPause(refresh: () => Promise<void>) {
  const [paused, setPaused] = useState(false);
  useEffect(() => {
    const pause = () => setPaused(true);
    const resume = () => { setPaused(false); void refresh(); };
    window.addEventListener('agistack:identity-check', pause);
    window.addEventListener('agistack:identity-ok', resume);
    return () => {
      window.removeEventListener('agistack:identity-check', pause);
      window.removeEventListener('agistack:identity-ok', resume);
    };
  }, [refresh]);
  return paused;
}

export function RecoveryBanner() {
  const { t } = useI18n();
  return <div role="alert" className="host-banner-strip">
    <span>{t('notice.paused')}</span>
    <button type="button" className="btn sm" onClick={retryIdentity}>{t('auth.retry')}</button>
  </div>;
}
