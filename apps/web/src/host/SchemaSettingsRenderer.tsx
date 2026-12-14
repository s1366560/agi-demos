import React, { useState } from 'react';
import { Eye, EyeOff, RotateCcw, Save } from 'lucide-react';

import { useSettingsDraft, type SaveSettings } from '@/host/useSettingsDraft';
import { useI18n } from '@/i18n/localeRuntime';

interface JsonSchemaProperty {
  type?: string;
  title?: string;
  description?: string;
  enum?: string[];
  minimum?: number;
  maximum?: number;
  default?: unknown;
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
  revision?: number;
  onSave: SaveSettings;
  extraActions?: React.ReactNode;
  renderDraftActions?: (draft: Record<string, unknown>, setField: (name: string, value: unknown) => void) => React.ReactNode;
}

/**
 * Generic Schema-driven Settings Form rendered by the Host Settings Assembler
 * for any active plugin (`native_module`, `wasm_js`, `mcp`, or `declarative`).
 *
 * Supports string, enum select, password secret fields (`[REDACTED]` aware),
 * macOS-style boolean toggle switches, numeric bounds, per-field Overridden
 * badges with Reset to schema default, and JSON fallback.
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
  revision,
  onSave,
  extraActions,
  renderDraftActions,
}: SchemaSettingsRendererProps): React.JSX.Element {
  const { t } = useI18n();
  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const propsMap =
    schema && typeof schema.properties === 'object' && schema.properties !== null
      ? (schema.properties as Record<string, JsonSchemaProperty>)
      : null;

  const { draft, setDraft, rawJson, setRawJson, saving, verify, error, notice, submit, reconcile } =
    useSettingsDraft(pluginId, value, revision, !propsMap, onSave);

  const handleSubmit = (e: React.FormEvent): void => {
    e.preventDefault();
    setRevealed({});
    void submit();
  };

  const renderFieldHeader = (
    key: string,
    label: string,
    prop: JsonSchemaProperty,
    current: unknown,
  ): React.JSX.Element => {
    const hasDefault = prop.default !== undefined;
    const isOverridden =
      hasDefault && current !== undefined && JSON.stringify(current) !== JSON.stringify(prop.default);

    return (
      <span className="schema-field-head">
        <span style={{ fontWeight: 500 }}>{label}</span>
        {isOverridden && (
          <span className="schema-override-group">
            <span className="pill warn">{t('common.overridden')}</span>
            <button
              type="button"
              className="btn ghost icon-only"
              title={`${t('common.reset')} ${label}`}
              aria-label={`${t('common.reset')} ${label}`}
              onClick={() => setDraft((prev) => ({ ...prev, [key]: prop.default }))}
            >
              <RotateCcw size={11} />
            </button>
          </span>
        )}
      </span>
    );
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

      <fieldset disabled={saving} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
        {propsMap ? (
          <div
            style={{
              display: 'grid',
              gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))',
              gap: 12,
            }}
          >
            {Object.entries(propsMap).map(([key, prop]) => {
              const uiMeta = (uiSchema[key] as UiFieldMeta | undefined) ?? {};
              const label = uiMeta.label ?? prop.title ?? key;
              const isSecret = secretFields.includes(key) || uiMeta.widget === 'password';
              const current = draft[key];

              if (prop.type === 'boolean') {
                const checked = Boolean(current);
                return (
                  <div key={key} className="schema-bool-row">
                    <div className="schema-bool-meta">
                      {renderFieldHeader(key, label, prop, current)}
                      {uiMeta.help && (
                        <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                          {uiMeta.help}
                        </span>
                      )}
                    </div>
                    <label className="toggle-switch toggle-switch-labeled">
                      <input
                        aria-label={label}
                        type="checkbox"
                        checked={checked}
                        onChange={(e) =>
                          setDraft((prev) => ({ ...prev, [key]: e.target.checked }))
                        }
                      />
                      <span className="toggle-track" aria-hidden="true">
                        <span className="toggle-thumb" />
                      </span>
                    </label>
                  </div>
                );
              }

              if (Array.isArray(prop.enum) && prop.enum.length > 0) {
                return (
                  <label
                    key={key}
                    style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}
                  >
                    {renderFieldHeader(key, label, prop, current)}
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
                  <label
                    key={key}
                    style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}
                  >
                    {renderFieldHeader(key, label, prop, current)}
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
                <label
                  key={key}
                  style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}
                >
                  {renderFieldHeader(key, label, prop, current)}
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

      </fieldset>
      {error && <div role="alert" className="pill err" style={{ whiteSpace: 'normal' }}>{error}</div>}
      {notice && <div role="status" className="pill neutral" style={{ whiteSpace: 'normal' }}>{notice}</div>}
      {verify && (
        <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
          <button type="button" className="btn sm" disabled={saving} onClick={() => void reconcile(true)}>
            {t('settings.merge')}
          </button>
          <button type="button" className="btn ghost sm" disabled={saving} onClick={() => void reconcile(false)}>
            {t('settings.discard')}
          </button>
        </div>
      )}

      <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap' }}>
        <button type="submit" className="btn primary sm" disabled={saving || verify}>
          <Save size={12} />
          {saving ? t('common.saving') : t('settings.saveButton')}
        </button>
        {extraActions}
        {renderDraftActions?.(draft, (name, next) => setDraft((prev) => ({ ...prev, [name]: next })))}
      </div>
    </form>
  );
}
