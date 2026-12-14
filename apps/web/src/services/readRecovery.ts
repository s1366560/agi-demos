// Explicitly recognized observation routes only. Even a GET can start work.
const observation = /^\/api\/v1\/(?:ui\/assembly|auth\/me|p\/agistack\.(?:bot|agent-runtime)\/(?:operations\/[a-z0-9_-]+|sessions\/[^/?]+(?:\/events)?))$/i;
const pause = (ms: number, signal?: AbortSignal | null) => new Promise<void>((resolve,reject) => {
  const stop = () => { clearTimeout(timer); done(); };
  const done = () => {
    window.removeEventListener('online',stop);
    signal?.removeEventListener('abort',stop);
    if (signal?.aborted) reject(signal.reason);
    else resolve();
  };
  const timer = setTimeout(done, ms);
  signal?.addEventListener('abort',stop,{once:true});
  window.addEventListener('online',stop,{once:true});
  if (signal?.aborted) stop();
});

export async function fetchObservation(url: string, init: RequestInit, valid: () => boolean): Promise<Response> {
  if ((init.method ?? 'GET').toUpperCase() !== 'GET' || !observation.test(url.split('?')[0])) {
    return fetch(url,init);
  }
  for (let i = 0;;i++) {
    if (!valid()) throw new DOMException('Account changed','AbortError');
    let delay = 1000 * 2 ** i * (0.8 + Math.random() * 0.4);
    try {
      const response = await fetch(url,init);
      if (i === 3 || ![429,502,503,504].includes(response.status)) return response;
      const retry = response.headers?.get?.('retry-after');
      if (retry) {
        const wait = /^\d+$/.test(retry) ? Number(retry)*1000 : Date.parse(retry)-Date.now();
        if (!Number.isFinite(wait) || wait > 30000) return response;
        delay = Math.max(delay,wait);
      }
      void response.body?.cancel().catch(() => {});
      // A network transition may wake a disconnected read, never shorten a server hold.
      if (retry) { await new Promise(resolve => setTimeout(resolve,delay)); continue; }
    } catch (e) {
      if (i === 3 || init.signal?.aborted || !(e instanceof TypeError)) throw e;
    }
    await pause(delay,init.signal);
  }
}
