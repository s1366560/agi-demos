import React, { useLayoutEffect, useRef, useState } from 'react';
import { Eye, EyeOff, RotateCcw, Save } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';

import { useSettingsDraft, type SaveSettings } from '@/host/useSettingsDraft';
import type { PluginSettingsTarget } from '@/host/PluginUiSdk';
import type { ConfigSnapshot } from '@/services/hostApiClient';
import { useI18n } from '@/i18n/localeRuntime';

interface JsonSchemaProperty {
  type?: string;
  title?: string;
  description?: string;
  enum?: string[];
  minimum?: number;
  maximum?: number;
  default?: unknown;
  'x-secret-scope'?: string[];
}

interface UiFieldMeta {
  label?: string;
  help?: string;
  widget?: string;
  placeholder?: string;
  confirm_value?: string;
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
  onReload?: () => Promise<ConfigSnapshot>;
  extraActions?: React.ReactNode;
  patchRevision?: number;
  registerCloseGuard?: (guard: () => boolean | string) => () => void;
  readOnly?: boolean;
  focusTarget?: PluginSettingsTarget;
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
  onSave, onReload,
  extraActions,
  registerCloseGuard, patchRevision, readOnly, focusTarget,
}: SchemaSettingsRendererProps): React.JSX.Element {
  const { t } = useI18n();
  const form = useRef<HTMLFormElement>(null);
  useLayoutEffect(() => {
    const focusField = focusTarget?.params?.field;
    if (!focusField) return;
    const controls = form.current?.querySelectorAll<HTMLElement>('[data-setting]');
    Array.from(controls ?? []).find(el => el.dataset.setting === focusField)?.focus();
  }, [focusTarget]);
  const [revealed, setRevealed] = useState<Record<string, boolean>>({});
  const [pendingConfirm, setPendingConfirm] = useState<string | null>(null);
  const propsMap =
    schema && typeof schema.properties === 'object' && schema.properties !== null
      ? (schema.properties as Record<string, JsonSchemaProperty>)
      : null;

  const { baseValue, draft, setDraft, rawJson, setRawJson, dirty, saving, verify, error, notice, submit, reconcile } =
    useSettingsDraft(pluginId, value, revision, !propsMap, onSave, patchRevision, onReload);
  // A denied save unmounts this editor. Remove its guard in that same commit
  // so the replacement alert is never blocked by a discarded secret draft.
  useLayoutEffect(() => registerCloseGuard?.(() => (saving ? false : dirty ? t('settings.leave') : true)),
    [registerCloseGuard, saving, dirty, t]);

  // Remember only the non-secret context in which a replacement was entered.
  // A conflict merge may change that context even without an input event.
  const typedScopes = useRef(new Map<string, string>());
  const secretScope = (key: string, config: Record<string, unknown>) => {
    const fields = propsMap?.[key]?.['x-secret-scope'];
    return Array.isArray(fields) ? JSON.stringify(fields.map(field => config[field])) : undefined;
  };
  const moved = Object.keys(propsMap ?? {}).find(key => {
    if (!draft[key]) return false;
    const destination = secretScope(key, draft);
    if (!destination) return false;
    return destination !== (draft[key] === '[REDACTED]' ? secretScope(key, baseValue) : typedScopes.current.get(key));
  });
  const movedLabel = moved && ((uiSchema[moved] as UiFieldMeta | undefined)?.label ?? propsMap?.[moved]?.title ?? moved);

  const handleSubmit = (e: React.FormEvent): void => {
    e.preventDefault();
    if (readOnly || saving || verify || moved) return;
    for (const key of Object.keys(propsMap ?? {})) {
      const meta = uiSchema[key] as UiFieldMeta | undefined;
      if (meta?.confirm_value && draft[key] === meta.confirm_value && draft[key] !== baseValue[key]) {
        setPendingConfirm(t('settings.confirmField', { field: meta.label ?? key, value: meta.confirm_value }));
        return;
      }
    }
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
    <form ref={form}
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

      <fieldset disabled={saving || readOnly} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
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
                        aria-label={label} data-setting={key}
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
                      aria-label={label} data-setting={key}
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
                      aria-label={label} data-setting={key}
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
                      aria-label={label} data-setting={key}
                      type={isSecret && !revealed[key] ? 'password' : 'text'}
                      autoComplete={isSecret ? 'new-password' : 'off'}
                      spellCheck={false}
                      className="text-input"
                      style={{ flex: 1 }}
                      placeholder={
                        isSecret ? 'Enter secret (stored encrypted)' : (uiMeta.placeholder ?? '')
                      }
                      value={String(current ?? '')}
                      onChange={e => {
                        const next = e.currentTarget.value;
                        const destination = secretScope(key, draft);
                        if (destination) typedScopes.current.set(key, destination);
                        setDraft(prev => ({ ...prev, [key]: next }));
                      }}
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
      {movedLabel && !verify && <div role="alert" className="pill warn" style={{ whiteSpace: 'normal' }}>
        {t('settings.secretScope', { field: movedLabel })}
      </div>}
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
        <button type="submit" className="btn primary sm" disabled={readOnly || !dirty || saving || verify || !!moved}>
          <Save size={12} />
          {saving ? t('common.saving') : t('settings.saveButton')}
        </button>
        {extraActions}
      </div>
      <ConfirmDialog
        open={pendingConfirm !== null}
        tone="danger"
        title={t('settings.confirmFieldTitle')}
        description={pendingConfirm ?? undefined}
        confirmLabel={t('common.confirm')}
        cancelLabel={t('common.cancel')}
        onCancel={() => setPendingConfirm(null)}
        onConfirm={() => {
          setPendingConfirm(null);
          setRevealed({});
          void submit();
        }}
      />
    </form>
  );
}
