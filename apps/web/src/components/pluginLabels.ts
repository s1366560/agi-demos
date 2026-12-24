import { marketIssueText, safeMarketText } from './marketIssues';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { PluginRuntimeKind } from '@/generated/PluginRuntimeKind';
import type { I18nKey, useI18n } from '@/i18n/localeRuntime';

export type PluginTranslate = ReturnType<typeof useI18n>['t'];

const kindKeys = {
  native_module: 'plugin.kind.native',
  wasm_js: 'plugin.kind.js',
  wasm_module: 'plugin.kind.wasm',
  mcp: 'plugin.kind.mcp',
  declarative: 'plugin.kind.declarative',
} satisfies Record<PluginRuntimeKind, I18nKey>;

export function pluginKindLabel(t: PluginTranslate, value: string): string {
  return Object.hasOwn(kindKeys, value) ? t(kindKeys[value as PluginRuntimeKind]) : value;
}

export function compatibilityLabel(t: PluginTranslate, value: string): string {
  switch (value) {
    case 'compatible': return t('plugin.compat.compatible');
    case 'incompatible': return t('plugin.compat.incompatible');
    case 'exempted': return t('plugin.compat.exempted');
    default: return value;
  }
}

export function marketIndexName(t: PluginTranslate, index: MarketIndexConfigDto): string {
  if (index.kind === 'local_dir') return t('plugin.localMarket');
  // Index labels are editable. Only localize the unmodified built-in defaults.
  if (index.id === 'agistack-official' && index.kind === 'builtin' && index.name === 'AGI Stack Official Curated') {
    return t('plugin.diag.curated');
  }
  if (index.id === 'agistack-github'
    && (index.url === 'https://s1366560.github.io/agi-stack/v2/index.json'
      || index.url === 'https://s1366560.github.io/agi-stack/index.json')
    && index.name === 'AGI Stack GitHub Market') {
    return t('plugin.diag.github');
  }
  return index.name;
}

export function healthMessage(t: PluginTranslate, raw: string) {
  const issue = marketIssueText(t, raw);
  if (issue) return issue;
  const message = safeMarketText(raw);
  if (message === 'embedded curated catalog ready') return t('plugin.diag.embedded');
  if (message === 'local market directory ready') return t('plugin.diag.localReady');
  if (message === 'local market directory unavailable') return t('plugin.diag.localUnavailable');
  if (message === 'SSRF_DENIED: synthetic DNS answer blocked (benchmarking address 198.18.0.0/15)') {
    return t('plugin.diag.syntheticDns');
  }
  if (message.startsWith('SSRF_DENIED: ')) {
    return t('plugin.diag.denied', { reason: message.slice('SSRF_DENIED: '.length) });
  }
  if (message.startsWith('unreachable: ')) {
    return t('plugin.diag.unreachable', { reason: message.slice('unreachable: '.length) });
  }
  return message;
}

export function marketWarning(t: PluginTranslate, raw: string): string {
  const issue = marketIssueText(t, raw);
  if (issue) return issue;
  const message = safeMarketText(raw);
  if (message === 'market sources changed during search; retry') return t('plugin.diag.sourcesChanged');
  const unavailable = /^index '([^']+)' unavailable: (.+)$/.exec(message);
  if (!unavailable) return healthMessage(t, message);
  const [, index, problem] = unavailable;
  const fetchError = /^fetch (signature )?(\S+): (.+)$/.exec(problem);
  const reason = fetchError
    ? t(fetchError[1] ? 'plugin.diag.fetchSignature' : 'plugin.diag.fetch', {
        url: fetchError[2], reason: healthMessage(t, fetchError[3]),
      })
    : healthMessage(t, problem);
  return t('plugin.diag.indexUnavailable', { index, reason });
}
