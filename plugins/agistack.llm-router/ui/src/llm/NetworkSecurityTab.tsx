import { useEffect, useState } from 'react';
import { Activity, ArrowLeft, CircleAlert, Copy, RefreshCw, ShieldAlert, ShieldCheck } from 'lucide-react';

import { useNetworkPolicy } from './useNetworkPolicy';
import { useI18n } from '@agistack/plugin-ui-sdk';

import type { LlmNetworkResultDto } from '@agistack/llm-router-contracts/generated/LlmNetworkResultDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

const outcomes = {
  public: 'ok',
  synthetic_blocked: 'warning',
  synthetic_allowed: 'ok',
  local: 'ok',
  mixed: 'error',
  denied: 'error',
  dns_failed: 'error',
  connected: 'ok',
  credentials_rejected: 'error',
  catalog_only: 'warning',
  tls_failed: 'error',
  unreachable: 'error',
  missing_key: 'warning',
  provider_error: 'error',
  rate_limited: 'warning',
  unknown: 'error',
} as const;

function CheckResult({ result }: { result: LlmNetworkResultDto }) {
  const { t } = useI18n();
  const status = Object.hasOwn(outcomes, result.status)
    ? (result.status as keyof typeof outcomes)
    : 'unknown';
  const tone = outcomes[status];
  const Icon = tone === 'ok' ? ShieldCheck : tone === 'warning' ? ShieldAlert : CircleAlert;
  return (
    <div className={`llm-net-note ${tone}`} role="status" data-testid="llm-network-result">
      <Icon size={18} />
      <div>
        <strong>{t(`models.network.status.${status}`)}</strong>
        <p>{t(`models.network.detail.${status}`)}</p>
        <small className="mono">
          {result.addresses.length > 0 && <span>{result.addresses.join(', ')}</span>}
          <span>{result.latency_ms} ms</span>
          {result.diagnostic_id && <span>{result.diagnostic_id}</span>}
        </small>
      </div>
    </div>
  );
}

function Diagnostic({ id }: { id: string }) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);
  async function copy() {
    try {
      await navigator.clipboard.writeText(id);
      setCopied(true);
    } catch {
      setCopied(false);
    }
  }
  return (
    <div className="llm-net-row">
      <p>
        {t('models.network.diagnostic')} <code>{id}</code>
      </p>
      <button type="button" className="btn ghost sm" onClick={() => void copy()}>
        <Copy size={13} />
        {copied ? t('common.copied') : t('common.copy')}
      </button>
    </div>
  );
}

interface Props {
  sdk: PluginUiSdk;
  provider?: string;
  diagnosticId?: string;
  recovery: boolean;
  onClose?: () => void;
  registerGuard: (guard: () => boolean) => () => void;
}

