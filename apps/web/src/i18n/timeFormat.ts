export function formatDuration(locale:string,ms: number): string {
  const sec = Math.max(0, Math.round(ms / 1000));
  const isZh = locale.startsWith('zh');
  if (sec < 60) {
    return isZh ? `${sec} 秒` : `${sec}s`;
  }
  const mins = Math.floor(sec / 60);
  const rem = sec % 60;
  return isZh ? `${mins} 分 ${rem} 秒` : `${mins}m ${rem}s`;
}

export function formatRelativeTime(locale:string,timestampMs: number): string {
  if (!timestampMs || timestampMs <= 0) return '';
  const diffSec = Math.round((timestampMs - Date.now()) / 1000);
  const abs = Math.abs(diffSec);
  try {
    const rtf = new Intl.RelativeTimeFormat(locale, { numeric: 'auto' });
    if (abs < 60) return rtf.format(diffSec, 'second');
    if (abs < 3600) return rtf.format(Math.round(diffSec / 60), 'minute');
    if (abs < 86400) return rtf.format(Math.round(diffSec / 3600), 'hour');
    return rtf.format(Math.round(diffSec / 86400), 'day');
  } catch {
    return '';
  }
}
