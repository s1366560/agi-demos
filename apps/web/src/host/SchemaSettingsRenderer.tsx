import React, { useEffect, useState } from 'react';
import { Eye, EyeOff, Save } from 'lucide-react';

interface JsonSchemaProperty {
  type?: string;
  title?: string;
  description?: string;
  enum?: string[];
  minimum?: number;
  maximum?: number;
}

interface UiFieldMeta {
  label?: string;
  help?: string;
  widget?: string;
  placeholder?: string;
}

export interface SchemaSettingsRendererProps {
  pluginId: string;
  pluginName: string;
  description?: string;
  scope?: string;
  schema: Record<string, unknown> | null;
  uiSchema: Record<string, unknown>;
  secretFields: string[];
  value: Record<string, unknown>;
  onSave: (pluginId: string, nextValue: Record<string, unknown>) => Promise<void>;
  extraActions?: React.ReactNode;
}

/**
 * Generic Schema-driven Settings Form rendered by the Host Settings Assembler
 * for any active plugin (`native_module`, `wasm_js`, `mcp`, or `declarative`).
 *
 * Supports string, enum select, password secret fields (`[REDACTED]` aware),
 * boolean toggles, numeric bounds, and JSON fallback.
 */
export function SchemaSettingsRenderer({
  pluginId,
  pluginName,
  description,
  scope,
  schema,
  uiSchema,
  secretFields,
  value,
  onSave,
  extraActions,
}: SchemaSettingsRendererProps): React.JSX.Element {
  const [draft, setDraft] = useState<Record<string, unknown>>({ ...value });
  const [rawJson, setRawJson] = useState<string>(() => JSON.stringify(value ?? {}, null, 2));
  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const [saving, setSaving] = useState(false);
  const [savedMsg, setSavedMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setDraft({ ...value });
    setRawJson(JSON.stringify(value ?? {}, null, 2));
  }, [value]);

  const propsMap =
    schema && typeof schema.properties === 'object' && schema.properties !== null
      ? (schema.properties as Record<string, JsonSchemaProperty>)
      : null;

  const handleSubmit = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    setSaving(true);
    setError(null);
    setSavedMsg(null);
    try {
      const payload = propsMap ? draft : (JSON.parse(rawJson) as Record<string, unknown>);
      await onSave(pluginId, payload);
      setSavedMsg('Saved live');
    } catch (err) {
      setError(String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <form
      className="card"
      data-testid={`schema-settings-${pluginId}`}
      onSubmit={(e) => void handleSubmit(e)}
      style={{ display: 'flex', flexDirection: 'column', gap: 10 }}
    >
      <div className="card-title">
        <span>{pluginName}</span>
        <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
          <span className="pill mono" style={{ fontSize: 11 }}>
            {pluginId}
          </span>
          {scope && (
            <span className="pill" style={{ fontSize: 11 }}>
              scope: {scope}
            </span>
          )}
        </div>
      </div>

      {description && (
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>{description}</div>
      )}

      {propsMap ? (
        <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))', gap: 10 }}>
          {Object.entries(propsMap).map(([key, prop]) => {
            const uiMeta = (uiSchema[key] as UiFieldMeta | undefined) ?? {};
            const label = uiMeta.label ?? prop.title ?? key;
            const isSecret = secretFields.includes(key) || uiMeta.widget === 'password';
            const current = draft[key];

            if (prop.type === 'boolean') {
              return (
                <label
                  key={key}
                  style={{
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 4,
                    fontSize: 12,
                  }}
                >
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 500 }}>
                    <input
                      aria-label={label}
                      type="checkbox"
                      checked={Boolean(current)}
                      onChange={(e) =>
                        setDraft((prev) => ({ ...prev, [key]: e.target.checked }))
                      }
                    />
                    {label}
                  </span>
                  {uiMeta.help && (
                    <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>{uiMeta.help}</span>
                  )}
                </label>
              );
            }

            if (Array.isArray(prop.enum) && prop.enum.length > 0) {
              return (
                <label key={key} style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}>
                  <span style={{ fontWeight: 500 }}>{label}</span>
                  <select
                    aria-label={label}
                    className="select-input"
                    value={String(current ?? prop.enum[0] ?? '')}
                    onChange={(e) => setDraft((prev) => ({ ...prev, [key]: e.target.value }))}
                  >
                    {prop.enum.map((opt) => (
                      <option key={opt} value={opt}>
                        {opt}
                      </option>
                    ))}
                  </select>
                  {uiMeta.help && (
                    <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>{uiMeta.help}</span>
                  )}
                </label>
              );
            }

            if (prop.type === 'integer' || prop.type === 'number') {
              return (
                <label key={key} style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}>
                  <span style={{ fontWeight: 500 }}>{label}</span>
                  <input
                    aria-label={label}
                    type="number"
                    className="text-input"
                    min={prop.minimum}
                    max={prop.maximum}
                    step={prop.type === 'integer' ? 1 : 'any'}
                    value={current === undefined || current === null ? '' : String(current)}
                    onChange={(e) => {
                      const raw = e.target.value;
                      const parsed =
                        prop.type === 'integer' ? parseInt(raw, 10) : parseFloat(raw);
                      setDraft((prev) => ({
                        ...prev,
                        [key]: Number.isNaN(parsed) ? 0 : parsed,
                      }));
                    }}
                  />
                  {uiMeta.help && (
                    <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>{uiMeta.help}</span>
                  )}
                </label>
              );
            }

            return (
              <label key={key} style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}>
                <span style={{ fontWeight: 500 }}>{label}</span>
                <div style={{ display: 'flex', gap: 4 }}>
                  <input
                    aria-label={label}
                    type={isSecret && !revealed[key] ? 'password' : 'text'}
                    className="text-input"
                    style={{ flex: 1 }}
                    placeholder={
                      isSecret ? 'Enter secret (stored encrypted)' : (uiMeta.placeholder ?? '')
                    }
                    value={String(current ?? '')}
                    onChange={(e) => setDraft((prev) => ({ ...prev, [key]: e.target.value }))}
                  />
                  {isSecret && (
                    <button
                      type="button"
                      className="btn ghost sm"
                      aria-label={`Toggle visibility for ${label}`}
                      onClick={() =>
                        setRevealed((prev) => ({ ...prev, [key]: !prev[key] }))
                      }
                    >
                      {revealed[key] ? <EyeOff size={12} /> : <Eye size={12} />}
                    </button>
                  )}
                </div>
                {uiMeta.help && (
                  <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>{uiMeta.help}</span>
                )}
              </label>
            );
          })}
        </div>
      ) : (
        <textarea
          aria-label={`JSON settings for ${pluginId}`}
          className="text-input mono"
          rows={5}
          value={rawJson}
          onChange={(e) => setRawJson(e.target.value)}
        />
      )}

      {error && <div className="pill err">{error}</div>}
      {savedMsg && <div className="pill ok">{savedMsg}</div>}

      <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
        <button type="submit" className="btn primary sm" disabled={saving}>
          <Save size={12} />
          {saving ? 'Saving...' : 'Save Settings'}
        </button>
        {extraActions}
      </div>
    </form>
  );
}
