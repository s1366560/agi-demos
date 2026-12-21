import React, { useState } from 'react';
import { useI18n } from '@/i18n/localeRuntime';
import { Play } from 'lucide-react';

import type { PluginUiSdk } from '@/host/PluginUiSdk';

interface DeclarativeField {
  name: string;
  label?: string;
  type?: 'text' | 'textarea' | 'number' | 'checkbox';
  placeholder?: string;
  defaultValue?: unknown;
}

interface DeclarativeAction {
  label?: string;
  method?: string;
  path?: string;
  fields?: DeclarativeField[];
}

interface DeclarativeSpec {
  title?: string;
  subtitle?: string;
  action?: DeclarativeAction;
}

export interface DeclarativeViewRendererProps {
  pluginId: string;
  title: string;
  description?: string;
  spec: Record<string, unknown> | null;
  sdk: PluginUiSdk;
}

/**
 * Renders zero-code Schema v2 `declarative` plugin views (e.g., Text Metrics
 * Analyzer) by translating declarative field specs into typed forms wired to
 * `sdk.routes.fetch(...)`.
 */
export function DeclarativeViewRenderer({
  pluginId,
  title,
  description,
  spec,
  sdk,
}: DeclarativeViewRendererProps): React.JSX.Element {
  const { t } = useI18n();
  const parsed = (spec ?? {}) as DeclarativeSpec;
  const action = parsed.action;
  const fields = action?.fields ?? [];

  const [values, setValues] = useState<Record<string, unknown>>(() => {
    const init: Record<string, unknown> = {};
    for (const f of fields) {
      init[f.name] = f.defaultValue ?? (f.type === 'checkbox' ? false : '');
    }
    return init;
  });
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<unknown>(null);
  const [error, setError] = useState<string | null>(null);

  const handleRun = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!action?.path || busy) return;
    setBusy(true);
    setError(null);
    setResult(null);
    const method = (action.method ?? 'POST').toUpperCase();
    try {
      const res = await sdk.routes.fetch(action.path, {
        method,
        body: method === 'GET' ? undefined : JSON.stringify(values),
      });
      setResult(res);
    } catch {
      setError(t(method === 'GET' ? 'notice.failed' : 'notice.checkChange'));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="card"
      data-testid={`declarative-view-${pluginId}`}
      style={{ display: 'flex', flexDirection: 'column', gap: 12 }}
    >
      <div className="card-title">
        <span>{parsed.title ?? title}</span>
        <div style={{ display: 'flex', gap: 6 }}>
          <span className="pill">declarative</span>
          <span className="pill mono">{pluginId}</span>
        </div>
      </div>

      {(parsed.subtitle || description) && (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          {parsed.subtitle ?? description}
        </div>
      )}

      {action && (
        <form
          onSubmit={(e) => void handleRun(e)}
          style={{ display: 'flex', flexDirection: 'column', gap: 10 }}
        >
          {fields.map((field) => {
            const label = field.label ?? field.name;
            if (field.type === 'textarea') {
              return (
                <label
                  key={field.name}
                  style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}
                >
                  <span style={{ fontWeight: 500 }}>{label}</span>
                  <textarea
                    aria-label={label}
                    className="text-input mono"
                    rows={5}
                    placeholder={field.placeholder ?? ''}
                    value={String(values[field.name] ?? '')}
                    onChange={(e) =>
                      setValues((prev) => ({ ...prev, [field.name]: e.target.value }))
                    }
                  />
                </label>
              );
            }
            if (field.type === 'checkbox') {
              return (
                <label
                  key={field.name}
                  style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontSize: 12 }}
                >
                  <input
                    aria-label={label}
                    type="checkbox"
                    checked={Boolean(values[field.name])}
                    onChange={(e) =>
                      setValues((prev) => ({ ...prev, [field.name]: e.target.checked }))
                    }
                  />
                  {label}
                </label>
              );
            }
            return (
              <label
                key={field.name}
                style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}
              >
                <span style={{ fontWeight: 500 }}>{label}</span>
                <input
                  aria-label={label}
                  type={field.type === 'number' ? 'number' : 'text'}
                  className="text-input"
                  placeholder={field.placeholder ?? ''}
                  value={String(values[field.name] ?? '')}
                  onChange={(e) =>
                    setValues((prev) => ({
                      ...prev,
                      [field.name]:
                        field.type === 'number' ? Number(e.target.value) : e.target.value,
                    }))
                  }
                />
              </label>
            );
          })}

          <div>
            <button type="submit" className="btn primary sm" disabled={busy}>
              <Play size={12} />
              {busy ? 'Running...' : (action.label ?? 'Run')}
            </button>
          </div>
        </form>
      )}

      {error && <div className="pill err" role="alert">{error}</div>}
      {result !== null && (
        <pre
          data-testid={`declarative-result-${pluginId}`}
          className="mono"
          style={{
            margin: 0,
            padding: 12,
            borderRadius: 8,
            background: 'var(--bg-elevated)',
            fontSize: 12,
            overflowX: 'auto',
          }}
        >
          {JSON.stringify(result, null, 2)}
        </pre>
      )}
    </div>
  );
}
