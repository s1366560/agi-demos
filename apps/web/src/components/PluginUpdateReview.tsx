import { declaresNotifications, NotificationGrant } from './NotificationGrant';
import { useState } from 'react';
import { ShieldCheck } from 'lucide-react';

import type { PluginUpdateCandidateDto } from '@/generated/PluginUpdateCandidateDto';
import type { PluginUpdateReviewDto } from '@/generated/PluginUpdateReviewDto';
import { useI18n } from '@/i18n/localeRuntime';

export function needsApproval(review: PluginUpdateReviewDto): boolean {
  return review.missing_permissions.length > 0 || review.previous_signer_key_id !== review.signer_key_id;
}

export function validReview(review: PluginUpdateReviewDto): boolean {
  return /^[a-f0-9]{64}$/.test(review.expected_sha256) && /^[a-f0-9]{64}$/.test(review.review_token)
    && Boolean(review.signer_key_id?.trim() && review.previous_signer_key_id?.trim())
    && Array.isArray(review.missing_permissions)
    && review.missing_permissions.every(p => typeof p === 'string' && p.trim().length > 0);
}

// Never apply a partial preview or silently add a newly discovered release.
export function matchesSelection(updates: PluginUpdateCandidateDto[], reviews: PluginUpdateReviewDto[]) {
  const selected = new Map(updates.map(row => [row.plugin_id, row]));
  return updates.length > 0 && reviews.length === updates.length && reviews.every(review => {
    const item = selected.get(review.plugin_id);
    selected.delete(review.plugin_id);
    return item && item.current_version === review.current_version && item.latest_version === review.target_version
      && validReview(review);
  });
}

export function PluginUpdateChanges({ review }: { review: PluginUpdateReviewDto }) {
  const { t } = useI18n();
  return (
    <div style={{ display: 'grid', gap: 6, fontSize: 12, overflowWrap: 'anywhere' }}>
      {review.previous_signer_key_id !== review.signer_key_id && (
        <div>
          <div>{t('plugin.update.signer')}</div>
          <code>{review.previous_signer_key_id}</code> → <code>{review.signer_key_id}</code>
        </div>
      )}
      {review.missing_permissions.length > 0 && (
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
          <span>{t('plugin.update.permissions')}</span>
          {review.missing_permissions.map(permission => (
            <code className="pill warn mono" style={{ whiteSpace: 'normal' }} key={permission}>{permission}</code>
          ))}
        </div>
      )}
    </div>
  );
}

export function PluginBatchUpdateReview({
  reviews, canManageGrants, onConfirm, onCancel,
}: {
  reviews: PluginUpdateReviewDto[];
  canManageGrants: boolean;
  onConfirm: (reviews: PluginUpdateReviewDto[]) => void;
  onCancel: () => void;
}) {
  const { t } = useI18n();
  const [choices, setChoices] = useState<Record<string, boolean>>({});
  const changes = reviews.filter(row => needsApproval(row) || declaresNotifications(row));
  const blocked = !canManageGrants && reviews.some(needsApproval);
  const confirm = () => onConfirm(reviews.map(row =>
    canManageGrants && declaresNotifications(row) && Object.hasOwn(choices, row.review_token)
      ? { ...row, allow_notifications: choices[row.review_token] } : row));
  return (
    <section className="card" data-testid="plugin-batch-update-review" style={{ display: 'grid', gap: 10 }}>
      <strong>{t('plugin.update.review')}</strong>
      <div>{t('plugin.update.summary', { count: changes.length, total: reviews.length })}</div>
      <div style={{ maxHeight: '38vh', overflowY: 'auto' }}>
        {changes.map(review => (
          <div key={review.plugin_id} style={{
            display: 'grid', gap: 6, padding: '10px 0', borderTop: '1px solid var(--border-subtle)',
          }}>
            <div style={{ overflowWrap: 'anywhere' }}>
              <strong>{review.plugin_id}</strong>{' '}
              <span className="mono">v{review.current_version} → v{review.target_version}</span>
            </div>
            <PluginUpdateChanges review={review} />
            {declaresNotifications(review) && <NotificationGrant disabled={!canManageGrants}
              checked={choices[review.review_token] ?? review.notification_granted ?? false}
              onChange={value => setChoices(previous => ({ ...previous, [review.review_token]:value }))} />}
          </div>
        ))}
      </div>
      {blocked && <div role="alert">{t('plugin.update.noGrantAccess')}</div>}
      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
        <button type="button" className="btn primary" data-testid="plugin-batch-update-confirm"
          disabled={blocked} onClick={confirm}>
          <ShieldCheck size={14} /> {t('plugin.update.confirm', { count: reviews.length })}
        </button>
        <button type="button" className="btn ghost" data-testid="plugin-batch-update-cancel" onClick={onCancel}>
          {t('common.cancel')}
        </button>
      </div>
    </section>
  );
}
