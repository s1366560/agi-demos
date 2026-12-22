import React, { useCallback, useEffect, useLayoutEffect, useState, useRef } from 'react';
import { Activity, CircleAlert, Globe, RefreshCw, RotateCcw, Shield, ShieldCheck, Sliders } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';

import {
  DevMarketNotice, SyntheticDnsGrants, grantLists, grantText, incompatibleFlags, invalidGrant, purposes,
} from './SyntheticDnsGrants';
import { usePanel } from '../notifications/panels';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';

import type { GlobalNetworkPolicyConfigDto } from '@/generated/GlobalNetworkPolicyConfigDto';
import type { GlobalNetworkPolicyDto } from '@/generated/GlobalNetworkPolicyDto';
import type { TestGlobalNetworkPolicyResponse } from '@/generated/TestGlobalNetworkPolicyResponse';

type Mode = 'unrestricted' | 'strict' | 'custom';

const UNRESTRICTED: GlobalNetworkPolicyConfigDto = {
  mode: 'unrestricted',
  allow_loopback: true,
  allow_private_ips: true,
  allow_synthetic_dns: true,
  allow_special_ips: true,
  allow_redirects: true,
  allow_system_proxy: true,
  allowed_hosts: [],
  blocked_hosts: [],
};

const STRICT: GlobalNetworkPolicyConfigDto = {
  mode: 'strict',
  allow_loopback: false,
  allow_private_ips: false,
  allow_synthetic_dns: false,
  allow_special_ips: false,
  allow_redirects: false,
  allow_system_proxy: false,
  allowed_hosts: [],
  blocked_hosts: [],
};

