import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  Box,
  CheckCircle2,
  Pause,
  Play,
  RefreshCw,
  Trash2,
  XCircle,
} from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { ClientUiContributions, PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { CloudSandboxInstanceDto } from '@agistack/cloud-sandbox-contracts/generated/CloudSandboxInstanceDto';
import type { CloudSandboxStatusDto } from '@agistack/cloud-sandbox-contracts/generated/CloudSandboxStatusDto';
import type { SandboxProviderSummaryDto } from '@agistack/cloud-sandbox-contracts/generated/SandboxProviderSummaryDto';
import type { TestCloudSandboxResponse } from '@agistack/cloud-sandbox-contracts/generated/TestCloudSandboxResponse';
import { en, translateCloudSandbox, zhCN } from './locale';
import type { CloudSandboxI18nKey } from './locale';

export function CloudSandboxSettingsView({
  sdk,
  registerCloseGuard,
  reportIssue,
}: PluginSettingsViewProps) {
  const { t, locale } = useI18n();
  const scopeLocale = usePluginScope(sdk).locale;
  const effectiveLocale = scopeLocale || locale;
  const zh = effectiveLocale.startsWith('zh');
  const tr = (key: CloudSandboxI18nKey, params?: Record<string, string | number>) =>
    translateCloudSandbox(key, effectiveLocale, t, params);

  const [status, setStatus] = useState<CloudSandboxStatusDto | null>(null);
  const [providers, setProviders] = useState<SandboxProviderSummaryDto[]>([]);
  const [sandboxes, setSandboxes] = useState<CloudSandboxInstanceDto[]>([]);
  const [activeProvider, setActiveProvider] = useState('cubesandbox');
  const [lifecycle, setLifecycle] = useState('per_session');
  const [persistenceMode, setPersistenceMode] = useState('ephemeral_local_dev');
  const [idleTimeout, setIdleTimeout] = useState(600);
  const [allowInternet, setAllowInternet] = useState(false);
  const [cubeApiUrl, setCubeApiUrl] = useState('http://127.0.0.1:3000');
  const [cubeDomain, setCubeDomain] = useState('cube.app');
  const [cubeProxyIp, setCubeProxyIp] = useState('');
  const [cubeProxyPort, setCubeProxyPort] = useState(80);
  const [cubeTemplate, setCubeTemplate] = useState('base');
  const [cubeApiKey, setCubeApiKey] = useState('');
  const [dockerImage, setDockerImage] = useState('agistack/execd:latest');
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<TestCloudSandboxResponse | null>(null);
  const [pendingDestroy, setPendingDestroy] = useState<CloudSandboxInstanceDto | null>(null);
  const [error, setError] = useState<'read' | 'write' | 'test' | null>(null);
  const [loading, setLoading] = useState(true);
  const busy = loading || saving || testing;
  const locked = busy || error === 'write' || error === 'read';

  const request = useRef(0);
  useEffect(() => registerCloseGuard?.(() => !saving), [registerCloseGuard, saving]);

  const loadAll = useCallback(async () => {
    const token = ++request.current;
    try {
      setLoading(true);
      const [st, provData, sbxData] = await Promise.all([
        sdk.routes.fetch<CloudSandboxStatusDto>('/status'),
        sdk.routes.fetch<{ providers?: SandboxProviderSummaryDto[] }>('/providers'),
        sdk.routes.fetch<{ sandboxes?: CloudSandboxInstanceDto[] }>('/sandboxes'),
      ]);
      if (token !== request.current) return;
      if (
        !st?.active_provider ||
        !Array.isArray(provData?.providers) ||
        !Array.isArray(sbxData?.sandboxes)
      ) {
        throw new Error('Incomplete sandbox status');
      }
      reportIssue?.('read', false);
      reportIssue?.('write', false);
      setError(null);
      setStatus(st);
      setActiveProvider(st.active_provider);
      setLifecycle(st.lifecycle);
      setPersistenceMode(st.persistence_mode || 'ephemeral_local_dev');
      setIdleTimeout(Number(st.idle_timeout_secs));
      setAllowInternet(st.allow_internet_access);
      setCubeApiUrl(st.cubesandbox_api_url);
      setCubeDomain(st.cubesandbox_domain);
      setCubeProxyIp(st.cubesandbox_proxy_node_ip);
      setCubeProxyPort(st.cubesandbox_proxy_port);
      setCubeTemplate(st.cubesandbox_template_id);
      setDockerImage(st.docker_image);
      setProviders(provData.providers);
      setSandboxes(sbxData.sandboxes);
    } catch {
      if (token !== request.current) return;
      reportIssue?.('read', true);
      setError((previous) => (previous === 'write' ? previous : 'read'));
    } finally {
      if (token === request.current) setLoading(false);
    }
  }, [sdk, reportIssue]);

  useEffect(() => {
    void loadAll();
    return () => {
      request.current++;
    };
  }, [loadAll]);

  const handleSave = async () => {
    if (locked) return;
    setSaving(true);
    setTestResult(null);
    setError(null);
    try {
      const payload: Record<string, unknown> = {
        active_provider: activeProvider,
        lifecycle: persistenceMode === 'durable_volume' ? 'per_session' : lifecycle,
        persistence_mode: persistenceMode,
        idle_timeout_secs: Number(idleTimeout) || 600,
        allow_internet_access: allowInternet,
        cubesandbox_api_url: cubeApiUrl,
        cubesandbox_domain: cubeDomain,
        cubesandbox_proxy_node_ip: cubeProxyIp,
        cubesandbox_proxy_port: Number(cubeProxyPort) || 80,
        cubesandbox_template_id: cubeTemplate,
        docker_image: dockerImage,
      };
      if (cubeApiKey.trim()) {
        payload.cubesandbox_api_key = cubeApiKey.trim();
      }
      await sdk.routes.fetch('/configure', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(payload),
      });
      setCubeApiKey('');
      await loadAll();
    } catch {
      reportIssue?.('write', true);
      setError('write');
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async () => {
    if (locked) return;
    setTesting(true);
    setError(null);
    setTestResult(null);
    try {
      const data = await sdk.routes.fetch<TestCloudSandboxResponse>('/test', { method: 'POST' });
      setTestResult(data);
    } catch {
      setError('test');
    } finally {
      setTesting(false);
    }
  };

  const handleSandboxAction = async (sandboxId: string, action: 'pause' | 'resume' | 'delete') => {
    if (locked) return;
    const base = `/sandboxes/${encodeURIComponent(sandboxId)}`;
    const path = action === 'delete' ? base : `${base}/${action}`;
    setSaving(true);
    setTestResult(null);
    try {
      await sdk.routes.fetch(path, { method: action === 'delete' ? 'DELETE' : 'POST' });
      await loadAll();
    } catch {
      reportIssue?.('write', true);
      setError('write');
    } finally {
      setSaving(false);
    }
  };

  const latencyMs = testResult ? Number(testResult.latency_ms) : NaN;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16, padding: 16 }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Box size={18} />
          <h3 style={{ margin: 0 }}>{tr('cloudSandbox.title')}</h3>
        </div>
        <button
          type="button"
          className="btn sm"
          disabled={busy}
          onClick={() => void loadAll()}
          style={{ display: 'flex', alignItems: 'center', gap: 6 }}
        >
          <RefreshCw size={14} />
          {tr('cloudSandbox.refresh')}
        </button>
      </div>

      {error && (
        <div role="alert" className="pill err">
          {error === 'write'
            ? zh
              ? '尚未确认沙箱更改结果，请刷新并核对当前状态。'
              : 'Sandbox change unconfirmed. Refresh to check the current state.'
            : error === 'test'
              ? zh
                ? '连接测试未完成，请检查服务配置。'
                : 'Could not test the connection. Check the provider settings.'
              : zh
                ? '无法读取沙箱状态，请刷新后重试。'
                : 'Could not load sandbox status. Refresh to try again.'}
        </div>
      )}

      {status && (
        <section
          style={{
            display: 'flex',
            flexDirection: 'column',
            gap: 8,
            padding: 12,
            border: '1px solid var(--border-subtle)',
            borderRadius: 8,
          }}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
            <strong>{tr('cloudSandbox.healthCardTitle')}</strong>
            <span className={status.degraded ? 'pill warn' : 'pill ok'}>
              {status.degraded
                ? (status.effective_provider ?? status.active_provider)
                : tr('cloudSandbox.healthyStatus')}
            </span>
          </div>
          <div
            className="mono"
            style={{ display: 'flex', flexWrap: 'wrap', gap: 16, fontSize: 12 }}
          >
            <span>
              {tr('cloudSandbox.configuredProvider')}: <strong>{status.active_provider}</strong>
            </span>
            <span>
              {tr('cloudSandbox.effectiveProvider')}:{' '}
              <strong>{status.effective_provider ?? status.active_provider}</strong>
            </span>
            <span>
              {tr('cloudSandbox.fallbackProvider')}:{' '}
              <strong>
                {status.fallback_enabled && status.fallback_provider
                  ? status.fallback_provider
                  : tr('cloudSandbox.fallbackDisabled')}
              </strong>
            </span>
            <span>
              {tr('cloudSandbox.persistenceStatusLabel')}:{' '}
              <strong>
                {status.durable_workspace_supported
                  ? tr('cloudSandbox.persistenceDurableBadge')
                  : tr('cloudSandbox.persistenceEphemeralBadge')}
              </strong>
            </span>
          </div>
          {status.degraded && (
            <div
              role="status"
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 8,
                color: 'var(--warning-text)',
                fontSize: 12.5,
              }}
            >
              <AlertTriangle size={14} />
              <span>
                {tr('cloudSandbox.degradedBanner', {
                  effective: status.effective_provider ?? status.active_provider,
                  configured: status.active_provider,
                })}
                {status.fallback_reason ? ` ${status.fallback_reason}` : ''}
              </span>
            </div>
          )}
        </section>
      )}

      <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 12 }}>
        <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          <span>{tr('cloudSandbox.activeProviderLabel')}</span>
          <select
            className="select-input"
            value={activeProvider}
            onChange={(e) => setActiveProvider(e.target.value)}
          >
            {providers.length > 0 ? (
              providers.map((p) => (
                <option key={p.provider_id} value={p.provider_id}>
                  {p.display_name} ({p.provider_id})
                </option>
              ))
            ) : (
              <>
                <option value="cubesandbox">{tr('cloudSandbox.cubeOption')}</option>
                <option value="docker">{tr('cloudSandbox.dockerOption')}</option>
              </>
            )}
          </select>
        </label>

        <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          <span>{tr('cloudSandbox.lifecycleLabel')}</span>
          <select
            className="select-input"
            value={persistenceMode === 'durable_volume' ? 'per_session' : lifecycle}
            disabled={persistenceMode === 'durable_volume'}
            onChange={(e) => setLifecycle(e.target.value)}
          >
            <option value="per_session">{tr('cloudSandbox.lifecyclePerSession')}</option>
            <option value="ephemeral">{tr('cloudSandbox.lifecycleEphemeral')}</option>
          </select>
        </label>

        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, gridColumn: '1 / -1' }}>
          <span>{tr('cloudSandbox.persistenceModeLabel')}</span>
          <select
            className="select-input"
            value={persistenceMode}
            onChange={(e) => {
              const nextMode = e.target.value;
              setPersistenceMode(nextMode);
              if (nextMode === 'durable_volume') {
                setLifecycle('per_session');
              }
            }}
          >
            <option value="ephemeral_local_dev">{tr('cloudSandbox.persistenceEphemeral')}</option>
            <option value="durable_volume">{tr('cloudSandbox.persistenceDurable')}</option>
          </select>
        </label>
      </div>

      {activeProvider === 'cubesandbox' && (
        <div
          style={{
            display: 'grid',
            gridTemplateColumns: '1fr 1fr',
            gap: 12,
            padding: 12,
            border: '1px solid var(--border-subtle)',
            borderRadius: 8,
          }}
        >
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudSandbox.cubeUrlLabel')}</span>
            <input
              className="text-input"
              value={cubeApiUrl}
              onChange={(e) => setCubeApiUrl(e.target.value)}
              placeholder="http://127.0.0.1:3000"
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudSandbox.cubeTemplateLabel')}</span>
            <input
              className="text-input"
              value={cubeTemplate}
              onChange={(e) => setCubeTemplate(e.target.value)}
              placeholder="base"
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudSandbox.cubeDomainLabel')}</span>
            <input
              className="text-input"
              value={cubeDomain}
              onChange={(e) => setCubeDomain(e.target.value)}
              placeholder="cube.app"
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>
              {status?.cubesandbox_has_api_key
                ? tr('cloudSandbox.cubeApiKeyConfigured')
                : tr('cloudSandbox.cubeApiKeyOptional')}
            </span>
            <input
              type="password"
              className="text-input"
              value={cubeApiKey}
              onChange={(e) => setCubeApiKey(e.target.value)}
              placeholder={tr('cloudSandbox.cubeApiKeyPlaceholder')}
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudSandbox.cubeProxyIpLabel')}</span>
            <input
              className="text-input"
              value={cubeProxyIp}
              onChange={(e) => setCubeProxyIp(e.target.value)}
              placeholder="10.0.0.12"
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudSandbox.cubeProxyPortLabel')}</span>
            <input
              type="number"
              className="text-input"
              value={cubeProxyPort}
              onChange={(e) => setCubeProxyPort(Number(e.target.value))}
            />
          </label>
        </div>
      )}

      {activeProvider === 'docker' && (
        <div
          style={{
            display: 'grid',
            gridTemplateColumns: '1fr 1fr',
            gap: 12,
            padding: 12,
            border: '1px solid var(--border-subtle)',
            borderRadius: 8,
          }}
        >
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudSandbox.dockerImageLabel')}</span>
            <input
              className="text-input"
              value={dockerImage}
              onChange={(e) => setDockerImage(e.target.value)}
            />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>{tr('cloudSandbox.idleTimeoutLabel')}</span>
            <input
              type="number"
              className="text-input"
              value={idleTimeout}
              onChange={(e) => setIdleTimeout(Number(e.target.value))}
            />
          </label>
        </div>
      )}

      <label style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <input
          type="checkbox"
          checked={allowInternet}
          onChange={(e) => setAllowInternet(e.target.checked)}
        />
        <span>{tr('cloudSandbox.allowInternet')}</span>
      </label>

      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <button
          type="button"
          className="btn primary"
          disabled={locked}
          onClick={() => void handleSave()}
        >
          {saving ? tr('cloudSandbox.applying') : tr('cloudSandbox.applySwitch')}
        </button>
        <button
          type="button"
          className="btn"
          disabled={locked}
          onClick={() => void handleTest()}
        >
          {testing ? tr('cloudSandbox.testing') : tr('cloudSandbox.testConnection')}
        </button>
        {testResult && (
          <span
            role="status"
            style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 13 }}
          >
            {testResult.healthy ? (
              <CheckCircle2 size={14} style={{ color: 'var(--success-text)' }} />
            ) : (
              <XCircle size={14} style={{ color: 'var(--danger-text)' }} />
            )}
            {testResult.healthy
              ? zh
                ? '连接正常'
                : 'Connected'
              : zh
                ? '连接失败'
                : 'Connection failed'}
            {Number.isFinite(latencyMs) && ` (${latencyMs}ms)`}
          </span>
        )}
      </div>

      <div>
        <h4 style={{ margin: '8px 0' }}>
          {tr('cloudSandbox.activeSandboxes', { count: sandboxes.length })}
        </h4>
        {sandboxes.length === 0 ? (
          <div style={{ opacity: 0.7, fontSize: 13 }}>{tr('cloudSandbox.noSandboxes')}</div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {sandboxes.map((s) => (
              <div
                key={s.sandbox_id}
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  padding: 8,
                  border: '1px solid var(--border-subtle)',
                  borderRadius: 6,
                }}
              >
                <div>
                  <div style={{ fontWeight: 600 }}>
                    {s.sandbox_id} ({s.provider_id})
                  </div>
                  <div style={{ fontSize: 12, opacity: 0.75 }}>
                    {tr('cloudSandbox.sandboxMeta', {
                      session: s.session_id,
                      template: s.template_id,
                      state: s.state,
                    })}
                  </div>
                </div>
                <div style={{ display: 'flex', gap: 6 }}>
                  {s.state === 'running' && (
                    <button
                      type="button"
                      className="btn sm"
                      disabled={locked}
                      title={tr('cloudSandbox.pause')}
                      onClick={() => void handleSandboxAction(s.sandbox_id, 'pause')}
                    >
                      <Pause size={13} />
                    </button>
                  )}
                  {s.state === 'paused' && (
                    <button
                      type="button"
                      className="btn sm"
                      disabled={locked}
                      title={tr('cloudSandbox.resume')}
                      onClick={() => void handleSandboxAction(s.sandbox_id, 'resume')}
                    >
                      <Play size={13} />
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn sm danger"
                    disabled={locked}
                    title={tr('cloudSandbox.destroy')}
                    aria-label={tr('cloudSandbox.destroy')}
                    onClick={() => setPendingDestroy(s)}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      <ConfirmDialog
        open={pendingDestroy !== null}
        destructive
        title={tr('cloudSandbox.destroyTitle')}
        description={
          pendingDestroy
            ? tr('cloudSandbox.destroyDesc', {
                id: pendingDestroy.sandbox_id,
                provider: pendingDestroy.provider_id,
              })
            : ''
        }
        confirmLabel={tr('cloudSandbox.confirm')}
        cancelLabel={tr('cloudSandbox.cancel')}
        onCancel={() => setPendingDestroy(null)}
        onConfirm={() => {
          const target = pendingDestroy;
          setPendingDestroy(null);
          if (target) void handleSandboxAction(target.sandbox_id, 'delete');
        }}
      />
    </div>
  );
}

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  settings: {
    'cloud-sandbox-settings': CloudSandboxSettingsView,
  },
} satisfies ClientUiContributions;
