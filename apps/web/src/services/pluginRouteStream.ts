import { onHostAuthTokenChange, requestPluginEventSource, requestPluginStream } from './httpBase';

async function* readSseResponse<T>(
  open: (signal: AbortSignal) => Promise<Response>,
  signal?: AbortSignal,
): AsyncGenerator<T> {
  const controller = new AbortController();
  signal?.throwIfAborted();
  const abort = () => controller.abort();
  signal?.addEventListener('abort', abort, { once: true });
  const unsubscribe = onHostAuthTokenChange(abort);
  let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
  const cancel = () => { void reader?.cancel().catch(() => {}); };
  controller.signal.addEventListener('abort', cancel);
  try {
    const response = await open(controller.signal);
    reader = response.body?.getReader();
    if (!reader || response.headers.get('content-type')?.split(';')[0].trim().toLowerCase() !== 'text/event-stream') {
      throw new Error('Expected an SSE response');
    }
    const decoder = new TextDecoder();
    let buffer = '';
    let data = '';
    while (true) {
      controller.signal.throwIfAborted();
      const { done, value } = await reader.read();
      controller.signal.throwIfAborted();
      buffer += decoder.decode(value, { stream: !done });
      let start = 0;
      for (let i = 0; i < buffer.length; i++) {
        const ch = buffer[i];
        if (ch !== '\n' && ch !== '\r') continue;
        if (ch === '\r' && !done && i + 1 === buffer.length) break;
        const line = buffer.slice(start, i);
        if (ch === '\r' && buffer[i + 1] === '\n') i++;
        start = i + 1;
        if (line === '' && data) {
          controller.signal.throwIfAborted();
          yield JSON.parse(data) as T;
          data = '';
        } else if (line.startsWith('data:') || line === 'data') {
          data += line.slice(5).replace(/^ /, '') + '\n';
        }
        if (data.length > 4_194_304) throw new Error('SSE event too large');
      }
      buffer = buffer.slice(start);
      if (buffer.length > 4_194_304) throw new Error('SSE line too large');
      if (done) return;
    }
  } finally {
    unsubscribe();
    signal?.removeEventListener('abort', abort);
    controller.signal.removeEventListener('abort', cancel);
    controller.abort();
    await reader?.cancel().catch(() => {});
    reader?.releaseLock();
  }
}

/** Read a scoped POST SSE response lazily. Do not retry POSTs or replay across accounts. */
export function pluginRouteStream<T>(
  pluginId: string, path: string, body: unknown, signal?: AbortSignal, generation?: string, lease?: string,
): AsyncGenerator<T> {
  return readSseResponse<T>(
    (innerSignal) => requestPluginStream(pluginId, path, body, innerSignal, generation, lease),
    signal,
  );
}

/** Open an authenticated GET SSE EventSource stream scoped to a plugin route. */
export function pluginRouteEventSource<T>(
  pluginId: string,
  path: string,
  options?: { signal?: AbortSignal; lastEventId?: string },
  generation?: string,
  lease?: string,
): AsyncGenerator<T> {
  return readSseResponse<T>(
    (innerSignal) => requestPluginEventSource(pluginId, path, innerSignal, generation, options?.lastEventId, lease),
    options?.signal,
  );
}
