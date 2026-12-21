import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Cpu,
  Plug,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-react';

import { managementCapabilities } from './McpProvider';
import { lookupMcpMessage, type McpMessageKey } from './locale';
import type { McpCapabilitiesDto } from '@agistack/mcp-contracts/generated/McpCapabilitiesDto';
import { SlotHost, useI18n, usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { AddMcpServerRequest } from '@agistack/mcp-contracts/generated/AddMcpServerRequest';
import type { CapabilitiesStatusDto } from '@agistack/plugin-contracts/generated/CapabilitiesStatusDto';
import type { McpServerSummaryDto } from '@agistack/mcp-contracts/generated/McpServerSummaryDto';

const transportLabels = {
  stdio: 'stdio',
  http: 'Streamable HTTP',
  ws: 'WebSocket',
} as const;

export function McpSettingsPanel({ sdk, resources }: {
  sdk: PluginUiSdk;
  resources?: React.ReactNode;
}) {
  const { routes, commands } = sdk;
  const { capabilityGeneration } = usePluginScope(sdk);
  const i18n = useI18n();
  const tr = useCallback(
    (key: McpMessageKey, params?: Record<string, string | number>): string => {
      const hostVal = i18n.t(key, params);
      if (hostVal !== key) return hostVal;
      return lookupMcpMessage(i18n.locale, key, params);
    },
    [i18n],
  );
  const [access, setAccess] = useState<{
    sdk: PluginUiSdk;
    generation?: number;
    value: McpCapabilitiesDto | null;
  }>();
  const current = access?.sdk === sdk && access.generation === capabilityGeneration ? access.value : undefined;
  const canManage = current?.can_manage === true;
  const transports = Object.keys(transportLabels).filter(id => canManage && current?.transports.includes(id));
  const [servers, setServers] = useState<McpServerSummaryDto[]>([]);
  const toolCount = servers.reduce((sum, server) => sum + server.tool_count, 0);
  const [capabilities, setCapabilities] = useState<CapabilitiesStatusDto | null>(null);
  const [status, setStatus] = useState<string | null>(null);

  const [mcpName, setMcpName] = useState('');
  const [requestedTransport, setTransport] = useState('');
  const mcpTransport = transports.includes(requestedTransport) ? requestedTransport : transports[0];
  const [mcpCommand, setMcpCommand] = useState('');
  const [mcpArgs, setMcpArgs] = useState('');
  const [mcpUrl, setMcpUrl] = useState('');
  const [mcpToken, setMcpToken] = useState('');
  const [mcpBusy, setMcpBusy] = useState(false);

  const pending = useRef<symbol | null>(null);
  const clearDraft = useCallback(() => {
    setMcpName('');
    setMcpCommand('');
    setMcpArgs('');
    setMcpUrl('');
    setMcpToken('');
  }, []);
  const revoke = useCallback(() => {
    pending.current = null;
    setMcpBusy(false);
    setStatus(null);
    clearDraft();
  }, [clearDraft]);

  useEffect(() => {
    revoke();
    setServers([]);
    return () => { pending.current = null; };
  }, [sdk, revoke]);

  const [attempt, retry] = useState(0);
  useEffect(() => {
    let active = true;
    setMcpToken('');
    setTransport('');
    setCapabilities(null);
    void managementCapabilities(sdk).catch(() => null).then(value => {
      if (!active) return;
      if (!value?.can_manage) revoke();
      setAccess({ sdk, generation: capabilityGeneration, value });
    });
    if (commands.available('capabilities.status')) {
      void commands.execute<CapabilitiesStatusDto>('capabilities.status').then(value => {
        if (active) setCapabilities(value);
      }).catch(() => {});
    }
    return () => { active = false; };
  }, [sdk, commands, capabilityGeneration, attempt, revoke]);

  const listGeneration = useRef(0);
  const load = useCallback(async () => {
    const generation = ++listGeneration.current;
    try {
      const srv = await routes.fetch<McpServerSummaryDto[]>('/servers');
      if (generation === listGeneration.current) setServers(srv);
    } catch {
      if (generation !== listGeneration.current) return;
      setStatus(tr('mcp.loadError'));
    }
  }, [routes, tr]);

  useEffect(() => {
    void load();
    return () => { ++listGeneration.current; };
  }, [load]);

  // A revoked grant may still have a request in flight. Only its owner may
  // update the editor, release the lock, or trigger another server listing.
  async function changeServer<T>(request: () => Promise<T>, accepted: (result: T) => string) {
    if (!canManage || pending.current) return;
    const operation = Symbol();
    pending.current = operation;
    setMcpBusy(true);
    try {
      const result = await request();
      if (pending.current !== operation) return;
      setStatus(accepted(result));
    } catch {
      if (pending.current !== operation) return;
      setStatus(tr('mcp.changeUnconfirmed'));
    }
    await load();
    if (pending.current !== operation) return;
    pending.current = null;
    setMcpBusy(false);
  }

  const handleAddMcp = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (mcpBusy || !canManage || !mcpName.trim() || !transports.includes(mcpTransport)) return;
    if (!(mcpTransport === 'stdio' ? mcpCommand.trim() : mcpUrl.trim())) return;
    const req: AddMcpServerRequest = {
      name: mcpName.trim(),
      transport: mcpTransport,
      command: mcpTransport === 'stdio' ? mcpCommand.trim() : null,
      args: mcpTransport === 'stdio' && mcpArgs.trim() ? mcpArgs.trim().split(/\s+/) : [],
      url: mcpTransport !== 'stdio' ? mcpUrl.trim() : null,
      bearer_token: mcpTransport !== 'stdio' && mcpToken.trim() ? mcpToken.trim() : null,
      call_timeout_ms: 30000,
    };
    setMcpToken('');
    await changeServer(
      () => routes.fetch<Pick<McpServerSummaryDto, 'name' | 'tool_count'>>('/servers', {
        method: 'POST', body: JSON.stringify(req),
      }),
      added => {
        clearDraft();
        return tr('mcp.connected', { name: added.name, count: added.tool_count });
      },
    );
  };

  const handleReloadMcp = (name: string) => changeServer(
    () => routes.fetch<Pick<McpServerSummaryDto, 'name' | 'tool_count'>>(
      `/servers/${encodeURIComponent(name)}/reload`, { method: 'POST' },
    ),
    res => tr('mcp.reloaded', { name: res.name, count: res.tool_count }),
  );

  const handleDeleteMcp = (name: string) => changeServer(
    () => routes.fetch(`/servers/${encodeURIComponent(name)}`, { method: 'DELETE' }),
    () => tr('mcp.disconnected', { name }),
  );

  return (
    <div className="panel-stack">
      {status && (
        <div>
          <span className="pill neutral" role="status">{status}</span>
        </div>
      )}

      {resources ?? <SlotHost name="workspace.resources" props={{}} />}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Plug size={15} />
            {tr('mcp.title')}
          </span>
          <span className="count-badge">
            {tr('mcp.summaryBadge', {
              servers: servers.length,
              serverUnit: tr(servers.length === 1 ? 'mcp.serverOne' : 'mcp.serverMany'),
              tools: toolCount,
              toolUnit: tr(toolCount === 1 ? 'mcp.toolOne' : 'mcp.toolMany'),
            })}
          </span>
        </div>

        {current === null && <div role="alert">
          {tr('mcp.accessUnconfirmed')}
          <button type="button" className="btn ghost sm" onClick={() => retry(n => n + 1)}>
            {tr('mcp.retry')}
          </button>
        </div>}
        {current && !canManage && <p className="card-subtitle">{tr('mcp.readOnly')}</p>}
        {transports.length > 0 && <form onSubmit={(e) => void handleAddMcp(e)} className="plugin-form-grid">
          <div className="form-row">
            <span className="form-label">{tr('mcp.serverNameLabel')}</span>
            <input
              aria-label={tr('mcp.serverNameAria')}
              disabled={mcpBusy}
              className="text-input"
              placeholder={tr('mcp.serverNamePlaceholder')}
              value={mcpName}
              onChange={(e) => setMcpName(e.target.value)}
              required
            />
          </div>
          <div className="form-row">
            <span className="form-label">{tr('mcp.transportLabel')}</span>
            <select
              aria-label={tr('mcp.transportAria')}
              disabled={mcpBusy}
              className="select-input"
              value={mcpTransport}
              onChange={(e) => { setMcpToken(''); setTransport(e.target.value); }}
            >
              {transports.map(transport => <option value={transport} key={transport}>
                {transportLabels[transport as keyof typeof transportLabels]}
              </option>)}
            </select>
          </div>
          {mcpTransport === 'stdio' ? (
            <>
              <div className="form-row">
                <span className="form-label">{tr('mcp.commandLabel')}</span>
                <input
                  aria-label={tr('mcp.commandAria')}
                  disabled={mcpBusy}
                  className="text-input mono"
                  placeholder={tr('mcp.commandPlaceholder')}
                  value={mcpCommand}
                  onChange={(e) => setMcpCommand(e.target.value)}
                  required
                />
              </div>
              <div className="form-row">
                <span className="form-label">{tr('mcp.argsLabel')}</span>
                <input
                  aria-label={tr('mcp.argsAria')}
                  disabled={mcpBusy}
                  className="text-input mono"
                  placeholder={tr('mcp.argsPlaceholder')}
                  value={mcpArgs}
                  onChange={(e) => setMcpArgs(e.target.value)}
                />
              </div>
            </>
          ) : (
            <>
              <div className="form-row">
                <span className="form-label">{tr('mcp.endpointUrlLabel')}</span>
                <input
                  aria-label={tr('mcp.endpointUrlAria')}
                  disabled={mcpBusy}
                  className="text-input mono"
                  placeholder={mcpTransport === 'http' ? 'https://.../mcp' : 'wss://.../mcp'}
                  value={mcpUrl}
                  onChange={(e) => { setMcpToken(''); setMcpUrl(e.target.value); }}
                  required
                />
              </div>
              <div className="form-row">
                <span className="form-label">{tr('mcp.bearerTokenLabel')}</span>
                <input
                  aria-label={tr('mcp.bearerTokenAria')}
                  disabled={mcpBusy}
                  className="text-input"
                  type="password"
                  placeholder={tr('mcp.optionalPlaceholder')}
                  value={mcpToken}
                  onChange={(e) => setMcpToken(e.target.value)}
                />
              </div>
            </>
          )}
          <button type="submit" className="btn primary" disabled={mcpBusy || !mcpName.trim()}>
            <Plus size={14} />
            {tr('mcp.connectAction')}
          </button>
        </form>}

        {servers.length === 0 ? (
          <div className="empty-state">
            {tr('mcp.empty')}
          </div>
        ) : (
          <div className="panel-grid-2">
            {servers.map((s) => (
              <article key={s.name} className="sub-card">
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                    flexWrap: 'wrap',
                  }}
                >
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                    <strong>{s.name}</strong>
                    <span className={s.enabled ? 'pill ok' : 'pill'}>
                      <span className={`status-dot ${s.enabled ? 'ok' : ''}`} />
                      {tr('mcp.transportTools', { transport: s.transport, count: s.tool_count })}
                    </span>
                  </div>
                  {canManage && <div style={{ display: 'inline-flex', gap: 6 }}>
                    <button
                      type="button"
                      className="btn sm"
                      disabled={mcpBusy}
                      onClick={() => void handleReloadMcp(s.name)}
                    >
                      <RefreshCw size={12} />
                      {tr('mcp.reload')}
                    </button>
                    <button
                      type="button"
                      className="btn sm danger"
                      disabled={mcpBusy}
                      onClick={() => void handleDeleteMcp(s.name)}
                    >
                      <Trash2 size={12} />
                      {tr('mcp.remove')}
                    </button>
                  </div>}
                </div>
                <div className="mono" style={{ color: 'var(--text-muted)', fontSize: 11.5 }}>
                  {tr('mcp.timeout', { ms: s.call_timeout_ms })}
                </div>
              </article>
            ))}
          </div>
        )}
      </section>

      {capabilities && (
        <details className="card" data-testid="capabilities-summary">
          <summary className="card-title" style={{ cursor: 'pointer' }}>
            <span className="card-title-left">
              <Cpu size={15} />
              {tr('mcp.capabilitiesTitle')}
            </span>
            <span className="pill neutral">
              {tr('mcp.sandboxBadge', { backend: capabilities.sandbox_backend })}
            </span>
          </summary>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <span className={capabilities.lsp_active ? 'pill ok' : 'pill'}>
              {tr('mcp.lspStatus', {
                state: capabilities.lsp_active ? (capabilities.lsp_language ?? tr('mcp.stateActive')) : tr('mcp.stateIdle'),
              })}
            </span>
            <span className={capabilities.docker_available ? 'pill ok' : 'pill'}>
              {tr('mcp.dockerStatus', {
                state: capabilities.docker_available ? tr('mcp.stateAvailable') : tr('mcp.stateUnavailable'),
              })}
            </span>
            <span className={capabilities.browser_mounted ? 'pill ok' : 'pill'}>
              {tr('mcp.browserStatus', {
                state: capabilities.browser_mounted ? tr('mcp.stateMounted') : tr('mcp.stateOff'),
              })}
            </span>
            <span className={capabilities.cua_mounted ? 'pill ok' : 'pill'}>
              {tr('mcp.cuaStatus', {
                state: capabilities.cua_mounted ? tr('mcp.stateMounted') : tr('mcp.stateOff'),
              })}
            </span>
            <span className={capabilities.vector_index_enabled ? 'pill ok' : 'pill'}>
              {tr('mcp.vectorStatus', {
                state: capabilities.vector_index_enabled ? tr('mcp.stateOn') : tr('mcp.stateOff'),
              })}
            </span>
          </div>
        </details>
      )}
    </div>
  );
}
