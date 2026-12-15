import React, { useCallback, useEffect, useState } from 'react';
import {
  Cpu,
  Plug,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-react';

import { SlotHost, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { AddMcpServerRequest } from '@agistack/mcp-contracts/generated/AddMcpServerRequest';
import type { CapabilitiesStatusDto } from '@agistack/plugin-contracts/generated/CapabilitiesStatusDto';
import type { McpServerSummaryDto } from '@agistack/mcp-contracts/generated/McpServerSummaryDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export function McpSettingsPanel({ sdk, resources, settings }: {
  sdk: PluginUiSdk;
  resources?: React.ReactNode;
  settings?: (onSaved: () => void) => React.ReactNode;
}) {
  const { routes, commands } = sdk;
  const { capabilityGeneration } = usePluginScope(sdk);
  const [servers, setServers] = useState<McpServerSummaryDto[]>([]);
  const [capabilities, setCapabilities] = useState<CapabilitiesStatusDto | null>(null);
  const [status, setStatus] = useState<string | null>(null);

  const [mcpName, setMcpName] = useState('');
  const [mcpTransport, setMcpTransport] = useState<'stdio' | 'http' | 'ws'>('stdio');
  const [mcpCommand, setMcpCommand] = useState('');
  const [mcpArgs, setMcpArgs] = useState('');
  const [mcpUrl, setMcpUrl] = useState('');
  const [mcpToken, setMcpToken] = useState('');
  const [mcpBusy, setMcpBusy] = useState(false);

  const refreshCapabilities = useCallback(() => {
    if (commands.available('capabilities.status')) {
      void commands.execute<CapabilitiesStatusDto>('capabilities.status').then(setCapabilities).catch(() => setCapabilities(null));
    }
  }, [commands, capabilityGeneration]);
  const load = useCallback(async () => {
    try {
      const srv = await routes.fetch<McpServerSummaryDto[]>('/servers');
      setServers(srv);
      refreshCapabilities();
    } catch (err) {
      setStatus(`Failed to load settings: ${String(err)}`);
    }
  }, [routes, refreshCapabilities]);

  useEffect(() => {
    void load();
  }, [load]);
  const handleAddMcp = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!mcpName.trim()) return;
    setMcpBusy(true);
    try {
      const req: AddMcpServerRequest = {
        name: mcpName.trim(),
        transport: mcpTransport,
        command: mcpTransport === 'stdio' ? mcpCommand.trim() : null,
        args: mcpTransport === 'stdio' && mcpArgs.trim() ? mcpArgs.trim().split(/\s+/) : [],
        url: mcpTransport !== 'stdio' ? mcpUrl.trim() : null,
        bearer_token: mcpToken.trim() ? mcpToken.trim() : null,
        call_timeout_ms: 30000,
      };
      const added = await routes.fetch<McpServerSummaryDto>('/servers', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      setStatus(`Connected MCP server "${added.name}" (${added.tool_count} tools).`);
      setMcpName('');
      setMcpCommand('');
      setMcpArgs('');
      setMcpUrl('');
      setMcpToken('');
      await load();
    } catch (err) {
      setStatus(`Failed to connect MCP server: ${String(err)}`);
    } finally {
      setMcpBusy(false);
    }
  };

  const handleReloadMcp = async (name: string): Promise<void> => {
    try {
      const res = await routes.fetch<{ name: string; tool_count: number }>(
        `/servers/${encodeURIComponent(name)}/reload`,
        { method: 'POST' },
      );
      setStatus(`Reloaded "${res.name}" (${res.tool_count} tools).`);
      await load();
    } catch (err) {
      setStatus(`Reload failed for "${name}": ${String(err)}`);
    }
  };

  const handleDeleteMcp = async (name: string): Promise<void> => {
    try {
      await routes.fetch<{ removed: boolean; name: string }>(
        `/servers/${encodeURIComponent(name)}`,
        { method: 'DELETE' },
      );
      setStatus(`Disconnected MCP server "${name}".`);
      await load();
    } catch (err) {
      setStatus(`Disconnect failed for "${name}": ${String(err)}`);
    }
  };

  return (
    <div className="panel-stack">
      {status && (
        <div>
          <span className="pill neutral" role="status">{status}</span>
        </div>
      )}

      <SlotHost name="settings.section" props={{}} />

      {capabilities && (
        <section className="card" data-testid="capabilities-summary">
          <div className="card-title">
            <span className="card-title-left">
              <Cpu size={15} />
              Runtime Capabilities &amp; Sandbox Status
            </span>
            <span className="pill neutral">{capabilities.sandbox_backend} sandbox</span>
          </div>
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
        </section>
      )}

      {resources}
      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Plug size={15} />
            MCP Servers
          </span>
          <span className="count-badge">{servers.length}</span>
        </div>

        <form onSubmit={(e) => void handleAddMcp(e)} className="plugin-form-grid">
          <div className="form-row">
            <span className="form-label">Server Name</span>
            <input
              aria-label="MCP server name"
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
              className="select-input"
              value={mcpTransport}
              onChange={(e) => setMcpTransport(e.target.value as 'stdio' | 'http' | 'ws')}
            >
              <option value="stdio">stdio</option>
              <option value="http">Streamable HTTP</option>
              <option value="ws">WebSocket</option>
            </select>
          </div>
          {mcpTransport === 'stdio' ? (
            <>
              <div className="form-row">
                <span className="form-label">Command</span>
                <input
                  aria-label="MCP command"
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
                  className="text-input mono"
                  placeholder={mcpTransport === 'http' ? 'https://.../mcp' : 'wss://.../mcp'}
                  value={mcpUrl}
                  onChange={(e) => setMcpUrl(e.target.value)}
                  required
                />
              </div>
              <div className="form-row">
                <span className="form-label">Bearer Token</span>
                <input
                  aria-label="MCP bearer token"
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
        </form>

        {servers.length === 0 ? (
          <div className="empty-state">
            No external MCP servers connected yet. Built-in first-party tools are active locally.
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
                  <div style={{ display: 'inline-flex', gap: 6 }}>
                    <button
                      type="button"
                      className="btn sm"
                      onClick={() => void handleReloadMcp(s.name)}
                    >
                      <RefreshCw size={12} />
                      Reload
                    </button>
                    <button
                      type="button"
                      className="btn sm danger"
                      onClick={() => void handleDeleteMcp(s.name)}
                    >
                      <Trash2 size={12} />
                      Remove
                    </button>
                  </div>
                </div>
                <div className="mono" style={{ color: 'var(--text-muted)', fontSize: 11.5 }}>
                  timeout: {s.call_timeout_ms}ms
                </div>
              </article>
            ))}
          </div>
        )}
      </section>

      {settings?.(refreshCapabilities)}
    </div>
  );
}
