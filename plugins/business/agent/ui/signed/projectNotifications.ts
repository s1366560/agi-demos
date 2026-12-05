import { subscribePageEvent, type RichPageContext } from '@memstack/agent-page-adapter';

/** Refresh an authoritative project projection when its source changes, with one read in flight. */
export function watchProjectState(
  scope: RichPageContext,
  event: 'agent.project.lifecycle' | 'agent.project.sandbox',
  refresh: (signal: AbortSignal) => Promise<void>,
  onError: (error: unknown) => void
): () => void {
  const controller = new AbortController();
  const { signal } = controller;
  let reading = false;
  let stale = false;
  async function invalidate() {
    stale = true;
    if (reading) return;
    reading = true;
    try {
      while (stale && !signal.aborted) {
        stale = false;
        await refresh(signal);
      }
    } catch (error) {
      if (!signal.aborted) onError(error);
    } finally {
      reading = false;
    }
  }
  if (scope.commands.includes('chat-socket')) {
    void subscribePageEvent('chat-socket', event, {
      signal,
      onReady: () => {
        void invalidate();
      },
      onEvent: () => {
        void invalidate();
      },
    }).catch((error: unknown) => {
      if (!signal.aborted) onError(error);
    });
  }
  void invalidate();
  return () => controller.abort();
}
