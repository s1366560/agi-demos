import { afterEach, describe, expect, it, vi } from 'vitest';
import { setHostAuthToken } from './httpBase';
import { createPluginUiSdk, disposePluginUiSdk } from '@/host/PluginUiSdk';

const { routes } = createPluginUiSdk('demo.plugin', {
  getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
});

afterEach(() => { setHostAuthToken(null); vi.unstubAllGlobals(); });

describe('plugin route streaming', () => {
  it('parses split UTF8, comments, CRLF, multiline SSE, and cancels on early return', async () => {
    const cancel = vi.fn();
    const stream = new ReadableStream({ start(controller) {
      for (const byte of new TextEncoder().encode(': ping\r\n\r\ndata: {\r\ndata: "value":"好"}\r\n\r\n')) {
        controller.enqueue(Uint8Array.of(byte));
      }
    }, cancel });
    const fetch = vi.fn().mockResolvedValue(new Response(stream, { headers: { 'Content-Type': 'text/event-stream' } }));
    vi.stubGlobal('fetch', fetch);
    setHostAuthToken('test-token');
    const result = routes.stream<{ value: string }>('/updates', { topic: 'demo' });
    expect(fetch).not.toHaveBeenCalled();
    for await (const item of result) {
      expect(item.value).toBe('好');
      break;
    }
    expect(fetch).toHaveBeenCalledWith('/api/v1/p/demo.plugin/updates', expect.objectContaining({
      method: 'POST', body: '{"topic":"demo"}', headers: expect.objectContaining({ Authorization: 'Bearer test-token' }),
    }));
    expect(cancel).toHaveBeenCalledOnce();
  });

  it('stops in-flight readers and prevents resubscription when the plugin unloads', async () => {
    const sdk = createPluginUiSdk('demo.plugin', {
      getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    const fetch = vi.fn().mockResolvedValue(new Response(new ReadableStream(), {
      headers: { 'Content-Type': 'text/event-stream' },
    }));
    vi.stubGlobal('fetch', fetch);
    const read = () => sdk.routes.stream('/updates', {})[Symbol.asyncIterator]().next();
    const first = read();
    await new Promise(resolve => setTimeout(resolve));
    disposePluginUiSdk(sdk);
    await expect(first).rejects.toMatchObject({ name: 'AbortError' });
    await expect(read()).rejects.toMatchObject({ name: 'AbortError' });
    expect(fetch).toHaveBeenCalledOnce();
  });

  it('aborts a blocked read and refuses escaped URLs', async () => {
    const cancel = vi.fn();
    const fetch = vi.fn().mockResolvedValue(new Response(new ReadableStream({ cancel }), {
      headers: { 'Content-Type': 'text/event-stream' },
    }));
    vi.stubGlobal('fetch', fetch);
    const request = new AbortController();
    const next = routes.stream('/updates', {}, { signal: request.signal })[Symbol.asyncIterator]().next();
    await new Promise(resolve => setTimeout(resolve));
    request.abort();
    await expect(next).rejects.toMatchObject({ name: 'AbortError' });
    expect(cancel).toHaveBeenCalledOnce();
    await expect(async () => routes.stream('../escape', {})[Symbol.asyncIterator]().next()).rejects.toThrow();
    expect(fetch).toHaveBeenCalledOnce();
  });
});
