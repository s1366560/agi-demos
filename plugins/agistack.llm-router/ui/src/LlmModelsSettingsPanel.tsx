import { useCallback, useEffect, useRef, useState } from 'react';
import { ChevronRight, Plus } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { CanonicalModelsTab } from './llm/CanonicalModelsTab';
import { ModelSettingsHeader, type PanelTab } from './llm/ModelSettingsHeader';
import { ProviderLogo } from './llm/ProviderLogo';
import { denied } from './llm/access';
import { isEdited, ProviderEditor, providerDraft, type Draft } from './llm/ProviderEditor';
import { RealtimeModelCard } from './llm/RealtimeModelCard';
import { RuntimeModesTab, useCatalogSource } from './llm/RuntimeModesTab';
import { useLlmStore } from './llmStore';

import type { PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { ConfigureLlmProviderRequest } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderRequest';
import type { ConfigureLlmProviderResponse } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderResponse';
import type { LlmRouterStatusDto } from '@agistack/llm-router-contracts/generated/LlmRouterStatusDto';
import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';

const special = ['auto', 'local', 'openai_compatible', 'ollama'];

function defaultProvider(catalog: ModelsDevCatalogResponseDto) {
  return catalog.providers.find(p => p.supported && !special.includes(p.id) && !p.configured && !p.needs_base_url)?.id ??
    catalog.providers.find(p => p.supported && !special.includes(p.id))?.id ?? 'openai_compatible';
}

interface PendingConfirm {
  title: string;
  description: string;
  confirmLabel: string;
  run: () => void;
}

export function LlmModelsSettingsPanel(props: PluginSettingsViewProps) {
  const { sdk, onRefreshAssembly, initialTarget, registerCloseGuard } = props;
  const { t } = useI18n();
  const initialTab: PanelTab = initialTarget?.tab === 'runtime' && props.onPatch ? 'runtime' : 'providers';
  const [tab, setTab] = useState<PanelTab>(initialTab);
  const [advanced, setAdvanced] = useState(initialTab !== 'providers');
  const source = useCatalogSource(props);
  const [catalog, setCatalog] = useState<ModelsDevCatalogResponseDto>();
  const [status, setStatus] = useState<LlmRouterStatusDto>();
  const [draft, update] = useState<Draft>();
  const [failed, setFailed] = useState(false);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<'saved' | 'failed' | 'verify' | 'denied'>();
  const [verified, setVerified] = useState(false);
  const [realtimeRefreshKey, setRealtimeRefreshKey] = useState(0);
  const [pendingConfirm, setPendingConfirm] = useState<PendingConfirm | null>(null);
  const current = useRef(false);
  const request = useRef<AbortController>(undefined);
  const canConfigure = status?.can_configure === true;
  const dirty = isEdited(draft) || source.dirty;
  const busy = saving || source.busy;
  const blocked = busy || notice === 'verify';

  useEffect(() => {
    const register = registerCloseGuard as ((guard: () => boolean | string) => () => void) | undefined;
    return register?.(() => (busy ? false : dirty ? t('models.discard') : true));
  }, [registerCloseGuard, busy, dirty, t]);

  const revoke = useCallback(() => {
    update(undefined);
    setStatus(undefined);
    setNotice('denied');
  }, []);

  const revokeRead = useCallback(() => {
    request.current?.abort();
    useLlmStore.getState().reset();
    revoke();
    setCatalog(undefined);
    setFailed(true);
  }, [revoke]);

  const load = useCallback(async (initial = false) => {
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    const options = { signal: controller.signal, cache: 'no-store' } as const;
    try {
      const [next, permission] = await Promise.all([
        sdk.routes.fetch<ModelsDevCatalogResponseDto>('/catalog', options),
        sdk.routes.fetch<LlmRouterStatusDto>('/status', options),
      ]);
      if (controller.signal.aborted) return false;
      setFailed(false);
      setNotice(prev => prev === 'denied' ? undefined : prev);
      setCatalog(next);
      setStatus(permission);
      setRealtimeRefreshKey(k => k + 1);
      if (!permission.can_configure) update(undefined);
      else if (initial && !next.llm_intelligence) update(prev => prev ?? providerDraft(next, defaultProvider(next)));
      return true;
    } catch (err) {
      if (controller.signal.aborted) return false;
      if (denied(err)) revokeRead();
      else {
        setCatalog(undefined);
        setFailed(true);
      }
      return false;
    }
  }, [sdk, revokeRead]);

  const needCatalog = !catalog && !failed;
  useEffect(() => {
    current.current = true;
    return () => { current.current = false; request.current?.abort(); };
  }, [sdk]);
  useEffect(() => {
    if (needCatalog) void load(true);
  }, [needCatalog, load]);

  useEffect(() => {
    if (initialTab === 'runtime' && !busy) {
      setAdvanced(true);
      setTab('runtime');
    }
  }, [initialTarget]);

  function changeTab(next: PanelTab) {
    if (next === tab) return true;
    if (busy) return false;
    setTab(next);
    if (next !== 'providers') setAdvanced(true);
    return true;
  }

  function applyChoose(id?: string, model?: string) {
    if (!catalog) return;
    update(id ? providerDraft(catalog, id, model) : undefined);
    setNotice(undefined);
    changeTab('providers');
  }

  function choose(id?: string, model?: string) {
    if (!catalog || !canConfigure || blocked) return;
    if (draft && id === draft.id && model) {
      update({ ...draft, model });
      changeTab('providers');
      return;
    }
    if (isEdited(draft)) {
      setPendingConfirm({
        title: t('models.confirmDiscardTitle'),
        description: t('models.discard'),
        confirmLabel: t('models.discardAction'),
        run: () => applyChoose(id, model),
      });
      return;
    }
    applyChoose(id, model);
  }

  async function verify() {
    setSaving(true);
    setVerified(false);
    const ok = await load();
    if (!current.current) return;
    if (ok) {
      await source.refreshAfterConfigure();
      if (current.current) {
        void useLlmStore.getState().notifyChanged(sdk.routes);
        setVerified(true);
      }
    }
    setSaving(false);
  }

  // Read status separately after the mutation. A refresh failure must never
  // cause a successful credential write or binding change to be replayed.
  async function write(action: 'configure' | 'remove' | 'sync', payload?: ConfigureLlmProviderRequest, confirmed = false) {
    if (!canConfigure || blocked) return;
    if (action === 'remove') {
      if (!draft) return;
      if (!confirmed) {
        setPendingConfirm({
          title: t('models.confirmRemoveTitle'),
          description: t('models.confirmRemove'),
          confirmLabel: t('models.removeKey'),
          run: () => void write('remove', undefined, true),
        });
        return;
      }
    }
    setSaving(true);
    setNotice(undefined);
    try {
      if (action === 'configure' && payload) {
        const result = await sdk.routes.fetch<ConfigureLlmProviderResponse>('/configure', {
          method: 'POST', body: JSON.stringify(payload),
        });
        if (!current.current) return;
        if (!result.ok) { setNotice('failed'); return; }
        useLlmStore.getState().applyConfigureResult(result);
        if (tab === 'providers') update(undefined);
      } else if (action === 'remove' && draft) {
        await sdk.routes.fetch(`/providers/${encodeURIComponent(draft.id)}/key`, { method: 'DELETE' });
        if (!current.current) return;
        update(undefined);
      } else if (action === 'sync') {
        await sdk.routes.fetch('/catalog/refresh', { method: 'POST', body: '{}' });
        if (!current.current) return;
      } else return;
      setNotice('saved');
      void useLlmStore.getState().notifyChanged(sdk.routes);
      await Promise.allSettled([load(), source.refreshAfterConfigure(), onRefreshAssembly()]);
    } catch (err) {
      if (!current.current) return;
      if (denied(err)) revoke();
      else {
        const code = err && typeof err === 'object' && 'status' in err ? Number(err.status) : 0;
        if (code === 400 || code === 422 || code === 429) setNotice('failed');
        else {
          setNotice('verify');
          await verify();
        }
      }
    } finally {
      if (current.current) setSaving(false);
    }
  }

  // Custom credentials remain manageable after switching away from their endpoint.
  // The server separately reports which providers are currently usable.
  const vault = canConfigure && status?.vault_providers ? new Set(status.vault_providers) : undefined;
  const configured = catalog?.providers.filter(p => p.active || vault?.has(p.id) ||
    p.configured && (p.needs_api_key || p.key_source !== 'none')) ?? [];
  const rows = configured.map(p => ({ id: p.id, name: p.name, logo: p.logo_url, active: p.active }));
  if (catalog) {
    for (const id of new Set([...(status?.configured_providers ?? []), ...(vault ?? []), catalog.active_provider])) {
      if (!id || id === 'auto' || id === 'local' || rows.some(p => p.id === id)) continue;
      const name = id === 'ollama' ? t('models.ollamaTitle') : id === 'openai_compatible' ? t('models.customGatewayTitle') : id;
      rows.push({ id, name, logo: '', active: id === catalog.active_provider });
    }
  }
  return <div className="llm-settings-root" data-testid="llm-models-settings-panel">
    <ModelSettingsHeader catalog={catalog} tab={tab} onTab={changeTab} enabled={canConfigure || source.writable}
      advanced={advanced} toggle={() => {
        if (busy || (advanced && !changeTab('providers'))) return;
        setAdvanced(!advanced);
      }} />
    {failed && <div role="alert" className="llm-key-actions">
      {t('models.loadFailed')}
      {notice !== 'verify' && <button className="btn sm" disabled={busy}
        onClick={() => void load(true)}>{t('common.refresh')}</button>}
    </div>}
    {notice && <div role="status" className="llm-key-actions" data-testid="llm-settings-notice">
      {t(`models.write.${notice}`)}
      {notice === 'verify' && (verified ? <>
        <button className="btn sm" onClick={() => setNotice(undefined)}>{t('models.merge')}</button>
        <button className="btn ghost sm" onClick={() => { update(undefined); setNotice(undefined); }}>
          {t('models.loadLatest')}</button>
      </> : <button className="btn sm" disabled={busy} onClick={() => void verify()}>{t('common.refresh')}</button>)}
    </div>}
    {!catalog && !failed && <div role="status">{t('common.loading')}</div>}
    {catalog && tab === 'providers' && <>
      <div className="llm-detail-header">
        <strong>{t(rows.length ? 'models.selector.configuredSection' : 'models.add')}</strong>
        {canConfigure && !draft && <button className="btn sm" disabled={blocked} data-testid="llm-add-provider"
          onClick={() => choose(defaultProvider(catalog))}><Plus size={14} />{t('models.add')}</button>}
        {draft && <button className="btn ghost sm" disabled={blocked} onClick={() => choose()}>{t('common.cancel')}</button>}
      </div>
      {rows.length > 0 && <div className="llm-provider-list">
        {rows.map(p => <button key={p.id} type="button" disabled={!canConfigure || blocked} className="llm-provider-item"
          data-testid={`llm-provider-item-${p.id}`} aria-pressed={p.id === draft?.id}
          onClick={() => { if (draft?.id !== p.id) choose(p.id); }}>
          <ProviderLogo name={p.name} src={p.logo} size={20} />
          <span className="llm-provider-item-name">{p.name}</span>
          {p.active && <span className="pill ok">{t('models.activePill')}</span>}
          {canConfigure && <ChevronRight size={14} />}
        </button>)}
      </div>}
      {!canConfigure && <span className="llm-field-hint">{t('models.write.denied')}</span>}
      {draft && canConfigure && <ProviderEditor key={draft.id} sdk={sdk} draft={draft} catalog={catalog} revokeRead={revokeRead}
        configured={status?.configured_providers?.includes(draft.id) === true}
        hasVaultKey={vault?.has(draft.id)}
        busy={blocked} choose={choose} update={next => { update(next); setNotice(undefined); }} revoke={revoke}
        save={payload => void write('configure', payload)} remove={() => void write('remove')} />}
      <RealtimeModelCard
        sdk={sdk}
        canConfigure={canConfigure}
        disabled={blocked}
        refreshKey={realtimeRefreshKey}
        onDenied={revoke}
      />
    </>}
    {catalog && tab === 'models' && <CanonicalModelsTab sdk={sdk} revokeRead={revokeRead}
      onJumpToProvider={canConfigure && !blocked ? choose : undefined} />}
    {catalog && tab === 'runtime' && <RuntimeModesTab catalog={source} status={catalog.status}
      busy={blocked} canConfigure={canConfigure} sync={() => void write('sync')}
      configure={payload => void write('configure', payload)} />}
    <ConfirmDialog
      open={pendingConfirm !== null}
      tone="danger"
      title={pendingConfirm?.title ?? ''}
      description={pendingConfirm?.description}
      confirmLabel={pendingConfirm?.confirmLabel ?? t('models.confirmAction')}
      cancelLabel={t('common.cancel')}
      onCancel={() => setPendingConfirm(null)}
      onConfirm={() => {
        const action = pendingConfirm?.run;
        setPendingConfirm(null);
        action?.();
      }}
    />
  </div>;
}
