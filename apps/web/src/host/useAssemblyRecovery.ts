import { useEffect } from 'react';
import { HostEventStreamClient, hostEventStream } from '@/services/hostEventStream';
import { API_BASE, onHostAuthTokenChange } from '@/services/httpBase';
import { refreshPendingNotifications } from './notifications/pending';
import type { NotificationStore } from './notifications/store';

/** Close the bootstrap/subscribe gap and refresh snapshots after every reconnect.
 * Principals without event inspection never request the privileged stream. */
export function useAssemblyRecovery(inspector: boolean, refresh: () => Promise<void>, notices?: NotificationStore) {
  useEffect(() => {
    const reconcile = () => {
      if (!document.hidden) void refresh();
    };
    // The server installs its subscription before flushing the SSE headers.
    const stream = inspector ? hostEventStream : new HostEventStreamClient(API_BASE + '/ui/stream');
    let interrupted = false;
    const stop = stream.onStatus(connected => {
      if (!connected) {
        interrupted = true;
        return;
      }
      reconcile();
      // An unchanged assembly does not restart its pending GET sources.
      // The initial connection is already covered by the mount-time scan.
      if (interrupted && !document.hidden && notices) refreshPendingNotifications(notices);
      interrupted = false;
    });
    const unsubscribe = !inspector && stream.subscribe(['host.ui.changed'], reconcile);
    const unbind = !inspector && onHostAuthTokenChange(() => stream.resetAuth());
    // Covers missing lifecycle notifications and dropped frames on slow connections.
    const timer = window.setInterval(reconcile, 60_000);
    document.addEventListener('visibilitychange', reconcile);
    window.addEventListener('online', reconcile);
    return () => {
      stop();
      if (unsubscribe) unsubscribe();
      if (unbind) unbind();
      window.clearInterval(timer);
      document.removeEventListener('visibilitychange', reconcile);
      window.removeEventListener('online', reconcile);
    };
  }, [inspector, refresh, notices]);
}
