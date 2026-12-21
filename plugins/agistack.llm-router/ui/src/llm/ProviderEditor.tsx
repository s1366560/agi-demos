import { useEffect, useId, useRef, useState } from 'react';
import { Check, Eye, EyeOff, Trash2, Zap } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { denied } from './access';

import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';
import type { ModelsDevProviderDetailDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderDetailDto';
import type { TestLlmRequest } from '@agistack/llm-router-contracts/generated/TestLlmRequest';
import type { TestLlmResponse } from '@agistack/llm-router-contracts/generated/TestLlmResponse';
import type { ConfigureLlmProviderRequest } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderRequest';

export type Draft = {
  id: string;
  key: string;
  keyEndpoint?: string;
  model: string;
  url: string;
  originalModel: string;
  originalUrl: string;
};

export function providerDraft(catalog: ModelsDevCatalogResponseDto, id: string, selected?: string): Draft {
  const active = id === catalog.active_provider;
  const provider = catalog.providers.find(p => p.id === id);
  const originalModel = active ? catalog.active_model : id === 'ollama' ? 'llama3.2' : provider?.default_model_id ?? '';
  const url = active ? catalog.active_base_url || '' : id === 'ollama' ? 'http://127.0.0.1:11434/v1' : '';
  return { id, key: '', model: selected ?? originalModel, originalModel, url, originalUrl: url };
}

export function isEdited(draft?: Draft) {
  return !!draft && (!!draft.key || draft.model !== draft.originalModel || draft.url !== draft.originalUrl);
}

interface Props {
  catalog: ModelsDevCatalogResponseDto;
  sdk: PluginUiSdk;
  draft: Draft;
  configured: boolean;
  hasVaultKey?: boolean;
  busy: boolean;
  update: (draft: Draft) => void;
  choose: (id: string) => void;
  remove: () => void;
  save: (request: ConfigureLlmProviderRequest) => void;
  revoke: () => void;
  revokeRead: () => void;
}

export function ProviderEditor({ catalog, sdk, draft, configured, hasVaultKey, busy, update, choose, remove, save, revoke, revokeRead }: Props) {
  const { t } = useI18n();
  const list = useId();
  const key = useId();
  const [reveal, setReveal] = useState(false);
  const [models, setModels] = useState<ModelsDevProviderDetailDto['models']>([]);
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<TestLlmResponse | 'failed'>();
  const [pendingDestination, setPendingDestination] = useState<{
    description: string;
    run: () => void;
  } | null>(null);
  const test = useRef<AbortController>(undefined);
  const { id } = draft;
  const provider = catalog.providers.find(p => p.id === id);
  const gateway = id === 'openai_compatible';
  const local = id === 'ollama';
  const custom = gateway || local;
  // A gateway without a catalog row may be using an environment key while a
  // different address for the same provider still has a credential in the vault.
  const configuredGateway = gateway && !provider && configured && catalog.active_provider === id && !!catalog.active_base_url;
  const canRemove = hasVaultKey ?? (provider?.key_source === 'vault' || configuredGateway);
  const requiredUrl = gateway || !!provider?.needs_base_url || !custom && !provider?.supported;
  const endpoint = (url: string) => (url.trim() || provider?.api || '').replace(/\/+$/, '');
  const address = endpoint(draft.url);
  const sameAddress = address === endpoint(draft.originalUrl);
  const needsKey = !custom && !!provider?.needs_api_key && (!provider.configured || !sameAddress);
  const valid = (!requiredUrl || !!draft.url.trim()) && (!needsKey || !!draft.key.trim()) && !!draft.model.trim();

  useEffect(() => {
    if (custom || !provider) return;
    const controller = new AbortController();
    sdk.routes.fetch<ModelsDevProviderDetailDto>(`/catalog/providers/${encodeURIComponent(id)}`, {
      signal: controller.signal,
    }).then(detail => {
      if (!controller.signal.aborted && detail.provider.id === id) setModels(detail.models);
    }).catch(error => {
      if (!controller.signal.aborted && denied(error)) revokeRead();
      // Manual model IDs remain available if the catalog cannot load.
    });
    return () => controller.abort();
  }, [sdk, custom, provider, id, revokeRead]);
  useEffect(() => () => test.current?.abort(), []);

  function edit(fields: Partial<Draft>) {
    test.current?.abort();
    setTesting(false);
    setResult(undefined);
    update({ ...draft, ...fields });
  }
  const payload: TestLlmRequest = {
    provider: id, api_key: draft.key.trim() || null, base_url: draft.url.trim() || null, model: draft.model.trim() || null,
  };

  function destinationConfirmationMessage(): string | null {
    if (!payload.api_key || draft.keyEndpoint === address) return null;
    // Do not echo userinfo, paths, or query parameters into the confirmation.
    let destination = provider?.name ?? id;
    try { destination = new URL(address).origin; } catch { /* unresolved catalog address */ }
    return t('models.confirmKeyDestination', { destination });
  }

  async function runProbe() {
    test.current?.abort();
    const controller = new AbortController();
    test.current = controller;
    setTesting(true);
    setResult(undefined);
    try {
      const response = await sdk.routes.fetch<TestLlmResponse>('/test', {
        method: 'POST', body: JSON.stringify(payload), signal: controller.signal,
      });
      if (!controller.signal.aborted) setResult(response);
    } catch (error) {
      if (controller.signal.aborted) return;
      if (denied(error)) revoke();
      else setResult('failed');
    } finally {
      if (!controller.signal.aborted) setTesting(false);
    }
  }

  function probe() {
    const prompt = destinationConfirmationMessage();
    if (prompt) {
      setPendingDestination({ description: prompt, run: () => void runProbe() });
      return;
    }
    void runProbe();
  }

  function submitSave() {
    const { provider: provider_id, ...rest } = payload;
    save({ provider_id, ...rest, activate: true });
  }

  const ok = result && result !== 'failed' && result.ok;
  const verified = ok && result.connection_verified === true;
  const known = catalog.providers.filter(p => !['local', 'auto', 'ollama', 'openai_compatible'].includes(p.id));
  return <form className="llm-detail-card" onSubmit={e => {
    e.preventDefault();
    if (!valid || busy || testing) return;
    const prompt = destinationConfirmationMessage();
    if (prompt) {
      setPendingDestination({ description: prompt, run: submitSave });
      return;
    }
    submitSave();
  }}>
    <label className="llm-sub-field">{t('models.provider')}
      <select className="select-input" disabled={busy} value={id} onChange={e => choose(e.target.value)}
        data-testid="llm-provider-select">
        <option value="openai_compatible">{t('models.customGatewayTitle')}</option>
        <option value="ollama">{t('models.ollamaTitle')}</option>
        {!provider && !custom && <option value={id}>{id}</option>}
        <optgroup label={t('models.filter.all')}>
          {known.filter(p => p.supported).map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
        </optgroup>
        <optgroup label={t('models.withEndpoint')}>
          {known.filter(p => !p.supported).map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
        </optgroup>
      </select>
    </label>
    {!local && <div className="llm-sub-field">
      <label htmlFor={key}>{t('models.apiKeyLabel')}</label>
      <div className="llm-key-input-row">
        <input id={key} type={reveal ? 'text' : 'password'} autoComplete="off" spellCheck={false}
          value={draft.key} disabled={busy} className="text-input" data-testid="llm-api-key-input"
          placeholder={sameAddress && provider?.key_source === 'vault' ? t('models.apiKeySavedBadge') :
            sameAddress && configuredGateway ? t('models.apiKeyConfiguredBadge') :
              sameAddress && provider?.key_source === 'env' ? t('models.apiKeyEnvBadge', { env: provider.env_var_matched ?? '' }) :
                needsKey ? t('models.apiKeyLabel') : t('models.optional')}
          onChange={e => edit({ key: e.target.value, keyEndpoint: address })} />
        <button type="button" className="btn ghost sm" aria-label={t('models.showKey')} aria-pressed={reveal}
          onClick={() => setReveal(!reveal)}>{reveal ? <EyeOff size={15} /> : <Eye size={15} />}</button>
      </div>
    </div>}
    <label className="llm-sub-field">{t('models.model')}
      <input className="text-input" spellCheck={false} autoComplete="off" list={list} data-testid="llm-model-input"
        value={draft.model} disabled={busy} placeholder="model-id" onChange={e => edit({ model: e.target.value })} />
      <datalist id={list}>
        {models.map(model => <option key={model.id} data-testid={`llm-model-row-${model.id}`} value={model.id}>
          {model.name}
        </option>)}
      </datalist>
    </label>
    <details open={requiredUrl || undefined}>
      <summary>{t('models.advancedOverride')}</summary>
      <label className="llm-sub-field">{t('models.baseUrlLabel')}
        <input type="url" className="text-input" autoComplete="off" spellCheck={false} value={draft.url}
          data-testid="llm-base-url" disabled={busy} placeholder={provider?.api || 'https://gateway.example.com/v1'}
          onChange={e => edit({ url: e.target.value })} />
      </label>
      {canRemove && <div className="llm-key-actions">
        <button type="button" disabled={busy || testing} className="btn ghost sm"
          data-testid="llm-remove-key-btn" onClick={remove}><Trash2 size={13} />{t('models.removeKey')}</button>
      </div>}
    </details>
    {result && <div role="status" className="llm-sub-field">
      <span data-testid="llm-test-result" className={`pill ${verified ? 'ok' : ok ? '' : 'err'}`}>
        {verified ? t('models.verified') : ok ? t('models.catalogOnly') : t('models.failed')}
        {result !== 'failed' && ` · ${result.latency_ms} ms`}
      </span>
      {ok && <div className="llm-key-actions llm-discovered">
        {[...new Set(result.available_models ?? [])].map(model => <button type="button" key={model}
          className="btn sm" disabled={busy} onClick={() => edit({ model })}>{model}</button>)}
      </div>}
    </div>}
    <div className="llm-key-actions">
      <button type="button" disabled={busy || testing || (requiredUrl && !draft.url.trim())}
        className="btn sm" data-testid="llm-test-btn" onClick={probe}>
        <Zap size={13} />{testing ? t('models.testing') : t('models.testConnection')}</button>
      <button type="submit" className="btn primary sm" disabled={!valid || busy || testing} data-testid="llm-save-use-btn">
        <Check size={13} />{t('models.saveAndUse')}</button>
    </div>
    <ConfirmDialog
      open={pendingDestination !== null}
      tone="danger"
      title={t('models.confirmEndpointTitle')}
      description={pendingDestination?.description}
      confirmLabel={t('models.confirmAction')}
      cancelLabel={t('common.cancel')}
      onCancel={() => setPendingDestination(null)}
      onConfirm={() => {
        const action = pendingDestination?.run;
        setPendingDestination(null);
        action?.();
      }}
    />
  </form>;
}
