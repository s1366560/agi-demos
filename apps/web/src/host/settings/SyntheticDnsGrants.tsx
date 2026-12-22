import type { SyntheticDnsGrantsDto } from '@/generated/SyntheticDnsGrantsDto';
import { useI18n } from '@/i18n/localeRuntime';

export const purposes = ['market', 'web_fetch', 'mcp'] as const;
export const incompatibleFlags = new Set(['allow_synthetic_dns', 'allow_redirects', 'allow_system_proxy']);
const official = ['s1366560.github.io', 'github.com', 'release-assets.githubusercontent.com'];
type GrantText = Record<keyof SyntheticDnsGrantsDto, string>;

export function grantText(grants?: SyntheticDnsGrantsDto): GrantText {
  return {
    market: grants?.market?.join('\n') ?? '',
    web_fetch: grants?.web_fetch?.join('\n') ?? '',
    mcp: grants?.mcp?.join('\n') ?? '',
  };
}

export function grantLists(text: GrantText): SyntheticDnsGrantsDto {
  const domains = (raw: string) => [...new Set(
    raw.split(/\r?\n/).map(s => s.trim().replace(/[A-Z]/g, ch => ch.toLowerCase())).filter(Boolean),
  )];
  return { market: domains(text.market), web_fetch: domains(text.web_fetch), mcp: domains(text.mcp) };
}

function validDomain(host: string) {
  if (!host.includes('.') || host.length > 253 || host.endsWith('.localhost') ||
      host.endsWith('.internal') || host === 'metadata.goog') return false;
  if (!host.split('.').every(label => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label))) return false;
  try {
    const domain = new URL('https://' + host).hostname;
    return domain === host && !/^\d+(?:\.\d+){3}$/.test(host);
  } catch {
    return false;
  }
}

export function invalidGrant(hosts: string[]) {
  return hosts.length > 64 || hosts.some(host => !validDomain(host));
}

export function DevMarketNotice() {
  const { t } = useI18n();
  return (
    <div className="settings-card" data-testid="network-dev-market">
      <strong className="settings-row-label">{t('settings.network.dns.dev')}</strong>
      <span className="settings-row-desc">{t('settings.network.dns.devDesc')}</span>
      <span className="mono" style={{ fontSize: 12, overflowWrap: 'anywhere' }}>{official.join(' · ')}</span>
    </div>
  );
}

export function SyntheticDnsGrants({ text, lists, onChange, disabled, conflicts }: {
  text: GrantText;
  lists: SyntheticDnsGrantsDto;
  onChange: (text: GrantText) => void;
  disabled: boolean;
  conflicts: boolean;
}) {
  const { t } = useI18n();
  const addOfficial = () => {
    const next = new Set([...lists.market, ...official]);
    onChange({ ...text, market: [...next].join('\n') });
  };
  return (
    <section className="settings-group">
      <h3 className="settings-group-title">{t('settings.network.dns.title')}</h3>
      <div className="settings-card">
        <span className="settings-row-desc">{t('settings.network.dns.desc')}</span>
        {conflicts && <span className="settings-row-desc">{t('settings.network.dns.conflicts')}</span>}
        {purposes.map(key => {
          const invalid = invalidGrant(lists[key]);
          const id = 'network-grant-' + key;
          return (
            <div className="settings-row vertical" key={key}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 6, flexWrap: 'wrap' }}>
                <label htmlFor={id} className="settings-row-label">{t(`settings.network.dns.${key}`)}</label>
                {key === 'market' && (
                  <button type="button" className="btn sm" data-testid="network-add-official-market"
                    disabled={disabled || conflicts} onClick={addOfficial}>
                    {t('settings.network.dns.official')}
                  </button>
                )}
              </div>
              <textarea id={id} data-testid={id} className="text-input mono" rows={key === 'market' ? 3 : 2}
                spellCheck={false} autoCapitalize="none" disabled={disabled || conflicts} value={text[key]}
                aria-invalid={invalid} aria-describedby={invalid ? id + '-error' : undefined}
                onChange={e => onChange({ ...text, [key]: e.target.value })}
                style={{ width: '100%', resize: 'vertical', fontSize: 12 }} />
              {invalid && <span className="settings-row-desc" id={id + '-error'} role="alert"
                style={{ color: 'var(--danger-text)' }}>{t('settings.network.dns.invalid')}</span>}
            </div>
          );
        })}
      </div>
    </section>
  );
}
