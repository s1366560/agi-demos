import {
  formatRelativeTime,
  type DateInput,
} from '../../ui/localDate';

export {
  formatDateOnly,
  formatDateTime,
  formatDateTimeFull,
  formatDuration,
  formatDurationVerbose,
  formatRelativeTime,
  formatTimeOnly,
  pad,
  toDate,
  type DateInput,
} from '../../ui/localDate';

const ENGLISH: Record<string, string> = {
  'common.time.justNow': 'just now',
  'common.time.minutesAgo': '{count}m ago',
  'common.time.hoursAgo': '{count}h ago',
  'common.time.yesterday': 'yesterday',
  'common.time.daysAgo': '{count}d ago',
  'common.time.weeksAgo': '{count}w ago',
};

const CHINESE: Record<string, string> = {
  'common.time.justNow': '刚刚',
  'common.time.minutesAgo': '{count} 分钟前',
  'common.time.hoursAgo': '{count} 小时前',
  'common.time.yesterday': '昨天',
  'common.time.daysAgo': '{count} 天前',
  'common.time.weeksAgo': '{count} 周前',
};

function pageLanguage(): string {
  if (typeof document !== 'undefined') {
    const lang = document.documentElement.lang;
    if (lang) return lang;
  }
  if (typeof navigator !== 'undefined' && navigator.language) return navigator.language;
  return 'en';
}

/** Relative time in the page document's language. The page does not load the host i18n catalog. */
export function formatDistanceToNow(input: DateInput): string {
  const table = pageLanguage().toLowerCase().startsWith('zh') ? CHINESE : ENGLISH;
  return formatRelativeTime(input, (key, options) => {
    const template = table[key] ?? key;
    return template.replace('{count}', String(options?.count ?? 0));
  });
}

/** Clock timer for a voice call, `MM:SS`. */
export function formatCallDuration(seconds: number): string {
  const minutes = Math.floor(seconds / 60)
    .toString()
    .padStart(2, '0');
  const rest = (seconds % 60).toString().padStart(2, '0');
  return `${minutes}:${rest}`;
}

/** @deprecated Use formatDistanceToNow. */
export function formatDistanceToNowCN(input: DateInput): string {
  return formatDistanceToNow(input);
}
