import { HttpError } from '@/services/httpBase';
import type { I18nKey } from '@/i18n/localeRuntime';
import type { PluginTranslate } from './pluginLabels';

const reasons = new Map<string, I18nKey>([
  ['MARKET_SYNTHETIC_DNS_DENIED', 'plugin.market.fakeIp'],
  ['MARKET_NETWORK_DENIED', 'plugin.market.policy'],
  ['MARKET_DNS_FAILED', 'plugin.market.dns'],
  ['MARKET_UNAVAILABLE', 'plugin.market.unavailable'],
]);

function sanitizeAuthoritativeDetail(raw: string): string | undefined {
  const cleaned = raw
    .replace(/https?:\/\/\S+/gi, '')
    .replace(/(?:^|\s)(?:\/|[A-Za-z]:\\)\S+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  if (!cleaned) return undefined;
  return cleaned.length > 140 ? `${cleaned.slice(0, 137)}...` : cleaned;
}

// Index warnings, asynchronous tasks and HTTP failures carry the same codes.
// Keep only the category and safe detail, never the HTTP body or signed URL.
export function marketIssue(error: unknown): { key: I18nKey; detail?: string } | undefined {
  let raw = error;
  if (error instanceof HttpError) {
    try {
      const parsed = JSON.parse(error.bodyText) as { error?: unknown; message?: unknown; failure?: { message?: unknown } };
      raw = parsed?.error ?? parsed?.message ?? parsed?.failure?.message;
    } catch {
      return;
    }
  }
  if (typeof raw !== 'string') return;
  const match = /\b(MARKET_[A-Z_]+):\s*(\S*)/.exec(raw);
  const key = match && reasons.get(match[1]);
  if (match && key) {
    const host = match[2];
    const safe = /^(?:[a-z0-9.-]{1,253}|\[[a-f0-9:]{2,45}\])$/i.test(host);
    return safe && host !== 'unknown-host' ? { key, detail: host } : { key };
  }
  const upgradeMatch = /\bERR_CLIENT_UPGRADE_REQUIRED\b[:\s]*(.*)/i.exec(raw);
  if (upgradeMatch) {
    return { key: 'plugin.error.clientUpgradeRequired', detail: sanitizeAuthoritativeDetail(upgradeMatch[1]) };
  }
  const envMatch = /\bERR_UNSUPPORTED_ENVIRONMENT\b[:\s]*(.*)/i.exec(raw);
  if (envMatch) {
    return { key: 'plugin.error.unsupportedEnvironment', detail: sanitizeAuthoritativeDetail(envMatch[1]) };
  }
  if (/version downgrade rejected/i.test(raw)) {
    return { key: 'plugin.error.downgradeRejected' };
  }
  if (/requires trusted signed packages|untrusted publisher|signature verification failed|invalid signature/i.test(raw)) {
    return { key: 'plugin.error.untrustedPackage' };
  }
  if (/no market archive for|not found in enabled market indexes/i.test(raw)) {
    return { key: 'plugin.error.packageNotFound' };
  }
  return undefined;
}

export function marketIssueArgs(error: unknown, fallback: I18nKey): [I18nKey, string?] {
  const issue = marketIssue(error);
  return issue ? [issue.key, issue.detail] : [fallback];
}

export function marketIssueText(t: PluginTranslate, raw: string) {
  const issue = marketIssue(raw);
  if (issue) return issue.detail ? t(issue.key) + ' · ' + issue.detail : t(issue.key);
}

// Older hosts can include URL arguments even in diagnostics and hover text.
export function safeMarketText(raw: string) {
  return raw.replace(/https?:\/\/[^\s]+/gi, link => {
    if (!/[@?#]/.test(link)) return link;
    try {
      const { origin } = new URL(link);
      return link.endsWith(':') ? origin + ':' : origin;
    } catch {
      return '…';
    }
  });
}