function parseHostLines(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function samePolicy(a: GlobalNetworkPolicyConfigDto, b: GlobalNetworkPolicyConfigDto): boolean {
  const left = a.synthetic_dns_grants;
  const right = b.synthetic_dns_grants;
  return (
    purposes.every(key => (left?.[key]?.join('\n') ?? '') === (right?.[key]?.join('\n') ?? '')) &&
    a.mode === b.mode &&
    a.allow_loopback === b.allow_loopback &&
    a.allow_private_ips === b.allow_private_ips &&
    a.allow_synthetic_dns === b.allow_synthetic_dns &&
    a.allow_special_ips === b.allow_special_ips &&
    a.allow_redirects === b.allow_redirects &&
    a.allow_system_proxy === b.allow_system_proxy &&
    a.allowed_hosts.join('\n') === b.allowed_hosts.join('\n') &&
    a.blocked_hosts.join('\n') === b.blocked_hosts.join('\n')
  );
}

interface Props {
  registerCloseGuard?: (guard: () => boolean | string) => () => void;
  onNotify?: (message: string) => void;
}

export function NetworkSecurityPane({ registerCloseGuard, onNotify }: Props): React.JSX.Element {
  const { t } = useI18n();
  const panel = usePanel('settings:network');
  const serial = useRef(0);
  const [server, setServer] = useState<GlobalNetworkPolicyDto | null>(null);
  const [draft, setDraft] = useState<GlobalNetworkPolicyConfigDto>(UNRESTRICTED);
  const [allowlistText, setAllowlistText] = useState('');
  const [blocklistText, setBlocklistText] = useState('');
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedNotice, setSavedNotice] = useState(false);
  const [grantFields, setGrantFields] = useState(() => grantText());
  const [purpose, setPurpose] = useState('general');
  const testSerial = useRef(0);
  const [testUrl, setTestUrl] = useState('');
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<TestGlobalNetworkPolicyResponse | null>(null);
  const [confirmRefreshOpen, setConfirmRefreshOpen] = useState(false);

  const hydrate = useCallback((dto: GlobalNetworkPolicyDto) => {
    setServer(dto);
    setDraft(dto.policy);
    setGrantFields(grantText(dto.policy.synthetic_dns_grants));
    setAllowlistText(dto.policy.allowed_hosts.join('\n'));
    setBlocklistText(dto.policy.blocked_hosts.join('\n'));
    setTestResult(null);
  }, []);

  const load = useCallback(async () => {
    const current = ++serial.current;
    setLoading(true);
    setError(null);
    try {
      const dto = await hostApiClient.getGlobalNetworkPolicy();
      if (current !== serial.current) return;
      hydrate(dto);
      panel?.resolve('read');
      panel?.resolve('write');
    } catch {
      if (current !== serial.current) return;
      setError(t('notice.networkRead'));
      panel?.report('read','notice.networkRead');
    } finally {
      if (current === serial.current) setLoading(false);
    }
  }, [hydrate, t, panel]);

  useEffect(() => {
    void load();
    return () => { serial.current++; };
  }, [load]);

  const defaultMode = server?.profile === 'cloud' ? 'strict' : 'unrestricted';
  const grantConflicts = draft.allow_synthetic_dns || draft.allow_redirects || draft.allow_system_proxy;
  const grants = grantLists(grantFields);
  const hasGrants = purposes.some(key => grants[key].length > 0);
  const invalidGrants = hasGrants && (grantConflicts || purposes.some(key => invalidGrant(grants[key])));
  const effectiveDraft: GlobalNetworkPolicyConfigDto = {
    ...draft,
    synthetic_dns_grants: hasGrants ? grants : undefined,
    allowed_hosts: draft.mode === 'custom' ? parseHostLines(allowlistText) : [],
    blocked_hosts: draft.mode === 'custom' ? parseHostLines(blocklistText) : [],
  };

  const dirty = server !== null && !samePolicy(server.policy, effectiveDraft);
  const canManage = server?.can_manage ?? false;

  useEffect(() => {
    if (!registerCloseGuard) return;
    return registerCloseGuard(() => (saving ? false : dirty ? t('settings.network.discard') : true));
  }, [registerCloseGuard, saving, dirty, t]);

  useLayoutEffect(() => {
    testSerial.current++;
    setTesting(false);
    setTestResult(null);
  }, [purpose, testUrl, grantFields, draft, allowlistText, blocklistText]);

  const selectMode = (mode: Mode) => {
    if (!canManage || saving) return;
    setSavedNotice(false);
    setError(null);
    if (mode !== 'custom') setGrantFields(grantText());
    if (mode === 'unrestricted') {
      setDraft({ ...UNRESTRICTED });
      setAllowlistText('');
      setBlocklistText('');
    } else if (mode === 'strict') {
      setDraft({ ...STRICT });
      setAllowlistText('');
      setBlocklistText('');
    } else {
      setDraft((prev) => ({ ...prev, mode: 'custom' }));
    }
  };

  const toggleFlag = (
    key:
      | 'allow_loopback'
      | 'allow_private_ips'
      | 'allow_synthetic_dns'
      | 'allow_special_ips'
      | 'allow_redirects'
      | 'allow_system_proxy',
    checked: boolean,
  ) => {
    if (!canManage || saving || (hasGrants && incompatibleFlags.has(key))) return;
    setSavedNotice(false);
    setError(null);
    setDraft((prev) => ({
      ...prev,
      mode: 'custom',
      [key]: checked,
    }));
  };

  const handleSave = async () => {
    if (!server || !canManage || saving || invalidGrants) return;
    setSaving(true);
    setError(null);
    setSavedNotice(false);
    try {
      const updated = await hostApiClient.updateGlobalNetworkPolicy({
        revision: server.revision,
        policy: effectiveDraft,
      });
      hydrate(updated);
      panel?.resolve('write');
      setSavedNotice(true);
      onNotify?.(t('settings.network.saved'));
    } catch (err) {
      const status = err && typeof err === 'object' && 'status' in err ? Number(err.status) : 0;
      panel?.report('write',status === 409 ? 'settings.network.conflict' : 'notice.checkChange');
      if (status === 409) {
        setError(t('settings.network.conflict'));
      } else {
        setError(t('notice.checkChange'));
      }
    } finally {
      setSaving(false);
    }
  };

  const handleReset = () => {
    selectMode(defaultMode);
  };

  const handleDiscard = () => {
    if (!server) return;
    hydrate(server);
    setError(null);
    setSavedNotice(false);
  };

  const handleTest = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!testUrl.trim() || testing || invalidGrants) return;
    const current = ++testSerial.current;
    setTesting(true);
    setError(null);
    try {
      const res = await hostApiClient.testGlobalNetworkPolicy({
        url: testUrl.trim(),
        purpose,
        policy: canManage ? effectiveDraft : null,
      });
      if (current === testSerial.current) setTestResult(res);
    } catch {
      if (current !== testSerial.current) return;
      setTestResult(null);
      setError(t('notice.networkTest'));
    } finally {
      if (current === testSerial.current) setTesting(false);
    }
  };

  const modes: { id: Mode; title: string; desc: string; icon: React.ComponentType<{ size?: number }> }[] = [
    {
      id: 'unrestricted',
      title: t('settings.network.mode.unrestricted'),
      desc: t('settings.network.mode.unrestrictedDesc'),
      icon: Globe,
    },
    {
      id: 'strict',
      title: t('settings.network.mode.strict'),
      desc: t('settings.network.mode.strictDesc'),
      icon: Shield,
    },
    {
      id: 'custom',
      title: t('settings.network.mode.custom'),
      desc: t('settings.network.mode.customDesc'),
      icon: Sliders,
    },
  ];

  const toggles = [
    { key: 'allow_loopback', label: t('settings.network.allowLoopback'), desc: t('settings.network.allowLoopbackDesc') },
    { key: 'allow_private_ips', label: t('settings.network.allowPrivate'), desc: t('settings.network.allowPrivateDesc') },
    { key: 'allow_synthetic_dns', label: t('settings.network.allowSynthetic'), desc: t('settings.network.allowSyntheticDesc') },
    { key: 'allow_special_ips', label: t('settings.network.allowSpecial'), desc: t('settings.network.allowSpecialDesc') },
    { key: 'allow_redirects', label: t('settings.network.allowRedirects'), desc: t('settings.network.allowRedirectsDesc') },
    { key: 'allow_system_proxy', label: t('settings.network.allowProxy'), desc: t('settings.network.allowProxyDesc') },
  ] as const;

  if (loading && !server) {
    return (
      <div className="general-settings-pane" data-testid="network-security-pane">
        <p role="status">{t('common.loading')}</p>
      </div>
    );
  }

  return (
    <div className="general-settings-pane" data-testid="network-security-pane">
      <p style={{ margin: 0, color: 'var(--text-secondary)', fontSize: 13 }}>
        {t('settings.network.desc')}
      </p>

      {error && (
        <div
          role="alert"
          data-testid="network-policy-error"
          className="host-issue"
        >
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <CircleAlert size={15} />
            {error}
          </span>
          <button type="button" className="btn ghost sm" onClick={() => {
            if (!dirty) {
              void load();
            } else {
              setConfirmRefreshOpen(true);
            }
          }}>
            <RefreshCw size={12} />
            {t('common.refresh')}
          </button>
        </div>
      )}

      {server && <>
      {savedNotice && (
        <div
          role="status"
          data-testid="network-policy-saved"
          className="host-issue"
        >
          <ShieldCheck size={15} />
          {t('settings.network.saved')}
        </div>
      )}

      {server && !canManage && (
        <div
          role="status"
          data-testid="network-policy-readonly"
          style={{
            padding: '10px 12px',
            borderRadius: 8,
            border: '1px solid var(--border-subtle)',
            fontSize: 13,
            color: 'var(--text-secondary)',
          }}
        >
          {t('settings.network.readonly')}
        </div>
      )}

      {server.dev_market_fake_dns && <DevMarketNotice />}

      {/* Mode Selection */}
      <section className="settings-group">
        <h3 className="settings-group-title">{t('settings.network.mode.group')}</h3>
        <div
          role="radiogroup"
          aria-label={t('settings.network.mode.group')}
          style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(180px, 1fr))', gap: 10 }}
        >
          {modes.map(({ id, title, desc, icon: Icon }) => {
            const active = draft.mode === id;
            return (
              <button
                key={id}
                type="button"
                role="radio"
                aria-checked={active}
                disabled={!canManage || saving}
                data-testid={`network-mode-${id}`}
                onClick={() => selectMode(id)}
                className={`settings-card`}
                style={{
                  textAlign: 'left',
                  padding: 12,
                  cursor: canManage ? 'pointer' : 'default',
                  borderColor: active ? 'var(--accent)' : undefined,
                  boxShadow: active ? '0 0 0 1px var(--accent)' : undefined,
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 6,
                }}
              >
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontWeight: 600, fontSize: 13 }}>
                  <Icon size={14} />
                  {title}
                </span>
                <span style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.4 }}>{desc}</span>
              </button>
            );
          })}
        </div>
      </section>

      {/* Granular Toggles */}
      <section className="settings-group">
        <h3 className="settings-group-title">{t('settings.network.rules.group')}</h3>
        <div className="settings-card">
          {toggles.map(({ key, label, desc }) => (
            <div className="settings-row" key={key}>
              <div className="settings-row-info">
                <span className="settings-row-label">{label}</span>
                <span className="settings-row-desc">{desc}</span>
              </div>
              <label className="toggle-switch" style={hasGrants && incompatibleFlags.has(key) ? { opacity: 0.5 } : undefined}>
                <input
                  type="checkbox"
                  role="switch"
                  aria-label={label}
                  aria-describedby={hasGrants && incompatibleFlags.has(key) ? 'network-grants-locked' : undefined}
                  data-testid={`network-toggle-${key}`}
                  checked={draft[key]}
                  disabled={!canManage || saving || (hasGrants && incompatibleFlags.has(key))}
                  onChange={(e) => toggleFlag(key, e.target.checked)}
                />
                <span className="toggle-track" aria-hidden="true">
                  <span className="toggle-thumb" />
                </span>
              </label>
            </div>
          ))}
        </div>
      </section>

      {hasGrants && <p className="settings-row-desc" id="network-grants-locked" style={{ margin: 0 }}>{t('settings.network.dns.locked')}</p>}
      {draft.mode === 'custom' && (
        <SyntheticDnsGrants text={grantFields} lists={grants} conflicts={grantConflicts}
          disabled={!canManage || saving} onChange={text => {
            setGrantFields(text);
            setSavedNotice(false);
          }} />
      )}

      {/* Host Allowlist & Blocklist */}
      <section className="settings-group">
        <h3 className="settings-group-title">{t('settings.network.hosts.group')}</h3>
        <div className="settings-card">
          <div className="settings-row vertical">
            <div className="settings-row-info">
              <label htmlFor="net-allowlist" className="settings-row-label">
                {t('settings.network.allowlist')}
              </label>
              <span className="settings-row-desc">{t('settings.network.allowlistDesc')}</span>
            </div>
            <textarea
              id="net-allowlist"
              className="text-input mono"
              rows={3}
              spellCheck={false}
              disabled={!canManage || saving}
              data-testid="network-allowlist"
              placeholder={'api.openai.com\n*.anthropic.com'}
              value={allowlistText}
              onChange={(e) => {
                setAllowlistText(e.target.value);
                setDraft((prev) => ({ ...prev, mode: 'custom' }));
                setSavedNotice(false);
              }}
              style={{ width: '100%', resize: 'vertical', fontSize: 12 }}
            />
          </div>

          <div className="settings-row vertical">
            <div className="settings-row-info">
              <label htmlFor="net-blocklist" className="settings-row-label">
                {t('settings.network.blocklist')}
              </label>
              <span className="settings-row-desc">{t('settings.network.blocklistDesc')}</span>
            </div>
            <textarea
              id="net-blocklist"
              className="text-input mono"
              rows={3}
              spellCheck={false}
              disabled={!canManage || saving}
              data-testid="network-blocklist"
              placeholder={'metadata.google.internal\n169.254.169.254'}
              value={blocklistText}
              onChange={(e) => {
                setBlocklistText(e.target.value);
                setDraft((prev) => ({ ...prev, mode: 'custom' }));
                setSavedNotice(false);
              }}
              style={{ width: '100%', resize: 'vertical', fontSize: 12 }}
            />
          </div>
        </div>
      </section>

      {/* Live Policy Tester */}
      <section className="settings-group">
        <h3 className="settings-group-title">{t('settings.network.test.group')}</h3>
        <div className="settings-card">
          <form onSubmit={(e) => void handleTest(e)} className="settings-row" style={{ gap: 8, flexWrap: 'wrap' }}>
            <select className="text-input" data-testid="network-test-purpose" value={purpose}
              aria-label={t('settings.network.test.purpose')} style={{ width: 'auto', fontSize: 12 }}
              onChange={e => setPurpose(e.target.value)}>
              <option value="general">{t('settings.network.dns.general')}</option>
              {purposes.map(key => <option value={key} key={key}>{t(`settings.network.dns.${key}`)}</option>)}
            </select>
            <input
              type="url"
              className="text-input mono"
              style={{ flex: '1 1 180px', minWidth: 0, fontSize: 12 }}
              spellCheck={false}
              data-testid="network-test-url"
              aria-label={t('settings.network.test.url')}
              placeholder={t('settings.network.test.placeholder')}
              value={testUrl}
              onChange={(e) => setTestUrl(e.target.value)}
            />
            <button
              type="submit"
              className="btn sm"
              disabled={!testUrl.trim() || testing || invalidGrants}
              data-testid="network-test-btn"
            >
              <Activity size={13} />
              {testing ? t('settings.network.test.testing') : t('settings.network.test.run')}
            </button>
          </form>
          {testResult && (
            <div
              role="status"
              data-testid="network-test-result"
              className="settings-row"
              style={{
                borderTop: '1px solid var(--border-subtle)',
                color: testResult.allowed ? 'var(--success-text)' : 'var(--danger-text)',
                fontSize: 12,
              }}
            >
              <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                <strong>
                  {testResult.allowed
                    ? t('settings.network.test.allowed')
                    : t('settings.network.test.blocked')}
                </strong>
                {testResult.reason && <span className="mono">{testResult.reason}</span>}
                {testResult.resolved_addresses.length > 0 && (
                  <span className="mono">{testResult.resolved_addresses.join(', ')}</span>
                )}
              </div>
            </div>
          )}
        </div>
      </section>

      {/* Footer Actions */}
      {canManage && (
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          <button
            type="button"
            className="btn ghost sm"
            data-testid="network-reset-btn"
            disabled={saving || draft.mode === defaultMode}
            onClick={handleReset}
          >
            <RotateCcw size={13} />
            {t('settings.network.reset')}
          </button>
          <div style={{ display: 'flex', gap: 8 }}>
            {dirty && (
              <button
                type="button"
                className="btn sm"
                data-testid="network-discard-btn"
                disabled={saving}
                onClick={handleDiscard}
              >
                {t('common.cancel')}
              </button>
            )}
            <button
              type="button"
              className="btn primary sm"
              data-testid="network-save-btn"
              disabled={!dirty || saving || invalidGrants}
              onClick={() => void handleSave()}
            >
              {saving ? t('settings.network.saving') : t('settings.network.save')}
            </button>
          </div>
        </div>
      )}
      </>}
      <ConfirmDialog
        open={confirmRefreshOpen}
        tone="danger"
        title={t('common.refresh')}
        description={t('settings.network.discard')}
        confirmLabel={t('common.refresh')}
        cancelLabel={t('common.cancel')}
        onCancel={() => setConfirmRefreshOpen(false)}
        onConfirm={() => {
          setConfirmRefreshOpen(false);
          void load();
        }}
      />
    </div>
  );
}