export default function NetworkSecurityTab({
  sdk,
  provider,
  diagnosticId,
  recovery,
  onClose,
  registerGuard,
}: Props) {
  const { t } = useI18n();
  const net = useNetworkPolicy(sdk, provider);
  const { policy, endpoint, pending, changed, saving, failure } = net;
  const cloud = policy?.profile === 'cloud';
  const scope = cloud ? t('models.network.cloud') : t('models.network.desktop');
  const enabled = endpoint?.enabled ?? false;
  const locked = endpoint?.source === 'environment' || (policy?.managed && !enabled);
  const overridden = policy?.managed && endpoint?.source === 'settings';
  const busy = pending !== null;
  const diagnostic = diagnosticId && /^[a-zA-Z0-9_-]{1,96}$/.test(diagnosticId) ? diagnosticId : undefined;

  useEffect(
    () => registerGuard(() => !saving && (!changed || window.confirm(t('models.network.discard')))),
    [registerGuard, changed, saving, t],
  );

  return (
    <section className="llm-net" data-testid="llm-network-panel">
      <div className="llm-net-row">
        <div>
          <h3>{t('models.network.title')}</h3>
          {policy?.can_manage && <p>{scope}</p>}
        </div>
        {policy?.can_manage && policy.endpoints.length > 0 && (
          <select
            className="select-input"
            data-testid="llm-network-provider"
            aria-label={t('models.network.provider')}
            value={endpoint?.id ?? ''}
            onChange={(e) => net.select(e.target.value)}
            disabled={changed || saving}
          >
            <option value="" disabled>
              {t('models.network.choose')}
            </option>
            {policy.endpoints.map((item) => (
              <option key={item.id} value={item.id}>
                {item.name} · {item.host}
                {!item.available
                  ? t('models.network.inactive')
                  : policy.managed && item.source === 'settings'
                    ? t('models.network.savedRule')
                    : item.enabled
                      ? t('models.network.trusted')
                      : ''}
              </option>
            ))}
          </select>
        )}
      </div>

      {pending === 'load' && <p role="status">{t('common.loading')}</p>}
      {failure && (
        <div className="llm-net-note error" role="alert">
          <CircleAlert size={17} />
          <div>
            <p>{t(`models.network.failure.${failure}`)}</p>
            {!policy && (
              <button
                type="button"
                className="btn sm"
                onClick={() => void net.load()}
                data-testid="llm-network-reload"
              >
                {t('models.network.reload')}
              </button>
            )}
          </div>
        </div>
      )}
      {policy && !policy.can_manage && (
        <div className="llm-net-note warning">
          <ShieldAlert size={17} />
          <p>{t('models.network.restricted')}</p>
        </div>
      )}
      {net.saved && policy?.can_manage && (
        <p className="llm-net-feedback" role="status">
          {t(`models.network.saved.${net.saved}`)}
        </p>
      )}
      {policy?.can_manage && !endpoint && (
        <p>{t(policy.endpoints.length ? 'models.network.selectHint' : 'models.network.empty')}</p>
      )}
      {policy && endpoint && (
        <>
          {net.result && <CheckResult result={net.result} />}
          <div className="llm-net-box">
            <div className="llm-net-row">
              <div>
                <strong>{endpoint.host}</strong>
                <p className="mono">
                  {endpoint.scheme.toUpperCase()} · {endpoint.port}
                </p>
              </div>
              <small>
                {t(
                  !endpoint.available
                    ? 'models.network.unavailable'
                    : endpoint.source === 'environment'
                      ? 'models.network.environment'
                      : overridden
                        ? 'models.network.savedRuleLabel'
                        : enabled
                          ? 'models.network.configured'
                          : 'models.network.strict',
                )}
              </small>
            </div>
            <div className="llm-net-row">
              <div>
                <strong>{t('models.network.toggle')}</strong>
                <p>
                  {t(
                    locked
                      ? 'models.network.locked'
                      : overridden
                        ? 'models.network.overridden'
                        : 'models.network.hint',
                  )}
                </p>
              </div>
              <label className="toggle-switch llm-net-toggle">
                <input
                  type="checkbox"
                  role="switch"
                  aria-label={t('models.network.toggle')}
                  data-testid="llm-network-toggle"
                  checked={changed ? !enabled : enabled}
                  onChange={net.toggle}
                  disabled={!net.editable}
                />
                <span className="toggle-track" aria-hidden="true">
                  <span className="toggle-thumb" />
                </span>
              </label>
            </div>
            {changed &&
              (enabled ? (
                <p className="llm-net-revoke">
                  {t(overridden ? 'models.network.revokeManaged' : 'models.network.revokeHint')}
                </p>
              ) : (
                <label className="llm-net-ack">
                  <input
                    type="checkbox"
                    data-testid="llm-network-ack"
                    checked={net.confirmed}
                    disabled={saving}
                    onChange={(e) => net.setConfirmed(e.target.checked)}
                  />
                  <span>
                    {t(cloud ? 'models.network.ackCloud' : 'models.network.ackDesktop', {
                      host: endpoint.host,
                    })}
                  </span>
                </label>
              ))}
            <details>
              <summary>{t('models.network.restrictions')}</summary>
              <p>{t('models.network.limits')}</p>
            </details>
          </div>
          {endpoint.available && (
            <div className="llm-net-row">
              <p>{t(changed ? 'models.network.unsaved' : 'models.network.probeHint')}</p>
              <button
                type="button"
                className="btn sm"
                disabled={busy || changed}
                data-testid="llm-network-probe"
                onClick={() => net.check('probe')}
              >
                <Activity size={14} />
                {t(pending === 'probe' ? 'models.testing' : 'models.testConnection')}
              </button>
            </div>
          )}
        </>
      )}
      {diagnostic && <Diagnostic id={diagnostic} />}
      <div className="llm-net-actions">
        {onClose && (
          <button
            type="button"
            className="btn sm ghost"
            data-testid="llm-network-back"
            onClick={onClose}
            disabled={saving}
          >
            <ArrowLeft size={14} />
            {t(recovery ? 'models.network.back' : 'common.close')}
          </button>
        )}
        {changed ? (
          <>
            <button
              type="button"
              className="btn sm"
              data-testid="llm-network-cancel"
              disabled={saving}
              onClick={net.resetDraft}
            >
              {t('common.cancel')}
            </button>
            <button
              type="button"
              className={`btn sm ${enabled ? 'danger' : 'primary'}`}
              data-testid="llm-network-save"
              onClick={net.save}
              disabled={!net.editable || (!enabled && !net.confirmed)}
            >
              {t(saving ? 'common.saving' : enabled ? 'models.network.revoke' : 'models.network.save')}
            </button>
          </>
        ) : (
          endpoint?.available && (
            <button
              type="button"
              className="btn sm"
              data-testid="llm-network-dns"
              disabled={busy}
              onClick={() => net.check('dns')}
            >
              <RefreshCw size={13} className={pending === 'dns' ? 'spin' : undefined} />
              {t(pending === 'dns' ? 'models.network.checking' : 'models.network.recheck')}
            </button>
          )
        )}
      </div>
    </section>
  );
}
