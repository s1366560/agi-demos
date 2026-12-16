import React from 'react';
import { History, Loader2 } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';

export interface TimelineHistoryLoaderProps {
  hasMore: boolean;
  loading: boolean;
  onLoadOlder: () => void;
}

/**
 * Localized backward-pagination banner rendered above `.timeline-list`
 * strictly when `hasMore` is true.
 */
export function TimelineHistoryLoader({
  hasMore,
  loading,
  onLoadOlder,
}: TimelineHistoryLoaderProps): React.JSX.Element | null {
  const { t } = useI18n();
  if (!hasMore) return null;

  return (
    <div className="timeline-history-loader" data-testid="timeline-history-loader">
      <button
        type="button"
        className="btn ghost sm timeline-load-older-btn"
        data-testid="load-older-events-btn"
        disabled={loading}
        aria-busy={loading}
        onClick={onLoadOlder}
      >
        {loading ? (
          <Loader2 size={13} className="timeline-history-spinner" aria-hidden="true" />
        ) : (
          <History size={13} aria-hidden="true" />
        )}
        <span>
          {loading ? t('timeline.loadingOlderEvents') : t('timeline.loadOlderEvents')}
        </span>
      </button>
    </div>
  );
}
