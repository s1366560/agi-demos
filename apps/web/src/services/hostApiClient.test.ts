import { afterEach, describe, expect, it, vi } from 'vitest';

import { hostApiClient } from '@/services/hostApiClient';
import type { PluginUpdateReviewDto } from '@/generated/PluginUpdateReviewDto';

describe('plugin update requests', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('previews the selected IDs and submits only the reviewed releases', async () => {
    const review: PluginUpdateReviewDto = {
      plugin_id: 'agistack.bot', current_version: '0.2.3', target_version: '0.3.2',
      missing_permissions: ['route:register:/stream'], expected_sha256: 'a'.repeat(64),
      previous_signer_key_id: 'publisher', signer_key_id: 'publisher', review_token: 'b'.repeat(64),
    };
    const fetchMock = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(Response.json([review]))
      .mockResolvedValueOnce(Response.json([]));
    vi.stubGlobal('fetch', fetchMock);

    const controller = new AbortController();
    const rows = await hostApiClient.previewPluginUpdates([review.plugin_id], controller.signal);
    await hostApiClient.applyPluginUpdates({ reviewed_updates: rows });

    expect(fetchMock).toHaveBeenCalledWith('/api/v1/plugins/updates/preview', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ plugin_ids: [review.plugin_id] }), signal: controller.signal,
    }));
    expect(fetchMock).toHaveBeenCalledWith('/api/v1/plugins/updates/apply', expect.objectContaining({
      method: 'POST', body: JSON.stringify({ reviewed_updates: [review] }),
    }));
  });

  it('reads and approves the exact rollback revision, with no body for an unchanged rollback', async () => {
    const review: PluginUpdateReviewDto = {
      plugin_id: 'demo/example', current_version: '1.2.0', target_version: '1.0.0',
      missing_permissions: ['event:handle:tools.invoke.load_skill'], expected_sha256: 'e'.repeat(64),
      previous_signer_key_id: 'old', signer_key_id: 'new', review_token: 'b'.repeat(64),
    };
    const fetchMock = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(Response.json(review))
      .mockResolvedValueOnce(Response.json({}))
      .mockResolvedValueOnce(Response.json(null))
      .mockResolvedValueOnce(Response.json({}));
    vi.stubGlobal('fetch', fetchMock);
    const revision = '9007199254740993';
    const controller = new AbortController();
    const row = await hostApiClient.previewPluginRollback(review.plugin_id, revision, controller.signal);
    expect(row).toEqual(review);
    await hostApiClient.rollbackPlugin(review.plugin_id, revision, review);
    expect(await hostApiClient.previewPluginRollback(review.plugin_id, revision)).toBeNull();
    await hostApiClient.rollbackPlugin(review.plugin_id, revision);
    const path = '/api/v1/plugins/demo%2Fexample/rollback/' + revision;
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([path, path, path, path]);
    expect(fetchMock.mock.calls[0][1]).toMatchObject({ method: 'GET', cache: 'no-store', signal: controller.signal });
    expect(fetchMock.mock.calls[1][1]).toMatchObject({ method: 'POST', body: JSON.stringify(review) });
    expect(fetchMock.mock.calls[3][1]?.body).toBeUndefined();
    expect(new Headers(fetchMock.mock.calls[3][1]?.headers).has('content-type')).toBe(false);
  });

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
