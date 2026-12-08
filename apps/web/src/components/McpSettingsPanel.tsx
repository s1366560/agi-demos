import React, { useCallback, useEffect, useState } from 'react';
import { Plug, Save, Sliders } from 'lucide-react';

import { apiClient } from '@/services/apiClient';

import type { McpServerSummaryDto } from '@/generated/McpServerSummaryDto';
import type { SettingsNamespaceDto } from '@/generated/SettingsNamespaceDto';

interface JsonSchemaProperty {
  type?: string;
  enum?: string[];
  minimum?: number;
  maximum?: number;
}

export function McpSettingsPanel(): React.JSX.Element {
  const [servers, setServers] = useState<McpServerSummaryDto[]>([]);
  const [namespaces, setNamespaces] = useState<SettingsNamespaceDto[]>([]);
  const [drafts, setDrafts] = useState<Record<string, Record<string, unknown>>>({});
  const [status, setStatus] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [srv, cfg] = await Promise.all([
        apiClient.listMcpServers(),
        apiClient.listSettings(),
      ]);
      setServers(srv);
      setNamespaces(cfg);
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
    } catch (err) {
      setStatus(`Update failed: ${String(err)}`);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      {status && <div className="pill ok">{status}</div>}

      <div className="card">
        <div className="card-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <Plug size={15} />
            MCP Servers
          </span>
          <span className="pill">{servers.length}</span>
        </div>
        {servers.length === 0 ? (
          <div style={{ color: 'var(--text-muted)' }}>
            No external MCP servers configured. Built-in first-party tools are active locally.
          </div>
        ) : (
          <div className="panel-grid">
            {servers.map((s) => (
              <div key={s.name} style={{ padding: 10, borderRadius: 8, background: 'var(--bg-elevated)' }}>
                <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                  <strong>{s.name}</strong>
                  <span className={s.enabled ? 'pill ok' : 'pill'}>
                    {s.enabled ? 'enabled' : 'disabled'}
                  </span>
                </div>
                <div className="mono" style={{ color: 'var(--text-muted)', fontSize: 12 }}>
                  timeout: {s.call_timeout_ms}ms
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="panel-grid">
        {namespaces.map((ns) => {
          const props =
            (ns.json_schema.properties as Record<string, JsonSchemaProperty> | undefined) ?? {};
          const values = drafts[ns.namespace] ?? ns.current_value;

          return (
            <div key={ns.namespace} className="card">
              <div className="card-title">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  <Sliders size={15} />
                  {ns.title}
                </span>
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  {ns.namespace}
                </span>
              </div>
              <div style={{ color: 'var(--text-secondary)', fontSize: 12 }}>{ns.description}</div>

              {Object.entries(props).map(([key, schema]) => {
                const rawVal = values[key];
                const isSecret = key.toLowerCase().includes('key') || key.toLowerCase().includes('secret');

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
                      <label style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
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

              <div>
                <button
                  type="button"
                  className="btn primary"
                  onClick={() => void handleSave(ns.namespace)}
                >
                  <Save size={14} />
                  Apply Live
                </button>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
