import { runInNewContext } from 'node:vm';
import guestSource from '../../../../agi-stack/packages/plugin-slots/src/richPageGuest.js?raw';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  approvedPageDeviceTools,
  devicePageCall,
} from '../../../../agi-stack/apps/desktop/src/packageHost/device';

const digest = 'sha256:' + 'a'.repeat(64);
const owner = { tenant: 'tenant', project: 'project', user: 'user' };
const active = {
  reference: { bundle_id: 'notes', digest: digest.slice(7) },
  tools: ['read'],
  grant_status: 'approved',
  generation_id: 'current',
  grant_id: 'grant',
};

describe('native signed-page device access', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('only offers tools for the current principal, digest, generation and approved grant', async () => {
    const catalog = {
      installations: [{ ...active }],
      user_id: owner.user,
      generation_id: 'current',
    };
    const invoke = vi.fn().mockResolvedValue(catalog);
    vi.stubGlobal('__MEMSTACK_DESKTOP__', { runtime: 'electron', core: { invoke } });
    const read = (release = digest, principal = owner.user) =>
      approvedPageDeviceTools(
        owner.tenant,
        owner.project,
        'notes',
        release,
        principal,
        new AbortController().signal
      );
    expect(await read()).toEqual(['read']);
    expect(await read('sha256:' + 'b'.repeat(64))).toEqual([]);
    expect(await read(digest, 'other')).toEqual([]);
    catalog.generation_id = 'new';
    expect(await read()).toEqual([]);
    catalog.generation_id = 'current';
    catalog.installations[0]!.grant_status = 'revoked';
    expect(await read()).toEqual([]);
    await expect(
      devicePageCall(
        owner.tenant,
        owner.project
      )({
        pluginId: 'notes',
        digest,
        tool: 'read',
        payload: {},
        signal: new AbortController().signal,
      })
    ).rejects.toThrow('revoked');
    expect(invoke.mock.calls.every(([, args]) => args.input.operation.action === 'list')).toBe(
      true
    );
  });
});

it('reports no capabilities before hello but still queues a startup context read', async () => {
  const win = {} as {
    memstack: { hasCapability(name: string): boolean; getContext(): Promise<unknown> };
  };
  const posted: { id: string; method: string }[] = [];
  const port = {
    onmessage: (_event: { data: unknown }) => {},
    postMessage: (value: { id: string; method: string }) => posted.push(value),
  };
  class Channel {
    port1 = port;
    port2 = {};
  }
  runInNewContext(guestSource, {
    window: win,
    document: { getElementById: () => null },
    parent: { postMessage() {} },
    addEventListener() {},
    MessageChannel: Channel,
    crypto: { randomUUID: () => 'initial-read' },
  });
  expect(win.memstack.hasCapability('device')).toBe(false);
  expect(win.memstack.hasCapability('scope')).toBe(false);
  const context = win.memstack.getContext();
  expect(posted).toEqual([]);
  port.onmessage({
    data: {
      type: 'hello',
      protocol: 'memstack.page.handshake/1',
      versions: [1],
      capabilities: ['scope'],
    },
  });
  port.onmessage({ data: { type: 'ready' } });
  expect(win.memstack.hasCapability('scope')).toBe(true);
  expect(win.memstack.hasCapability('device')).toBe(false);
  expect(posted).toEqual([{ id: 'initial-read', method: 'scope' }]);
  port.onmessage({ data: { type: 'result', id: 'initial-read', value: { projectId: 'p' } } });
  await expect(context).resolves.toEqual({ projectId: 'p' });
});
