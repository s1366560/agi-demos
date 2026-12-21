import React, { useSyncExternalStore } from 'react';
import { useI18n } from '@/i18n/localeRuntime';
import { leaseCoordinator, subscribeCoordinatorState } from './leaseCoordinator';

export interface UnavailablePluginBannerItem {
  readonly id: string;
  readonly loaded?: { readonly error?: Error; readonly retry?: () => void };
  readonly denied?: boolean;
}

const getSnapshot = () => leaseCoordinator.getState();

export function PluginStatusBanners({
  unavailable,
  refreshAssembly,
}: {
  unavailable: readonly UnavailablePluginBannerItem[];
  refreshAssembly: () => Promise<void>;
}): React.JSX.Element | null {
  const { t } = useI18n();
  const coordinatorState = useSyncExternalStore(subscribeCoordinatorState, getSnapshot, getSnapshot);
  const visible = unavailable.filter(({ loaded, denied }) => Boolean(loaded || denied));

  if (coordinatorState.recovering) {
    return (
      <div role="status" className="host-banner-strip" data-testid="lease-recovery-banner">
        <span className="pill">{t('shell.reconnectingWorkspace')}</span>
      </div>
    );
  }

  if (visible.length === 0) {
    return null;
  }

  if (visible.length === 1) {
    const { id, loaded } = visible[0];
    return (
      <div key={id} role="alert" className="host-banner-strip">
        <span className="pill err">
          {id} · {loaded?.error?.message ?? t('settings.unavailable')}
        </span>
        <button type="button" className="btn sm" onClick={loaded?.retry ?? refreshAssembly}>
          {t('auth.retry')}
        </button>
      </div>
    );
  }

  const handleRetryAll = () => {
    let needsAssemblyRefresh = false;
    for (const item of visible) {
      if (item.loaded?.retry) {
        item.loaded.retry();
      } else {
        needsAssemblyRefresh = true;
      }
    }
    if (needsAssemblyRefresh) {
      void refreshAssembly();
    }
  };

  const ids = visible.map((item) => item.id).join(', ');
  return (
    <div role="alert" className="host-banner-strip" data-testid="unavailable-plugins-banner">
      <span className="pill err">
        {t('shell.pluginsUnavailable', { count: visible.length, ids })}
      </span>
      <button type="button" className="btn sm" onClick={handleRetryAll}>
        {t('shell.retryAll')}
      </button>
    </div>
  );
}
