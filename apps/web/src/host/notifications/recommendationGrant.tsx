import { useLayoutEffect, useState } from 'react';
import { useStore, type StoreApi } from 'zustand';
import { declaresNotifications, NotificationGrant } from '@/components/NotificationGrant';
import type { PluginRecommendation } from '@/generated/PluginRecommendation';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';

type Review = {
  rec: PluginRecommendation;
  state: 'checking' | 'unavailable' | 'undeclared';
} | {
  rec: PluginRecommendation;
  state: 'reviewed';
  digest: string;
  allow?: boolean;
};

// Recommendation metadata comes from a plugin, including the spec. Never
// fetch the package on receipt, or use the proposed permissions as evidence.
export function useRecommendationGrant(
  rec: PluginRecommendation, permission: StoreApi<boolean>, current: () => boolean, busy: boolean,
) {
  const { t } = useI18n();
  const canReview = useStore(permission) && rec.action === 'install' && !rec.already_installed;
  const [review, setReview] = useState<Review>();
  const active = canReview && review?.rec === rec ? review : undefined;
  useLayoutEffect(() => { setReview(undefined); }, [rec, canReview]);

  async function inspect() {
    if (!permission.getState() || !current() || !rec.source || busy) return;
    const request: Review = { rec, state: 'checking' };
    setReview(request);
    const finish = (result: Review) => {
      if (permission.getState() && current()) setReview(old => old === request ? result : old);
    };
    try {
      const report = await hostApiClient.inspectPlugin({ spec: rec.source });
      const digest = report.package_sha256;
      if (report.id !== rec.plugin_id || (rec.version && rec.version !== report.version) ||
          report.installed || !report.entries_valid || report.compatibility.state !== 'compatible' ||
          !report.trusted || !report.signer_key_id?.trim() || !digest || !/^[a-f0-9]{64}$/.test(digest)) {
        finish({ rec, state: 'unavailable' });
      } else if (!declaresNotifications(report)) {
        finish({ rec, state: 'undeclared' });
      } else {
        finish({ rec, state: 'reviewed', digest });
      }
    } catch {
      finish({ rec, state: 'unavailable' });
    }
  }

  const checking = active?.state === 'checking';
  const control = !canReview ? null : active?.state === 'reviewed' ?
    <NotificationGrant checked={active.allow === true} disabled={busy}
      onChange={allow => setReview({ ...active, allow })} /> :
    active?.state === 'undeclared' ? <small>{t('preferences.notices.undeclared')}</small> : <>
      {active?.state === 'unavailable' && <small role="status">{t('notice.reviewAction')}</small>}
      <button type="button" className="btn ghost sm" disabled={busy || checking}
        data-testid="recommend-review-notifications" onClick={() => void inspect()}>
        {t(checking ? 'common.loading' : 'preferences.notices.review')}
      </button>
    </>;
  return {
    control, checking,
    choice: () => active?.state === 'reviewed' && permission.getState() ? {
      expected_sha256: active.digest, ...(active.allow === undefined ? {} : { allow_notifications: active.allow }),
    } : {},
  };
}
