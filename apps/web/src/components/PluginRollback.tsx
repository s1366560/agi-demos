import { useLayoutEffect, useRef, useState } from 'react';
import { ShieldCheck } from 'lucide-react';

import type { PluginReleaseDto } from '@/generated/PluginReleaseDto';
import type { PluginUpdateReviewDto } from '@/generated/PluginUpdateReviewDto';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { HttpError, onHostAuthTokenChange } from '@/services/httpBase';
import { PluginUpdateChanges, validReview } from './PluginUpdateReview';

export type RollbackAction = (id: string, revision: string, review?: PluginUpdateReviewDto) => Promise<void>;

type Preview = 'checking' | 'stale' | 'failed' | PluginUpdateReviewDto | null;

export function PluginRollback({
  pluginId, version, release, canManageGrants, patchRevision, disabled, onRollback,
}: {
  pluginId: string;
  version: string;
  release: PluginReleaseDto;
  canManageGrants: boolean;
  patchRevision?: number;
  disabled: boolean;
  onRollback: RollbackAction;
}) {
  const { t } = useI18n();
  const { revision, artifact, previous_artifact: previous } = release;
  const [preview, setPreview] = useState<Preview>(null);
  const request = useRef<AbortController | null>(null);

  function cancel() {
    request.current?.abort();
    request.current = null;
    setPreview(null);
  }

  // Both the displayed release and the person granting access must stay
  // unchanged. Leaving the tab (or collapsing this plugin) unmounts this row.
  useLayoutEffect(() => {
    setPreview(null);
    const unsubscribe = onHostAuthTokenChange(cancel);
    return () => {
      unsubscribe();
      request.current?.abort();
      request.current = null;
    };
  }, [pluginId, version, revision, artifact, previous, patchRevision, canManageGrants, disabled]);

  if (!previous) return null;

  async function check() {
    if (disabled || request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setPreview('checking');
    try {
      const row = await hostApiClient.previewPluginRollback(pluginId, revision, controller.signal);
      if (controller.signal.aborted) return;
      if (row === null) {
        request.current = null;
        setPreview(null);
        void onRollback(pluginId, revision);
      } else if (row && row.plugin_id === pluginId && row.current_version === version
          && row.target_version?.trim() && validReview(row)) {
        setPreview(row);
      } else {
        request.current = null;
        setPreview('stale');
      }
    } catch (err) {
      if (controller.signal.aborted) return;
      request.current = null;
      setPreview(err instanceof HttpError && [400, 409].includes(err.status) ? 'stale' : 'failed');
    }
  }

  const review = typeof preview === 'object' && preview;
  return (
    <>
      <button type="button" className="btn sm" title={previous}
        disabled={disabled || preview === 'checking' || !!review} onClick={() => void check()}>
        {t('plugin.rollback', { digest: previous.slice(0, 12) })}
      </button>
      {preview === 'checking' && <small role="status">{t('plugin.rollback.checking')}</small>}
      {(preview === 'stale' || preview === 'failed') && (
        <div role="alert">{t(preview === 'stale' ? 'plugin.rollback.stale' : 'plugin.rollback.failed')}</div>
      )}
      {review && (
        <section className="card" data-testid="plugin-rollback-review"
          style={{ display: 'grid', flexBasis: '100%', minWidth: 0, gap: 8, overflowWrap: 'anywhere' }}>
          <strong>{t('plugin.rollback.review')}</strong>
          <div>{pluginId} <span className="mono">v{version} → v{review.target_version}</span></div>
          <div>{t('plugin.rollback.revision', { revision })}</div>
          <small>{t('plugin.rollback.artifact')} <code>{previous}</code></small>
          <small>{t('plugin.rollback.package')} <code>{review.expected_sha256}</code></small>
          <PluginUpdateChanges review={review} />
          {!canManageGrants && <div role="alert">{t('plugin.update.noGrantAccess')}</div>}
          <div className="plugin-summary">
            <button type="button" className="btn primary sm" data-testid="plugin-rollback-confirm"
              disabled={disabled || !canManageGrants} onClick={() => {
                if (disabled || !canManageGrants || !request.current) return;
                cancel();
                void onRollback(pluginId, revision, review);
              }}>
              <ShieldCheck size={14} /> {t('plugin.rollback.confirm')}
            </button>
            <button type="button" className="btn ghost sm" onClick={cancel}>{t('common.cancel')}</button>
          </div>
        </section>
      )}
    </>
  );
}
