import { usePluginScope } from '@agistack/plugin-ui-sdk';
import { useCallback, useEffect, useRef, useState } from 'react';
import type { ClientUiContributions, PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import { Box, CheckCircle2, Pause, Play, RefreshCw, Trash2, XCircle } from 'lucide-react';

interface SandboxCapabilities {
  hardware_isolated: boolean;
  supports_pause_resume: boolean;
  supports_snapshots: boolean;
  supports_remote_fs: boolean;
  supports_egress_policy: boolean;
  supports_persistent_session: boolean;
}

interface ProviderSummary {
  provider_id: string;
  display_name: string;
  active: boolean;
  capabilities: SandboxCapabilities;
}

interface SandboxStatus {
  active_provider: string;
  display_name: string;
  lifecycle: string;
  idle_timeout_secs: number;
  allow_internet_access: boolean;
  remote_fs_enabled: boolean;
  cubesandbox_api_url: string;
  cubesandbox_domain: string;
  cubesandbox_proxy_node_ip: string;
  cubesandbox_proxy_port: number;
  cubesandbox_template_id: string;
  cubesandbox_has_api_key: boolean;
  docker_image: string;
  active_sandbox_count: number;
  capabilities: SandboxCapabilities;
}

interface SandboxInstance {
  sandbox_id: string;
  provider_id: string;
  tenant_id: string;
  session_id: string;
  template_id: string;
  state: string;
  workdir: string;
  created_at_ms: number;
  last_used_at_ms: number;
}

interface TestResult {
  provider_id: string;
  healthy: boolean;
  latency_ms: number;
  message: string;
}

export function CloudSandboxSettingsView({ sdk, registerCloseGuard, reportIssue }: PluginSettingsViewProps) {
  const [status, setStatus] = useState<SandboxStatus | null>(null);
  const [providers, setProviders] = useState<ProviderSummary[]>([]);
  const [sandboxes, setSandboxes] = useState<SandboxInstance[]>([]);
  const [activeProvider, setActiveProvider] = useState('cubesandbox');
  const [lifecycle, setLifecycle] = useState('per_session');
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
  const [testResult, setTestResult] = useState<TestResult | null>(null);
  const zh = usePluginScope(sdk).locale.startsWith('zh');
  const [error, setError] = useState<'read'|'write'|'test'|null>(null);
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
        sdk.routes.fetch<SandboxStatus>('/status'),
        sdk.routes.fetch<{ providers?: ProviderSummary[] }>('/providers'),
        sdk.routes.fetch<{ sandboxes?: SandboxInstance[] }>('/sandboxes'),
      ]);
      if (token !== request.current) return;
      if (!st?.active_provider || !Array.isArray(provData?.providers) || !Array.isArray(sbxData?.sandboxes)) {
        throw new Error('Incomplete sandbox status');
      }
      reportIssue?.('read', false);
      reportIssue?.('write', false);
      setError(null);
      setStatus(st);
      setActiveProvider(st.active_provider);
      setLifecycle(st.lifecycle);
      setIdleTimeout(st.idle_timeout_secs);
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
      setError(previous => previous === 'write' ? previous : 'read');
    } finally {
      if (token === request.current) setLoading(false);
    }
  }, [sdk,reportIssue]);

  useEffect(() => {
    void loadAll();
    return () => { request.current++; };
  }, [loadAll]);

  const handleSave = async () => {
    if (locked) return;
    setSaving(true);
    setTestResult(null);
    setError(null);
    try {
      const payload: Record<string, unknown> = {
        active_provider: activeProvider,
        lifecycle,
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
      const data = await sdk.routes.fetch<TestResult>('/test', { method: 'POST' });
      setTestResult(data);
    } catch {
      setError('test');
    } finally {
      setTesting(false);
    }
  };

  const handleSandboxAction = async (sandboxId: string, action: 'pause' | 'resume' | 'delete') => {
    if (locked) return;
    const base = '/sandboxes/' + encodeURIComponent(sandboxId);
    const path = action === 'delete' ? base : base + '/' + action;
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

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16, padding: 16 }}>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Box size={18} />
          <h3 style={{ margin: 0 }}>Cloud Sandbox Infrastructure</h3>
        </div>
        <button type="button" disabled={busy} onClick={() => void loadAll()} style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <RefreshCw size={14} />
          {zh ? '刷新' : 'Refresh'}
        </button>
      </div>

      {error && (
        <div role="alert" className="pill err">
          {error === 'write'
            ? zh ? '尚未确认沙箱更改结果，请刷新并核对当前状态。' : 'Sandbox change unconfirmed. Refresh to check the current state.'
            : error === 'test'
              ? zh ? '连接测试未完成，请检查服务配置。' : 'Could not test the connection. Check the provider settings.'
              : zh ? '无法读取沙箱状态，请刷新后重试。' : 'Could not load sandbox status. Refresh to try again.'}
        </div>
      )}

      <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 12 }}>
        <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          <span>Active Sandbox Infrastructure</span>
          <select value={activeProvider} onChange={(e) => setActiveProvider(e.target.value)}>
            {providers.length > 0 ? (
              providers.map((p) => (
                <option key={p.provider_id} value={p.provider_id}>
                  {p.display_name} ({p.provider_id})
                </option>
              ))
            ) : (
              <>
                <option value="cubesandbox">CubeSandbox (MicroVM / E2B)</option>
                <option value="docker">Docker (Hardened Container)</option>
              </>
            )}
          </select>
        </label>

        <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          <span>Sandbox Lifecycle</span>
          <select value={lifecycle} onChange={(e) => setLifecycle(e.target.value)}>
            <option value="per_session">Per-Session Persistent</option>
            <option value="ephemeral">Ephemeral Per-Command</option>
          </select>
        </label>
      </div>

      {activeProvider === 'cubesandbox' && (
        <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 12, padding: 12, border: '1px solid var(--border-color, #333)', borderRadius: 8 }}>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>CubeAPI / E2B Endpoint URL</span>
            <input value={cubeApiUrl} onChange={(e) => setCubeApiUrl(e.target.value)} placeholder="http://127.0.0.1:3000" />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>Template ID</span>
            <input value={cubeTemplate} onChange={(e) => setCubeTemplate(e.target.value)} placeholder="base" />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>Sandbox Domain</span>
            <input value={cubeDomain} onChange={(e) => setCubeDomain(e.target.value)} placeholder="cube.app" />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>API Key {status?.cubesandbox_has_api_key ? '(configured)' : '(optional)'}</span>
            <input type="password" value={cubeApiKey} onChange={(e) => setCubeApiKey(e.target.value)} placeholder="Leave blank to keep existing" />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>CubeProxy Node IP (optional)</span>
            <input value={cubeProxyIp} onChange={(e) => setCubeProxyIp(e.target.value)} placeholder="10.0.0.12" />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>CubeProxy Port</span>
            <input type="number" value={cubeProxyPort} onChange={(e) => setCubeProxyPort(Number(e.target.value))} />
          </label>
        </div>
      )}

      {activeProvider === 'docker' && (
        <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 12, padding: 12, border: '1px solid var(--border-color, #333)', borderRadius: 8 }}>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>Docker Image</span>
            <input value={dockerImage} onChange={(e) => setDockerImage(e.target.value)} />
          </label>
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span>Idle Timeout (seconds)</span>
            <input type="number" value={idleTimeout} onChange={(e) => setIdleTimeout(Number(e.target.value))} />
          </label>
        </div>
      )}

      <label style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <input type="checkbox" checked={allowInternet} onChange={(e) => setAllowInternet(e.target.checked)} />
        <span>Allow outbound internet access inside cloud sandboxes</span>
      </label>

      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <button type="button" disabled={locked} onClick={() => void handleSave()}>
          {saving ? 'Applying...' : 'Apply & Hot-Switch Provider'}
        </button>
        <button type="button" disabled={locked} onClick={() => void handleTest()}>
          {testing ? 'Testing...' : 'Test Connection'}
        </button>
        {testResult && (
          <span role="status" style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 13 }}>
            {testResult.healthy ? <CheckCircle2 size={14} color="#22c55e" /> : <XCircle size={14} color="#ef4444" />}
            {testResult.healthy ? zh ? '连接正常' : 'Connected' : zh ? '连接失败' : 'Connection failed'}
            {Number.isFinite(testResult.latency_ms) && ` (${testResult.latency_ms}ms)`}
          </span>
        )}
      </div>

      <div>
        <h4 style={{ margin: '8px 0' }}>Active Session Sandboxes ({sandboxes.length})</h4>
        {sandboxes.length === 0 ? (
          <div style={{ opacity: 0.7, fontSize: 13 }}>No active cloud sandboxes for this tenant.</div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {sandboxes.map((s) => (
              <div key={s.sandbox_id} style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', padding: 8, border: '1px solid var(--border-color, #333)', borderRadius: 6 }}>
                <div>
                  <div style={{ fontWeight: 600 }}>{s.sandbox_id} ({s.provider_id})</div>
                  <div style={{ fontSize: 12, opacity: 0.75 }}>
                    Session: {s.session_id} · Template: {s.template_id} · State: {s.state}
                  </div>
                </div>
                <div style={{ display: 'flex', gap: 6 }}>
                  {s.state === 'running' && (
                    <button type="button" disabled={locked} title="Pause" onClick={() => void handleSandboxAction(s.sandbox_id, 'pause')}>
                      <Pause size={13} />
                    </button>
                  )}
                  {s.state === 'paused' && (
                    <button type="button" disabled={locked} title="Resume" onClick={() => void handleSandboxAction(s.sandbox_id, 'resume')}>
                      <Play size={13} />
                    </button>
                  )}
                  <button type="button" disabled={locked} title="Destroy" onClick={() => void handleSandboxAction(s.sandbox_id, 'delete')}>
                    <Trash2 size={13} />
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

export const agistackUi = {
  sdkVersion: 1,
  settings: {
    'cloud-sandbox-settings': CloudSandboxSettingsView,
  },
} satisfies ClientUiContributions;

