import { useEffect } from 'react';
import { HostEventStreamClient, hostEventStream } from '@/services/hostEventStream';
import { API_BASE, onHostAuthTokenChange } from '@/services/httpBase';

/** Close the bootstrap/subscribe gap and refresh snapshots after every reconnect.
 * Principals without event inspection never request the privileged stream. */
export function useAssemblyRecovery(inspector: boolean, refresh: () => Promise<void>) {
  useEffect(() => {
    const reconcile = () => {
      if (!document.hidden) void refresh();
    };
    // The server installs its subscription before flushing the SSE headers.
    const stream = inspector ? hostEventStream : new HostEventStreamClient(API_BASE + '/ui/stream');
    const stop = stream.onStatus(connected => {
      if (connected) reconcile();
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
  }, [inspector, refresh]);
}
