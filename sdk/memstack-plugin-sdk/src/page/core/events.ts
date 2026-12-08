import { normalizePageError } from './pageError';
import type { RichPageRuntime } from './pageRuntime';

export interface PageNotification {
  readonly type: 'package.event';
  readonly event: string;
  readonly payload: unknown;
  readonly tenant_id: string;
  readonly project_id: string;
  readonly plugin_id: string;
  readonly release_digest: string;
}

const RETRY_DELAYS = [250, 1000, 3000] as const;

function transportFailed(error: unknown): boolean {
  if (!(error instanceof Error) || error.name === 'AbortError') return false;
  const { code, status } = error as Error & { code?: string; status?: number };
  return (
    code === 'package_transport_unavailable' ||
    code === 'package_stream_incomplete' ||
    status === 502 ||
    status === 503 ||
    status === 504
  );
}

function backoff(delay: number, signal: AbortSignal): Promise<void> {
  signal.throwIfAborted();
  return new Promise((resolve, reject) => {
    const abort = () => {
      clearTimeout(timer);
      reject(signal.reason);
    };
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', abort);
      resolve();
    }, delay);
    signal.addEventListener('abort', abort, { once: true });
  });
}

/** Reopen an interrupted read-only stream, allowing its caller to resume a cursor. */
export async function retryPageSubscription<T>(
  signal: AbortSignal,
  open: () => Promise<T>
): Promise<T> {
  for (let attempt = 0; ; attempt++) {
    signal.throwIfAborted();
    try {
      return await open();
    } catch (error) {
      signal.throwIfAborted();
      const failure = normalizePageError(error);
      const delay = RETRY_DELAYS[attempt];
      if (delay === undefined || !transportFailed(failure)) throw failure;
      await backoff(delay, signal);
    }
  }
}

/** Subscribe through a command offered to this signed page. Aborting closes its host stream. */
export async function subscribePageEvent(
  command: string,
  event: string,
  options: {
    readonly signal: AbortSignal;
    readonly onEvent: (value: PageNotification) => void;
    readonly onReady?: () => void;
  }
): Promise<void> {
  const { signal } = options;
  signal.throwIfAborted();
  const runtime: RichPageRuntime | undefined = globalThis.window?.memstack;
  if (!runtime?.subscribeEvent) throw normalizePageError('page_capability_unavailable');
  const subscribe = runtime.subscribeEvent.bind(runtime);
  return retryPageSubscription(signal, async () => {
    let ready = false;
    const reportReady = () => {
      if (ready) return;
      ready = true;
      options.onReady?.();
    };
    await subscribe(command, event, {
      signal,
      onEvent(value) {
        if (signal.aborted || !value || typeof value !== 'object' || !('type' in value)) return;
        if (!('event' in value) || value.event !== event) return;
        if (value.type === 'package.event.ready') {
          reportReady();
          return;
        }
        const frame = value as Partial<PageNotification>;
        if (
          frame.type === 'package.event' &&
          'payload' in frame &&
          typeof frame.plugin_id === 'string' &&
          typeof frame.release_digest === 'string' &&
          typeof frame.tenant_id === 'string' &&
          typeof frame.project_id === 'string'
        ) {
          reportReady();
          options.onEvent(frame as PageNotification);
        }
      },
    });
  });
}
