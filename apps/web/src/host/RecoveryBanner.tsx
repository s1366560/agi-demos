import { useEffect, useState } from 'react';
import { useI18n } from '@/i18n/localeRuntime';
import { retryIdentity } from '@/services/httpBase';

export function RecoveryBanner({stale,refresh}: {stale:boolean;refresh:()=>Promise<void>}) {
  const [local,setLocal] = useState<'' | 'receipt' | 'draft'>('');
  const [paused,setPaused] = useState(false);
  const { locale,t } = useI18n();
  const zh = locale === 'zh-CN';
  useEffect(() => {
    const lost = (event: Event) => setLocal(prev =>
      (event as CustomEvent).detail?.receipt || prev === 'receipt' ? 'receipt' : 'draft');
    const pause = () => setPaused(true);
    const resume = () => { setPaused(false); void refresh(); };
    window.addEventListener('agistack:draft-unavailable',lost);
    window.addEventListener('agistack:identity-check',pause);
    window.addEventListener('agistack:identity-ok',resume);
    return () => {
      window.removeEventListener('agistack:draft-unavailable',lost);
      window.removeEventListener('agistack:identity-check',pause);
      window.removeEventListener('agistack:identity-ok',resume);
    };
  },[refresh]);
  if (!paused && !stale && !local) return null;
  const messages = zh ? [
    '身份核实中，已暂停提交操作。','更新失败，正在显示上次加载的插件。','本机存储不可用，草稿仅在此窗口保留。','未发送。无法保存操作编号，请检查本机存储后重试。',
  ] : [
    'Verifying your session. Writes are paused.','Refresh failed. Showing the previous plugin list.',
    'Local storage unavailable. Drafts are kept in this window only.',
    'Not sent. Could not save the operation ID. Check local storage and try again.',
  ];
  return <div role="status" className="host-banner-strip">
    <span>{messages[paused ? 0 : stale ? 1 : local === 'receipt' ? 3 : 2]}</span>
    <button className="btn sm" onClick={() => paused ? retryIdentity() : stale ? void refresh() : setLocal('')}>
      {paused || stale ? t('auth.retry') : t('common.dismiss')}</button>
  </div>;
}
