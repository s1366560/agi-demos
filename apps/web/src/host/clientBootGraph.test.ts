import { afterEach, describe, expect, it, vi } from 'vitest';
import { comboUrls, loadClientEntry, resolveClientEntry } from './clientBootGraph';
import { setHostAuthToken } from '@/services/httpBase';

const rev = 'a'.repeat(64);
const entry = (id: string) => `/api/v1/plugins/${id}/modules/${rev}/ui/client.mjs`;
const legacy = `/api/v1/plugins/demo/assets/ui/client.mjs?rev=${rev}`;
const row = (id: string, external_imports: string[] = []) => ({
  sandbox: true, plugin_id: id, rev, entries: [entry(id)], external_imports, config: { visible: true },
});

describe('authorized module graph', () => {
  afterEach(() => {
    setHostAuthToken(null);
    vi.unstubAllGlobals();
    document.head.querySelectorAll('meta[property="csp-nonce"], script[type="importmap"]')
      .forEach(node => node.remove());
  });

  it.each(['agistack.agent-runtime','agistack.dev-workspace','agistack.rightbar'])(
    'fetches %s only as sandbox data even for an old provider request', async id => {
      const code = 'throw Error("Host must not evaluate a signed client");';
      vi.stubGlobal('fetch', vi.fn().mockResolvedValueOnce(Response.json({plugins:[row(id)]}))
        .mockResolvedValueOnce(new Response(code,{headers:{'content-type':'application/javascript'}})));
      const client = await loadClientEntry(id,entry(id),undefined,undefined,undefined,'provider');
      expect(client.exports).toBeUndefined();
      expect('resources' in client && client.resources.modules[new URL(entry(id),location.origin).href]).toEqual(code);
      expect(document.head.querySelector('script[type="importmap"],link[data-plugin]')).toBeNull();
    });

  it.each([
    { id: 'production', nonce: 'test-nonce' },
    { id: 'development', nonce: '' },
  ])('uses the document nonce for scoped import maps when present in $id', async ({ id, nonce }) => {
    if (nonce) {
      const meta = document.createElement('meta');
      meta.setAttribute('property', 'csp-nonce');
      // Browsers can hide the attribute value while exposing the nonce property.
      Object.defineProperty(meta, 'nonce', { value: nonce });
      document.head.append(meta);
    }
    const plugins = [row(id, ['base']), row('base')];
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({ plugins })));
    await loadClientEntry(id, entry(id), async () => ({}));
    const map = document.head.querySelector<HTMLScriptElement>('script[type="importmap"]');
    expect(map?.nonce).toBe(nonce);
    expect(map?.hasAttribute('nonce')).toBe(Boolean(nonce));
    expect(JSON.parse(map?.textContent ?? '')).toEqual({
      scopes: { [`/api/v1/plugins/${id}/modules/${rev}/`]: { base: entry('base') } },
    });
  });

  it('resolves only exact owner, authorized path and revision, and sorts declared dependencies', () => {
    const plugins = [row('demo', ['react', 'base']), row('base')];
    const plan = resolveClientEntry({ plugins }, 'demo', legacy);
    expect(plan.url).toBe(entry('demo'));
    expect(plan.ordered.map(p => p.plugin_id)).toEqual(['base', 'demo']);
    for (const invalid of [
      legacy.replace('demo', 'other'), legacy.replace('client', 'hidden'),
      legacy.replace(rev, 'b'.repeat(64)), legacy.replace('ui/', '../'),
    ]) expect(() => resolveClientEntry({ plugins }, 'demo', invalid)).toThrow();
    for (const graph of [
      [row('demo', ['missing'])], [row('demo', ['base']), row('base', ['demo'])],
      [{ ...row('demo'), entries: [entry('other')] }], [row('demo'), row('demo')],
    ]) expect(() => resolveClientEntry({plugins: graph}, 'demo', legacy)).toThrow();
  });

  it('splits combo URLs on complete entries at the 3 KiB limit', () => {
    const plugins = Array.from({ length: 90 }, (_, i) => row('demo.' + i));
    const urls = comboUrls(plugins);
    expect(urls.length).toBeGreaterThan(1);
    expect(urls.every(url => url.length <= 3072)).toBe(true);
    expect(urls.flatMap(url => url.split('=')[1].split(','))).toEqual(plugins.map(p => p.plugin_id + '@' + rev));
  });

  it('keeps dependency import maps, entries and combos inside the same UI lease', () => {
    const lease = '9e6f7a23-10a7-4e43-a30e-244c0be645e7';
    const leased = (id: string) => entry(id).replace('/modules/', '/leases/' + lease + '/modules/');
    const plugins = [row('demo', ['base']), row('base')].map(p => ({...p, entries: [leased(p.plugin_id)]}));
    const plan = resolveClientEntry({plugins}, 'demo', leased('demo'), lease);
    expect(plan.url).toBe(leased('demo'));
    expect(Object.values(plan.scopes)).toEqual([{base: leased('base')}]);
    expect(comboUrls([plugins[1]], lease)).toEqual([
      '/api/v1/plugins/leases/' + lease + '/combo.mjs?entries=base@' + rev,
    ]);
    expect(() => resolveClientEntry({plugins}, 'demo', leased('demo'))).toThrow();
    expect(() => resolveClientEntry({plugins}, 'demo', leased('demo').replace(lease, 'other'), lease)).toThrow();
    expect(() => resolveClientEntry({plugins: [plugins[0],row('base')]}, 'demo', leased('demo'), lease)).toThrow();
  });

  it('does not expand a provider binding to another package in its import graph', async () => {
    const plugins = [row('demo',['react','base']),row('base')];
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({plugins})));
    const load = vi.fn().mockResolvedValue({});
    await expect(loadClientEntry('demo',legacy,load,undefined,undefined,'provider'))
      .rejects.toThrow('Plugin UI update required');
    expect(load).not.toHaveBeenCalled();
    expect(document.head.querySelector('script[type="importmap"]')).toBeNull();
  });

  it('collects the authorized dependency tree as sandbox data inside the current lease', async () => {
    const lease_id = '9e6f7a23-10a7-4e43-a30e-244c0be645e7';
    const leased = (id: string) => entry(id).replace('/modules/', '/leases/' + lease_id + '/modules/');
    const absolute = (id: string, file = 'client.mjs') => new URL(file, location.origin + leased(id)).href;
    const plugins = [row('demo', ['base']), row('base', ['theme']), row('theme')]
      .map(p => ({...p, entries:[leased(p.plugin_id)]}));
    const files = new Map([
      [absolute('demo'), 'export * from "base"; import("base");'],
      [absolute('base'), 'import "./chunk.js";'],
      [absolute('base','chunk.js'), 'export const theme = () => import("theme");'],
      [absolute('theme'), 'throw Error("must run only in guest"); export const __agistack_styles = [new URL("./assets/main.12345678.css", import.meta.url).href];'],
      [absolute('theme','assets/main.12345678.css'), '.themed { color: green }'],
    ]);
    const fetch = vi.fn(async (url: string) => new Response(files.get(url), {
      headers:{'content-type':url.endsWith('.css')?'text/css':'text/javascript'},
    }));
    vi.stubGlobal('fetch', fetch);
    const client = await loadClientEntry('demo',leased('demo'),undefined,undefined,{
      lease_id,plugin_id:'demo',entry:leased('demo'),scope:'page',generation:'g',expires_at_ms:Date.now()+60000,
      graph:{plugins},assembly:{active_plugins:['demo','base','theme'],views:[],slots:[],commands:[],settings_sections:[]},
    });
    if (!('resources' in client)) throw Error('Expected isolated resources');
    const {modules,styles} = client.resources;
    expect(modules[absolute('demo')]).toBe('export * from "'+absolute('base')+'"; import("'+absolute('base')+'");');
    expect(modules[absolute('base','chunk.js')]).toContain('import("'+absolute('theme')+'")');
    expect(modules[absolute('theme')]).toContain('must run only in guest');
    expect(styles).toEqual(['.themed { color: green }']);
    expect(fetch.mock.calls.map(([url])=>url)).toEqual([...files.keys()]);
    expect(document.head.querySelector('script[type="importmap"],link[data-plugin]')).toBeNull();
  });

  it('does not lend the importer’s dependencies to another package or its chunks', async () => {
    const plugins = [row('demo',['base','theme']),row('base'),row('theme')];
    const module = (source:string)=>new Response(source,{headers:{'content-type':'text/javascript'}});
    const fetch = vi.fn().mockResolvedValueOnce(Response.json({plugins}))
      .mockResolvedValueOnce(module('import "base";'))
      .mockResolvedValueOnce(module('import "./chunk.js";'))
      .mockResolvedValueOnce(module('import "theme";'));
    vi.stubGlobal('fetch',fetch);
    await expect(loadClientEntry('demo',entry('demo'))).rejects.toThrow('Invalid plugin module import');
    expect(fetch).toHaveBeenCalledTimes(4);
  });

  it('stops before evaluating an incompatible UI or dependency', async () => {
    const load = vi.fn();
    for (const bad of ['demo', 'base']) {
      const plugins = [row('demo', ['base']), row('base')].map(p =>
        p.plugin_id === bad ? { ...p, sandbox: undefined } : p);
      vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({plugins})));
      await expect(loadClientEntry('demo', legacy, load)).rejects.toThrow('Plugin UI update required');
      expect(load).not.toHaveBeenCalled();
    }
  });

  it('cancels before evaluating a module after account changes', async () => {
    const load = vi.fn();
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(Response.json({plugins:[row('demo')]})));
    const request = loadClientEntry('demo', legacy, load);
    setHostAuthToken('new-test-identity');
    await expect(request).rejects.toThrow();
    expect(load).not.toHaveBeenCalled();
  });
});
