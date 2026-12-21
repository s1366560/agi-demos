import { afterEach, describe, expect, it, vi } from 'vitest';

import { hostApiClient } from '@/services/hostApiClient';

describe('plugin update requests', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('omits the JSON content type when updating all plugins or one plugin without options', async () => {
    const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal('fetch', fetchMock);

    await hostApiClient.applyPluginUpdates();
    await hostApiClient.updatePlugin('agistack.bot');

    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      '/api/v1/plugins/updates/apply',
      '/api/v1/plugins/agistack.bot/update',
    ]);
    for (const [, init] of fetchMock.mock.calls) {
      expect(init?.method).toBe('POST');
      expect(init?.body).toBeUndefined();
      expect(new Headers(init?.headers).has('content-type')).toBe(false);
    }
  });

  it.each([{ ids: [] }, { ids: ['agistack.bot'] }])(
    'preserves an explicit plugin selection of $ids as JSON',
    async ({ ids }) => {
      const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(Response.json([]));
      vi.stubGlobal('fetch', fetchMock);

      await hostApiClient.applyPluginUpdates(ids);

      const [, init] = fetchMock.mock.calls[0]!;
      expect(new Headers(init?.headers).get('content-type')).toBe('application/json');
      expect(init?.body).toBe(JSON.stringify({ plugin_ids: ids }));
    },
  );
});
