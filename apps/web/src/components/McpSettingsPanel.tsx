import React, { useCallback, useEffect, useState } from 'react';
import {
  BookOpen,
  Cpu,
  FileCode2,
  Plug,
  Plus,
  RefreshCw,
  Save,
  Sliders,
  Trash2,
  Zap,
} from 'lucide-react';

import { apiClient } from '@/services/apiClient';
import { SlotHost } from '@/slots/SlotRegistry';

import type { CapabilitiesStatusDto } from '@/generated/CapabilitiesStatusDto';
import type { McpServerSummaryDto } from '@/generated/McpServerSummaryDto';
import type { ProjectRuleDto } from '@/generated/ProjectRuleDto';
import type { SettingsNamespaceDto } from '@/generated/SettingsNamespaceDto';
import type { SkillSummaryDto } from '@/generated/SkillSummaryDto';
import type { TestLlmResponse } from '@/generated/TestLlmResponse';

interface JsonSchemaProperty {
  type?: string;
  enum?: string[];
  minimum?: number;
  maximum?: number;
}

export function McpSettingsPanel(): React.JSX.Element {
  const [servers, setServers] = useState<McpServerSummaryDto[]>([]);
  const [namespaces, setNamespaces] = useState<SettingsNamespaceDto[]>([]);
  const [skills, setSkills] = useState<SkillSummaryDto[]>([]);
  const [rules, setRules] = useState<ProjectRuleDto[]>([]);
  const [capabilities, setCapabilities] = useState<CapabilitiesStatusDto | null>(null);
  const [drafts, setDrafts] = useState<Record<string, Record<string, unknown>>>({});
  const [status, setStatus] = useState<string | null>(null);
  const [rescanBusy, setRescanBusy] = useState(false);
  const [llmTesting, setLlmTesting] = useState(false);
  const [llmProbe, setLlmProbe] = useState<TestLlmResponse | null>(null);

  const [mcpName, setMcpName] = useState('');
  const [mcpTransport, setMcpTransport] = useState<'stdio' | 'http' | 'ws'>('stdio');
  const [mcpCommand, setMcpCommand] = useState('');
  const [mcpArgs, setMcpArgs] = useState('');
  const [mcpUrl, setMcpUrl] = useState('');
  const [mcpToken, setMcpToken] = useState('');
  const [mcpBusy, setMcpBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      const [srv, cfg, sk, rl, cap] = await Promise.all([
        apiClient.listMcpServers(),
        apiClient.listSettings(),
        apiClient.listSkills().catch(() => [] as SkillSummaryDto[]),
        apiClient.listProjectRules().catch(() => [] as ProjectRuleDto[]),
        apiClient.getCapabilities().catch(() => null),
      ]);
      setServers(srv);
      setNamespaces(cfg);
      setSkills(sk);
      setRules(rl);
      setCapabilities(cap);
      const initialDrafts: Record<string, Record<string, unknown>> = {};
      for (const ns of cfg) {
        initialDrafts[ns.namespace] = { ...ns.current_value };
      }
      setDrafts(initialDrafts);
    } catch (err) {
      setStatus(`Failed to load settings: ${String(err)}`);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const updateField = (namespace: string, key: string, value: unknown): void => {
    setDrafts((prev) => ({
      ...prev,
      [namespace]: {
        ...(prev[namespace] ?? {}),
        [key]: value,
      },
    }));
  };

  const handleSave = async (namespace: string): Promise<void> => {
    try {
      const updated = await apiClient.updateSettings(namespace, drafts[namespace] ?? {});
      setDrafts((prev) => ({ ...prev, [namespace]: updated }));
      setStatus(`Updated "${namespace}" live without restart.`);
      apiClient.getCapabilities().then(setCapabilities).catch(() => null);
    } catch (err) {
      setStatus(`Update failed: ${String(err)}`);
    }
  };

  const handleRescanWorkspace = async (): Promise<void> => {
    setRescanBusy(true);
    try {
      const res = await apiClient.reloadWorkspaceExtensions();
      setStatus(
        `Workspace rescanned: ${res.skills_count} skills, ${res.workflows_count} workflows, ${res.rules_count} project rules.`,
      );
      await load();
    } catch (err) {
      setStatus(`Workspace rescan failed: ${String(err)}`);
    } finally {
      setRescanBusy(false);
    }
  };

  const handleTestLlm = async (): Promise<void> => {
    const llm = drafts.llm ?? {};
    setLlmTesting(true);
    try {
      const res = await apiClient.testLlmConnection({
        provider: String(llm.provider ?? 'local'),
        base_url: llm.base_url ? String(llm.base_url) : null,
        model: llm.model ? String(llm.model) : null,
        api_key: llm.api_key ? String(llm.api_key) : null,
      });
      setLlmProbe(res);
      setStatus(
        res.ok
          ? `LLM connection OK (${res.latency_ms}ms): ${res.message}`
          : `LLM probe failed: ${res.message}`,
      );
    } catch (err) {
      setStatus(`LLM probe error: ${String(err)}`);
    } finally {
      setLlmTesting(false);
    }
  };

  const handleToggleSkill = async (name: string, enabled: boolean): Promise<void> => {
    try {
      const updated = await apiClient.toggleSkill(name, { enabled });
      setSkills((prev) => prev.map((s) => (s.name === name ? updated : s)));
      setStatus(`Skill "${name}" ${updated.enabled ? 'enabled' : 'disabled'}.`);
    } catch (err) {
      setStatus(`Skill toggle failed: ${String(err)}`);
    }
  };

  const handleAddMcp = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!mcpName.trim()) return;
    setMcpBusy(true);
    try {
      const added = await apiClient.addMcpServer({
        name: mcpName.trim(),
        transport: mcpTransport,
        command: mcpTransport === 'stdio' ? mcpCommand.trim() : null,
        args:
          mcpTransport === 'stdio' && mcpArgs.trim()
            ? mcpArgs.trim().split(/\s+/)
            : [],
        url: mcpTransport !== 'stdio' ? mcpUrl.trim() : null,
        bearer_token: mcpToken.trim() ? mcpToken.trim() : null,
        call_timeout_ms: 30000,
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
      const res = await apiClient.reloadMcpServer(name);
      setStatus(`Reloaded "${res.name}" (${res.tool_count} tools).`);
      await load();
    } catch (err) {
      setStatus(`Reload failed for "${name}": ${String(err)}`);
    }
  };

  const handleDeleteMcp = async (name: string): Promise<void> => {
    try {
      await apiClient.deleteMcpServer(name);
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
          <span className="pill ok">{status}</span>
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

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <FileCode2 size={15} />
            Project Rules (AGENTS.md / .agistack/rules)
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill">{rules.length} active</span>
            <button
              type="button"
              className="btn sm"
              disabled={rescanBusy}
              onClick={() => void handleRescanWorkspace()}
              title="Hot-reload SKILL.md, workflows, and AGENTS.md project rules without restart"
            >
              <RefreshCw size={12} />
              {rescanBusy ? 'Scanning...' : 'Rescan Workspace'}
            </button>
          </div>
        </div>
        {rules.length === 0 ? (
          <div className="empty-state">
            No workspace rule files detected. Add `AGENTS.md` or `.agistack/rules/*.md` for
            automatic KV-cached system guidance.
          </div>
        ) : (
          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
            {rules.map((r) => (
              <span key={r.path} className="pill ok" title={r.path}>
                {r.name} ({r.byte_len} B)
              </span>
            ))}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <BookOpen size={15} />
            Progressive Skills (SKILL.md)
          </span>
          <span className="count-badge">{skills.length}</span>
        </div>
        {skills.length === 0 ? (
          <div className="empty-state">
            Place skill folders under `.agents/skills/&lt;name&gt;/SKILL.md` or
            `~/.agistack/skills/&lt;name&gt;/SKILL.md` to expose progressive on-demand instructions.
          </div>
        ) : (
          <div className="panel-grid-2">
            {skills.map((sk) => (
              <article key={sk.name} className="sub-card">
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                    <strong>{sk.name}</strong>
                    <span className={sk.source_scope === 'user' ? 'pill neutral' : 'pill violet'}>
                      {sk.source_scope}
                    </span>
                  </div>
                  <label className="toggle-switch">
                    <span>{sk.enabled ? 'Enabled' : 'Disabled'}</span>
                    <input
                      type="checkbox"
                      aria-label={`Enable skill ${sk.name}`}
                      checked={sk.enabled}
                      onChange={(e) => void handleToggleSkill(sk.name, e.target.checked)}
                    />
                  </label>
                </div>
                <div className="card-subtitle">{sk.description}</div>
                <div
                  className="mono"
                  style={{
                    fontSize: 11,
                    color: 'var(--text-muted)',
                    display: 'flex',
                    justifyContent: 'space-between',
                    paddingTop: 6,
                    borderTop: '1px solid var(--border-hairline)',
                  }}
                >
                  <span>{sk.resources.length} resources</span>
                  <span>SKILL.md</span>
                </div>
              </article>
            ))}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Plug size={15} />
            MCP Servers
          </span>
          <span className="count-badge">{servers.length}</span>
        </div>

        <form onSubmit={(e) => void handleAddMcp(e)} className="mcp-form-grid">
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

      <div className="panel-grid-2">
        {namespaces.map((ns) => {
          const props =
            (ns.json_schema.properties as Record<string, JsonSchemaProperty> | undefined) ?? {};
          const values = drafts[ns.namespace] ?? ns.current_value;

          return (
            <section key={ns.namespace} className="card">
              <div className="card-title">
                <span className="card-title-left">
                  <Sliders size={15} />
                  {ns.title}
                </span>
                <span className="pill neutral mono">{ns.namespace}</span>
              </div>
              <div className="card-subtitle">{ns.description}</div>

              {Object.entries(props).map(([key, schema]) => {
                const rawVal = values[key];
                const isSecret =
                  key.toLowerCase().includes('key') || key.toLowerCase().includes('secret');

                return (
                  <div key={key} className="form-row">
                    <label className="form-label" htmlFor={`${ns.namespace}-${key}`}>
                      {key}
                    </label>
                    {schema.enum ? (
                      <select
                        id={`${ns.namespace}-${key}`}
                        className="select-input"
                        value={String(rawVal ?? '')}
                        onChange={(e) => updateField(ns.namespace, key, e.target.value)}
                      >
                        {schema.enum.map((opt) => (
                          <option key={opt} value={opt}>
                            {opt}
                          </option>
                        ))}
                      </select>
                    ) : schema.type === 'boolean' ? (
                      <label className="toggle-switch">
                        <input
                          id={`${ns.namespace}-${key}`}
                          type="checkbox"
                          checked={Boolean(rawVal)}
                          onChange={(e) => updateField(ns.namespace, key, e.target.checked)}
                        />
                        <span>{Boolean(rawVal) ? 'Enabled' : 'Disabled'}</span>
                      </label>
                    ) : schema.type === 'integer' || schema.type === 'number' ? (
                      <input
                        id={`${ns.namespace}-${key}`}
                        className="text-input mono"
                        type="number"
                        value={Number(rawVal ?? 0)}
                        onChange={(e) => updateField(ns.namespace, key, Number(e.target.value))}
                      />
                    ) : (
                      <input
                        id={`${ns.namespace}-${key}`}
                        className="text-input"
                        type={isSecret ? 'password' : 'text'}
                        value={String(rawVal ?? '')}
                        onChange={(e) => updateField(ns.namespace, key, e.target.value)}
                      />
                    )}
                  </div>
                );
              })}

              <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', paddingTop: 4 }}>
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => void handleSave(ns.namespace)}
                >
                  <Save size={14} />
                  Apply Live
                </button>
                {ns.namespace === 'llm' && (
                  <button
                    type="button"
                    className="btn"
                    disabled={llmTesting}
                    onClick={() => void handleTestLlm()}
                  >
                    <Zap size={14} />
                    {llmTesting ? 'Probing...' : 'Test Connection'}
                  </button>
                )}
              </div>

              {ns.namespace === 'llm' && llmProbe && (
                <div className="llm-probe-box" data-testid="llm-probe-result">
                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                    <span className={llmProbe.ok ? 'pill ok' : 'pill err'}>
                      {llmProbe.ok ? `OK · ${llmProbe.latency_ms}ms` : 'FAILED'}
                    </span>
                    <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                      {llmProbe.message}
                    </span>
                  </div>
                  {llmProbe.available_models.length > 0 && (
                    <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                      {llmProbe.available_models.slice(0, 12).map((m) => (
                        <button
                          key={m}
                          type="button"
                          className="btn sm"
                          onClick={() => updateField('llm', 'model', m)}
                          title={`Select model ${m}`}
                        >
                          {m}
                        </button>
                      ))}
                    </div>
                  )}
                </div>
              )}
            </section>
          );
        })}
      </div>
    </div>
  );
}
