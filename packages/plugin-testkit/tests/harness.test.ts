// @vitest-environment node
import { definePlugin, type Json } from '@agistack/plugin-sdk';
import { describe, expect, it, vi } from 'vitest';
import { createPluginTestHarness } from '../src/index';

const tools = ['event:handle:tools.invoke.read', 'event:intercept:tools.catalog'];
const plugin = definePlugin({
  tools: {
    async read(args, config, host) {
      if (args.write) {
        await host.storage.set('test.record', args.write);
        await host.secret.set('token', 'value');
      }
      return [config.enabled ?? false, await host.storage.get('test.record'), await host.secret.get('token')];
    },
  },
});

describe('scoped guest harness', () => {
  it('denies undeclared actions at registration and rechecks current grants before use', async () => {
    const harness = createPluginTestHarness(plugin);
    await expect(harness.callTool('read')).rejects.toThrow('event:handle:tools.invoke.read');
    harness.setPermissions(tools);
    await expect(harness.callTool('read')).rejects.toThrow('storage:kv:self');
    harness.setPermissions([...tools, 'storage:kv:self']);
    await expect(harness.callTool('read')).rejects.toThrow('secret:self');
    expect(harness.audit.some(({ granted }) => !granted)).toBe(true);
  });

  it('isolates KV and Vault per harness and never logs values', async () => {
    const permissions = [...tools, 'storage:kv:self', 'secret:self'];
    const a = createPluginTestHarness(plugin, { config: { enabled: true }, permissions });
    const b = createPluginTestHarness(plugin, { permissions });
    const input = { n: 3 };
    await a.callTool('read', { write: input });
    input.n = 4;
    expect(await a.callTool('read')).toEqual([true, { n: 3 }, 'value']);
    expect(await b.callTool('read')).toEqual([false, null, null]);
    expect(JSON.stringify(a.audit)).not.toContain('value');
  });

  it('binds lifecycle callbacks once, enforces wildcard permissions and closes retained handles', async () => {
    const calls: string[] = [];
    const lifecycle = definePlugin({
      activate(_host, config) { calls.push('start ' + config.n); },
      onConfigChange(config) { calls.push('change ' + config.n); },
      dispose() { calls.push('end'); },
      events: { handles: {
        'test.get'(_event, config, host) { return host.events.request('example.add', config.n); },
      } },
    });
    const h = createPluginTestHarness(lifecycle, {
      config: { n: 1 }, permissions: ['event:handle:test.*', 'event:request:example.*'],
    });
    h.onRequest('example.add', payload => Number(payload) + 1);
    expect(await h.request('test.get')).toBe(2);
    await h.setConfig({ n: 7 });
    expect(await h.request('test.get')).toBe(8);
    await h.dispose();
    await h.dispose();
    await expect(h.request('test.get')).rejects.toThrow('disposed');
    expect(calls).toEqual(['start 1', 'change 7', 'end']);
  });

  it('applies ordered interceptors, validates short-circuit and preserves the terminal', async () => {
    const intercept = definePlugin({ events: { intercepts: {
      test(e): Json { return e.payload === 0 ? { short_circuit: true, result: 42 } : { payload: Number(e.payload) + 1 }; },
    } } });
    const h = createPluginTestHarness(intercept, { permissions: ['event:intercept:test'] });
    const terminal = vi.fn(n => n * 10);
    h.useInterceptor('test', 10, n => Number(n) + 2);
    expect(await h.intercept('test', 1, terminal)).toBe(40);
    await expect(h.intercept('test', 0, terminal)).rejects.toThrow('short_circuit');
    const allowed = createPluginTestHarness(intercept, {
      permissions: ['event:intercept:test'], intercepts: { test: { short_circuit: true } },
    });
    expect(await allowed.intercept('test', 0, terminal)).toBe(42);
    expect(terminal).toHaveBeenCalledTimes(1);
  });
});

it('authorizes the declared route pattern, handles subscription delivery and protects retained ports', async () => {
  const payloads: Json[] = [];
  const callback = vi.fn();
  let retained: (() => Promise<Json>) | undefined;
  const h = createPluginTestHarness(definePlugin({
    routes: {
      async 'POST /items/{item}'(req, _, host) {
        await host.storage.set(req.params.item, req.body);
        retained = () => host.storage.get(req.params.item);
        return { status: 200, body: await host.events.publish('items.saved', req.body) };
      },
    },
    events: { subscribes: { 'items.*'(e) { payloads.push(e.payload); } } },
  }), { permissions: ['event:subscribe:items.*', 'route:register:/items/{item}', 'event:publish:items.*', 'storage:kv:self'] });
  h.subscribe('items.*', callback);
  const result = await h.callRoute({
    method: 'POST', path: '/items/123', params: { item: '123' }, query: {}, headers: {}, body: 'data',
  });
  expect(result).toEqual({ status: 200, body: { delivered: 1 } });
  expect(callback).toHaveBeenCalledWith('data');
  await h.emit('items.saved', 'saved');
  expect(payloads).toEqual(['saved']);
  expect(await retained!()).toBe('data');
  await h.dispose();
  await expect(retained!()).rejects.toThrow('disposed');
});
