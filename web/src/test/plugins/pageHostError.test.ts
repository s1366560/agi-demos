import { runInNewContext } from 'node:vm';
import { describe, expect, it, vi } from 'vitest';
import guestSource from '../../../../agi-stack/packages/plugin-slots/src/richPageGuest.js?raw';
import { readPackageCommandStream } from '../../../../agi-stack/packages/plugin-slots/src/packageCommandStream';
import { pageErrorReply } from '../../../../agi-stack/packages/plugin-slots/src/packagePageError';
import { isPageHostError, normalizePageError } from '../../../../sdk/memstack-plugin-sdk/src/page/core/pageError';
import type { RichPageRuntime } from '../../../../sdk/memstack-plugin-sdk/src/page/core/pageRuntime';

function pageGuest() {
  const win = {} as { memstack: RichPageRuntime };
  const postMessage = vi.fn();
  const port = { onmessage: (_event: { data: unknown }) => {}, postMessage };
  class Channel {
    port1 = port;
    port2 = {};
  }
  let count = 0;
  runInNewContext(guestSource, {
    window: win, Error, DOMException,
    document: { getElementById: () => null },
    parent: { postMessage() {} }, addEventListener() {}, MessageChannel: Channel,
    crypto: { randomUUID: () => String(++count) },
  });
  const receive = (data: unknown) => port.onmessage({ data });
  const ready = () => {
    receive({ type: 'hello', protocol: 'memstack.page.handshake/1', versions: [1], capabilities: ['invoke'] });
    receive({ type: 'ready' });
  };
  return { page: win.memstack, receive, postMessage, ready };
}

describe('signed page errors and cancellation', () => {
  it('delivers the stream failure status and code without copying arbitrary fields', async () => {
    const stream = new Response(JSON.stringify({
      type: 'error', code: 'forbidden', detail: 'Access has changed', status: 403, debug: 'private',
    }) + '\n', { headers: { 'Content-Type': 'application/x-ndjson' } });
    const failure = await readPackageCommandStream(stream, vi.fn()).catch(pageErrorReply);
    expect(failure).toEqual({ type: 'error', error: 'Access has changed', code: 'forbidden', status: 403 });
    const guest = pageGuest();
    guest.ready();
    const call = guest.page.invoke('read');
    guest.receive({ id: '1', ...(failure as object) });
    const error = await call.catch(normalizePageError);
    expect(isPageHostError(error)).toBe(true);
    expect(error).toMatchObject({ message: 'Access has changed', code: 'forbidden', status: 403 });
  });

  it.each([
    ['page_release_retired', 'page_release_retired'],
    ['The server is busy', 'page_request_failed'],
  ])('preserves a legacy error message %s', async (message, code) => {
    const guest = pageGuest();
    guest.ready();
    const call = guest.page.invoke('read');
    guest.receive({ type: 'error', id: '1', error: message });
    await expect(call).rejects.toMatchObject({ message, code });
    expect(normalizePageError(new Error(message))).toMatchObject({ message, code });
  });

  it('drops calls aborted during startup and keeps native AbortError for active requests', async () => {
    const guest = pageGuest();
    const queued = new AbortController();
    const early = guest.page.invoke('read', {}, { signal: queued.signal });
    queued.abort();
    await expect(early).rejects.toMatchObject({ name: 'AbortError' });
    guest.ready();
    expect(guest.postMessage).not.toHaveBeenCalled();
    const active = new AbortController();
    const call = guest.page.invoke('read', {}, { signal: active.signal });
    active.abort();
    await expect(call).rejects.toMatchObject({ name: 'AbortError' });
    expect(guest.postMessage).toHaveBeenLastCalledWith({ id: '2', method: 'cancel' });
    const hostAbort = guest.page.invoke('read');
    guest.receive({ id: '3', ...pageErrorReply(new DOMException('Aborted', 'AbortError')) });
    await expect(hostAbort).rejects.toMatchObject({ name: 'AbortError', message: 'Aborted' });
  });
});
