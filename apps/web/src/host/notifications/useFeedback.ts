import { useCallback, useEffect, useState } from 'react';
import { useI18n } from '@/i18n/localeRuntime';
import { displayText } from './displayText';

// Compatibility only. Legacy strings never become incidents, retries or history.
// Do not echo a serialized response, stack, URL, credential or diagnostic.
export function useFeedback(scope: string) {
  const { t } = useI18n();
  const [item, setItem] = useState<{ text: string; scope: string }>();
  const show = useCallback((message: string) => {
    const text = typeof message === 'string' ? message.trim() : '';
    if (!text) return;
    const diagnostic = !displayText(text, 200) || /\b\w*(?:error|exception)\b/i.test(text);
    setItem({ text: diagnostic ? t('notice.failed') : text, scope });
  }, [scope, t]);
  useEffect(() => {
    if (!item) return;
    if (item.scope !== scope) { setItem(undefined); return; }
    const timer = window.setTimeout(() => setItem(undefined), 3200);
    return () => window.clearTimeout(timer);
  }, [item, scope]);
  return [item?.scope === scope ? item.text : undefined, show] as const;
}
