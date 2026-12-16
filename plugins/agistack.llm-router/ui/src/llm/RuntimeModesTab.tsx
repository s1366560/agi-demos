import { useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { denied } from './access';

import type { PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { ConfigureLlmProviderRequest } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderRequest';
import type { ModelsDevCatalogStatusDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogStatusDto';

function source(config: Record<string,unknown>) {
  return {
    catalog_url: typeof config.catalog_url === 'string' ? config.catalog_url : 'https://models.dev',
    auto_sync_catalog: config.auto_sync_catalog !== false,
  };
}

type Source = ReturnType<typeof source>;

function differences(base:Source, draft:Source): Partial<Source> {
  const changes:Partial<Source> = {};
  if (draft.catalog_url.trim() !== base.catalog_url) changes.catalog_url = draft.catalog_url.trim();
  if (draft.auto_sync_catalog !== base.auto_sync_catalog) changes.auto_sync_catalog = draft.auto_sync_catalog;
  return changes;
}

// Keep the catalog's two editable fields separate from the live binding and
// vault. The Host adapter owns both revision headers and the PATCH request.
export function useCatalogSource({section, onPatch, onReloadConfig, canManageConfig}: PluginSettingsViewProps) {
  const [base, setBase] = useState(() => source(section.value));
  const [draft, setDraft] = useState(base);
  const [latest, setLatest] = useState<Source>();
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<'saved'|'failed'|'verify'|'denied'>();
  const changes = differences(base, draft);
  const dirty = Object.keys(changes).length > 0;
  const writable = !!canManageConfig && !!onPatch && notice !== 'denied';
  const verifying = notice === 'verify';

  function update(fields:Partial<Source>) {
    setDraft({...draft, ...fields});
    if (!verifying) setNotice(undefined);
  }
  function accept(next:Source, keepEdits:boolean) {
    setBase(next);
    setDraft(keepEdits ? {...next,...changes} : next);
    setLatest(undefined);
    setNotice(undefined);
  }
  function lostAccess() {
    setLatest(undefined);
    setDraft(base);
    setNotice('denied');
  }
  async function check() {
    if (!onReloadConfig) return;
    setBusy(true);
    try {
      const current = source(await onReloadConfig());
      if (!Object.keys(differences(current,draft)).length) {
        accept(current,false);
        setNotice('saved');
      } else setLatest(current);
    } catch (err) {
      if (denied(err)) lostAccess();
    } finally {
      setBusy(false);
    }
  }
  async function save() {
    if (!onPatch || !dirty || busy || verifying || !writable) return;
    setBusy(true);
    try {
      await onPatch(changes);
      accept({...base,...changes}, false);
      setNotice('saved');
    } catch (err) {
      const code = err && typeof err === 'object' && 'status' in err ? Number(err.status) : 0;
      if (denied(err)) lostAccess();
      else if (code === 400 || code === 422 || code === 429) setNotice('failed');
      else {
        setNotice('verify');
        await check();
      }
    } finally {
      setBusy(false);
    }
  }
  async function refreshAfterConfigure() {
    if (!onReloadConfig || !writable || verifying) return;
    try {
      const current = source(await onReloadConfig());
      if (dirty && Object.keys(differences(base, current)).length) {
        setLatest(current);
        setNotice('verify');
      } else accept(current,true);
    } catch (err) {
      if (denied(err)) lostAccess();
    }
  }
  return {draft, latest, dirty, busy, notice, verifying, writable, update, accept, check, save, refreshAfterConfigure};
}

interface Props {
  catalog: ReturnType<typeof useCatalogSource>;
  status: ModelsDevCatalogStatusDto;
  busy: boolean;
  canConfigure: boolean;
  sync: () => void;
  configure: (req: ConfigureLlmProviderRequest) => void;
}

export function RuntimeModesTab({catalog, status, busy, canConfigure, sync, configure}:Props) {
  const { t } = useI18n();
  const {draft,latest,verifying,writable} = catalog;
  const label = status.source === 'live' ? 'models.source.live' : status.source === 'cache' ? 'models.source.cache' : 'models.source.builtin';
  return <div className="llm-runtime-pane" data-testid="llm-runtime-pane">
    <div className="llm-detail-card">
      <strong>{t('models.catalogSourceTitle')}</strong>
      <span className="llm-source-meta" data-testid="models-dev-source-badge">
        {t('models.sourceBadge', {source:t(label), providers:status.provider_count, models:status.model_count})}
      </span>
      {writable && <>
        <input type="url" className="text-input mono" disabled={busy || verifying} value={draft.catalog_url}
          data-testid="models-dev-url-input" aria-label={t('models.catalogSourceTitle')}
          onChange={e => catalog.update({catalog_url:e.target.value})}/>
        <label className="llm-field-label">
          <input type="checkbox" disabled={busy || verifying} checked={draft.auto_sync_catalog} data-testid="llm-auto-sync"
            onChange={e => catalog.update({auto_sync_catalog:e.target.checked})}/>{t('models.autoSync')}
        </label>
      </>}
      <div className="llm-key-actions">
        {writable && <button className="btn primary sm" data-testid="llm-catalog-save" onClick={() => void catalog.save()}
          disabled={busy || verifying || !draft.catalog_url.trim() || !catalog.dirty}>{t('common.save')}</button>}
        {canConfigure && <button className="btn sm" disabled={busy || catalog.dirty || verifying}
          data-testid="models-dev-sync-btn" onClick={sync}>
          <RefreshCw size={13}/>{t('models.syncNow')}</button>}
      </div>
      {catalog.notice && <div role="status" className="llm-sub-field">
        {t(`models.write.${catalog.notice}`)}
        {verifying && (latest ? <>
          <span className="mono">{latest.catalog_url}</span>
          <span>{t('models.autoSync')} · {latest.auto_sync_catalog ? t('models.on') : t('models.off')}</span>
          <div className="llm-key-actions">
            <button className="btn sm" data-testid="llm-catalog-merge"
              onClick={() => catalog.accept(latest,true)}>{t('models.merge')}</button>
            <button className="btn ghost sm" onClick={() => catalog.accept(latest,false)}>{t('models.loadLatest')}</button>
          </div>
        </> : <button className="btn sm" disabled={busy} onClick={() => void catalog.check()}>{t('common.refresh')}</button>)}
      </div>}
    </div>
    {canConfigure && <div className="llm-detail-card">
      <strong>{t('models.runtimeModesTitle')}</strong>
      <div className="llm-runtime-grid">
        {['auto','local'].map(id => <div key={id} className="llm-runtime-item">
          <div className="llm-runtime-item-title">{t(id === 'auto' ? 'models.autoBrokerTitle' : 'models.localEchoTitle')}</div>
          <button className="btn sm" disabled={busy} onClick={() => configure({
            provider_id:id, model:id === 'local' ? 'echo' : null, api_key:null, base_url:null, activate:true,
          })}>{t('models.activateMode')}</button>
        </div>)}
      </div>
    </div>}
  </div>;
}
