import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Cpu,
  Plug,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-react';

import { managementCapabilities } from './McpProvider';
import type { McpCapabilitiesDto } from '@agistack/mcp-contracts/generated/McpCapabilitiesDto';
import { usePluginScope } from '@agistack/plugin-ui-sdk';
import type { AddMcpServerRequest } from '@agistack/mcp-contracts/generated/AddMcpServerRequest';
import type { CapabilitiesStatusDto } from '@agistack/plugin-contracts/generated/CapabilitiesStatusDto';
import type { McpServerSummaryDto } from '@agistack/mcp-contracts/generated/McpServerSummaryDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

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
  const { capabilityGeneration, locale } = usePluginScope(sdk);
  const zh = locale === 'zh-CN';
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
      setStatus(zh ? '无法读取 MCP 服务器。' : 'Could not load MCP servers.');
    }
  }, [routes, zh]);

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
      setStatus(zh ? '操作未确认，请检查服务器列表。' : 'Change unconfirmed. Check the server list.');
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
        return zh ? `已连接 MCP 服务器 “${added.name}”（${added.tool_count} 个工具）。`
          : `Connected MCP server "${added.name}" (${added.tool_count} tools).`;
      },
    );
  };

  const handleReloadMcp = (name: string) => changeServer(
    () => routes.fetch<Pick<McpServerSummaryDto, 'name' | 'tool_count'>>(
      `/servers/${encodeURIComponent(name)}/reload`, { method: 'POST' },
    ),
    res => zh ? `已重载 “${res.name}”（${res.tool_count} 个工具）。` : `Reloaded "${res.name}" (${res.tool_count} tools).`,
  );

  const handleDeleteMcp = (name: string) => changeServer(
    () => routes.fetch(`/servers/${encodeURIComponent(name)}`, { method: 'DELETE' }),
    () => zh ? `已断开 MCP 服务器 “${name}”。` : `Disconnected MCP server "${name}".`,
  );

  return (
    <div className="panel-stack">
      {status && (
        <div>
          <span className="pill neutral" role="status">{status}</span>
        </div>
      )}


      {resources}
      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Plug size={15} />
            MCP Servers
          </span>
          <span className="count-badge">
            {zh
              ? `${servers.length} 个服务器 · ${toolCount} 个工具`
              : `${servers.length} ${servers.length === 1 ? 'server' : 'servers'} · ${toolCount} ${toolCount === 1 ? 'tool' : 'tools'}`}
          </span>
        </div>

        {current === null && <div role="alert">
          {zh ? '未确认管理权限，仅显示服务器列表。' : 'Management access unconfirmed. Showing servers only.'}
          <button type="button" className="btn ghost sm" onClick={() => retry(n => n + 1)}>
            {zh ? '重试' : 'Retry'}
          </button>
        </div>}
        {current && !canManage && <p className="card-subtitle">{zh ? '服务器列表只读' : 'Server list is read-only'}</p>}
        {transports.length > 0 && <form onSubmit={(e) => void handleAddMcp(e)} className="plugin-form-grid">
          <div className="form-row">
            <span className="form-label">Server Name</span>
            <input
              aria-label="MCP server name"
              disabled={mcpBusy}
              className="text-input"
              placeholder="e.g. github"
              value={mcpName}
              onChange={(e) => setMcpName(e.target.value)}
              required
            />
          </div>
          <div className="form-row">
            <span className="form-label">Transport</span>
            <select
              aria-label="MCP transport"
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
                <span className="form-label">Command</span>
                <input
                  aria-label="MCP command"
                  disabled={mcpBusy}
                  className="text-input mono"
                  placeholder="e.g. npx"
                  value={mcpCommand}
                  onChange={(e) => setMcpCommand(e.target.value)}
                  required
                />
              </div>
              <div className="form-row">
                <span className="form-label">Args</span>
                <input
                  aria-label="MCP args"
                  disabled={mcpBusy}
                  className="text-input mono"
                  placeholder="Space separated"
                  value={mcpArgs}
                  onChange={(e) => setMcpArgs(e.target.value)}
                />
              </div>
            </>
          ) : (
            <>
              <div className="form-row">
                <span className="form-label">Endpoint URL</span>
                <input
                  aria-label="MCP URL"
                  disabled={mcpBusy}
                  className="text-input mono"
                  placeholder={mcpTransport === 'http' ? 'https://.../mcp' : 'wss://.../mcp'}
                  value={mcpUrl}
                  onChange={(e) => { setMcpToken(''); setMcpUrl(e.target.value); }}
                  required
                />
              </div>
              <div className="form-row">
                <span className="form-label">Bearer Token</span>
                <input
                  aria-label="MCP bearer token"
                  disabled={mcpBusy}
                  className="text-input"
                  type="password"
                  placeholder="Optional"
                  value={mcpToken}
                  onChange={(e) => setMcpToken(e.target.value)}
                />
              </div>
            </>
          )}
          <button type="submit" className="btn primary" disabled={mcpBusy || !mcpName.trim()}>
            <Plus size={14} />
            Connect MCP
          </button>
        </form>}

        {servers.length === 0 ? (
          <div className="empty-state">
            {zh ? '暂无已连接的 MCP 服务器。' : 'No connected MCP servers.'}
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
                      {s.transport} · {s.tool_count} tools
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
                      Reload
                    </button>
                    <button
                      type="button"
                      className="btn sm danger"
                      disabled={mcpBusy}
                      onClick={() => void handleDeleteMcp(s.name)}
                    >
                      <Trash2 size={12} />
                      Remove
                    </button>
                  </div>}
                </div>
                <div className="mono" style={{ color: 'var(--text-muted)', fontSize: 11.5 }}>
                  timeout: {s.call_timeout_ms}ms
                </div>
              </article>
            ))}
          </div>
        )}
      </section>

      {capabilities && (
        <details className="card" data-testid="capabilities-summary">
          <summary className="card-title" style={{cursor: 'pointer'}}>
            <span className="card-title-left">
              <Cpu size={15} />
              Runtime Capabilities &amp; Sandbox Status
            </span>
            <span className="pill neutral">{capabilities.sandbox_backend} sandbox</span>
          </summary>
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            <span className={capabilities.lsp_active ? 'pill ok' : 'pill'}>
              LSP: {capabilities.lsp_active ? (capabilities.lsp_language ?? 'active') : 'idle'}
            </span>
            <span className={capabilities.docker_available ? 'pill ok' : 'pill'}>
              Docker: {capabilities.docker_available ? 'available' : 'unavailable'}
            </span>
            <span className={capabilities.browser_mounted ? 'pill ok' : 'pill'}>
              Browser: {capabilities.browser_mounted ? 'mounted' : 'off'}
            </span>
            <span className={capabilities.cua_mounted ? 'pill ok' : 'pill'}>
              CUA: {capabilities.cua_mounted ? 'mounted' : 'off'}
            </span>
            <span className={capabilities.vector_index_enabled ? 'pill ok' : 'pill'}>
              Hybrid Vector Index: {capabilities.vector_index_enabled ? 'on' : 'off'}
            </span>
          </div>
        </details>
      )}
    </div>
  );
}
