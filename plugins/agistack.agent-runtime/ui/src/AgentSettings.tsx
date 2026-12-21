import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useI18n, type PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { PermissionPresetDto } from '@agistack/plugin-contracts/generated/PermissionPresetDto';
import { createAgentRuntimeClient } from './agentRuntimeClient';
import { beginPermissionRead, getSessionStoreResetEpoch, permissionTiers as tiers } from './sessionStore';

type Scope = 'runtime' | 'default';

export function AgentSettings({
  sdk, section, canManageConfig, onSave, onRefreshAssembly, onReloadConfig, registerCloseGuard,
}: PluginSettingsViewProps) {
  const { t } = useI18n();
  const client = useMemo(() => createAgentRuntimeClient(sdk), [sdk]);
  const [current, setCurrent] = useState<PermissionPresetDto | null>(null);
  const [draft, setDraft] = useState<Partial<Record<Scope, string>>>({});
  const [confirm, setConfirm] = useState<Scope>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const mounted = useRef(false);
  const locked = useRef(false);
  const request = useRef(0);
  const saved = String(section.value.preset ?? '');
  const dirty = Boolean(draft.runtime || draft.default);

  // Refresh only the baselines. An uncertain write may already have applied,
  // and edits to the other scope must survive the verification read.
  useEffect(() => {
    setDraft(previous => {
      const runtime = current?.can_change === false || previous.runtime === current?.preset
        ? undefined : previous.runtime;
      const persisted = current?.can_change === false || !canManageConfig || previous.default === saved
        ? undefined : previous.default;
      return runtime === previous.runtime && persisted === previous.default
        ? previous : { runtime, default: persisted };
    });
  }, [canManageConfig, current, saved]);

  useEffect(() => {
    const register = registerCloseGuard as ((guard: () => boolean | string) => () => void) | undefined;
    return register?.(() => (locked.current ? false : dirty ? t('permissions.discard') : true));
  }, [registerCloseGuard, dirty, t]);

  const read = useCallback(async () => {
    const sequence = ++request.current;
    const update = beginPermissionRead();
    const epoch = getSessionStoreResetEpoch();
    const result = await client.getPermissionPreset().catch(() => null);
    if (!mounted.current || sequence !== request.current || epoch !== getSessionStoreResetEpoch()) return;
    const value = result && tiers.includes(result.preset) ? result : null;
    update(value?.preset ?? null);
    setCurrent(value);
    if (!value) setError('permissions.readFailed');
  }, [client]);

  useEffect(() => {
    mounted.current = true;
    void read();
    return () => { mounted.current = false; };
  }, [read]);

  const reload = async () => {
    setBusy(true);
    setConfirm(undefined);
    setError(undefined);
    try {
      if (onReloadConfig) await onReloadConfig();
      else await onRefreshAssembly();
      await read();
    } catch {
      setError('permissions.readFailed');
    } finally { setBusy(false); }
  };

  const editable = (scope: Scope) => current?.can_change === true &&
    (scope === 'runtime' || canManageConfig === true) && !error && !busy;

  const apply = async (scope: Scope) => {
    const preset = draft[scope];
    if (!editable(scope) || locked.current || !preset || !tiers.includes(preset)) return;
    if (preset === 'full_access' && confirm !== scope) {
      setConfirm(scope);
      return;
    }
    setConfirm(undefined);
    locked.current = true;
    setBusy(true);
    try {
      if (scope === 'runtime') {
        await client.setPermissionPreset({ preset });
      } else {
        await onSave(section.plugin_id, { ...section.value, preset });
      }
      setDraft(prev => ({ ...prev, [scope]: undefined }));
    } catch {
      // Never retry writes after a lost acknowledgement or a revision conflict.
      setError('permissions.saveFailed');
    } finally {
      if (mounted.current) await read();
      locked.current = false;
      setBusy(false);
    }
  };

  return (
    <section className="settings-group">
      <h3 className="settings-group-title">{t('permissions.global')}</h3>
      <div className="settings-card">
        {(['runtime', 'default'] as const).map(scope => {
          const title = t('permissions.' + scope);
          const baseline = scope === 'runtime' ? current?.preset ?? '' : saved;
          const selected = draft[scope] ?? baseline;
          return (
            <div key={scope} className="settings-row vertical">
              <div className="settings-row-info">
                <span className="settings-row-label">{title}</span>
                <span className="settings-row-desc">{t('permissions.' + scope + 'Help')}</span>
                {selected !== baseline && <span className="settings-row-desc">
                  {t('permissions.baseline', { value: tiers.includes(baseline)
                    ? t('composer.perm.' + baseline) : t('permissions.unknown') })}
                </span>}
              </div>
              <div className="permission-controls">
                <select className="select-input" aria-label={title}
                  disabled={!editable(scope)} value={selected}
                  onChange={event => {
                    const value = event.currentTarget.value;
                    setConfirm(undefined);
                    setDraft(prev => ({ ...prev, [scope]: value === baseline ? undefined : value }));
                  }}>
                  {!tiers.includes(selected) && <option value={selected} disabled>{t('permissions.unknown')}</option>}
                  {tiers.map(tier => <option key={tier} value={tier}>{t('composer.perm.' + tier)}</option>)}
                </select>
                <button type="button" className="btn sm"
                  disabled={!editable(scope) || selected === baseline || !!confirm}
                  onClick={() => void apply(scope)}>
                  {t(scope === 'runtime' ? 'permissions.apply' : 'permissions.save')}
                </button>
              </div>
              {confirm === scope && <div role="alert" className="permission-warning"
                onKeyDown={event => {
                  if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); setConfirm(undefined); }
                }}>
                <strong>{t('composer.perm.riskTitle')}</strong>
                <p>{t('composer.perm.riskBody')}</p>
                <div className="permission-controls">
                  <button autoFocus type="button" className="btn ghost"
                    onClick={() => setConfirm(undefined)}>{t('common.cancel')}</button>
                  <button type="button" className="btn danger" disabled={!editable(scope)}
                    onClick={() => void apply(scope)}>{t('composer.perm.riskConfirm')}</button>
                </div>
              </div>}
            </div>
          );
        })}
        {current && !current.can_change && <p className="settings-row">{t('permissions.readOnly')}</p>}
        {error && <div role="alert" className="settings-row">
          <span>{t(error)}</span>
          <button type="button" className="btn sm" disabled={busy} onClick={() => void reload()}>
            {t('permissions.reload')}
          </button>
        </div>}
      </div>
    </section>
  );
}
