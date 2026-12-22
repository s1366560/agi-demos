import { afterEach, describe, expect, it, vi } from 'vitest';
import { frameResources } from './resources';

const path = '/api/v1/plugins/demo/leases/9e6f7a23-10a7-4e43-a30e-244c0be645e7/modules/' +
  'a'.repeat(64) + '/ui/client.mjs';
const entry = new URL(path, location.origin).href;
const asset = (name: string) => new URL(name, entry).href;
const controller = () => new AbortController();
const response = (source: string, type = 'application/javascript; charset=utf-8') =>
  new Response(source, { headers: { 'content-type': type } });

afterEach(() => vi.unstubAllGlobals());

describe('sandbox module resources', () => {
  it('reads a leased cyclic graph once without running any plugin code in the host', async () => {
    const echo = asset('assets/echo.87654321.mjs');
    const sibling = asset('helper.js');
    const css = asset('assets/panel.12-4a_78.css');
    const worker = 'export const url = import.meta.url;';
    const main = [
      'import React from "react"; import "@agistack/plugin-ui-sdk";',
      'export { helper } from "./helper.js";',
      'throw Error("must never run in host");',
      'const literal = "import(untrusted)"; // import "untrusted"',
      'import("./assets/echo.87654321.mjs");',
      'export const __agistack_styles = [new URL("./assets/panel.12-4a_78.css",import.meta.url).href];',
    ].join('\n');
    const files = new Map([
      [entry, response(main)],
      [sibling, response('import "./client.mjs"; import("./assets/echo.87654321.mjs");', 'text/javascript')],
      [echo, response(worker)],
      [css, response('.note {color:red}', 'text/css')],
    ]);
    const fetch = vi.fn(async (url: string) => files.get(url));
    vi.stubGlobal('fetch', fetch);
    const { signal } = controller();
    const { modules, styles } = await frameResources(path, signal);
    expect(Object.keys(modules).sort()).toEqual([entry, sibling, echo].sort());
    expect(modules[entry]).toContain('import React from "react"; import "@agistack/plugin-ui-sdk";');
    expect(modules[entry]).toContain('from "' + sibling + '"');
    expect(modules[entry]).toContain('import("' + echo + '")');
    expect(modules[entry]).toContain('const literal = "import(untrusted)"; // import "untrusted"');
    expect(modules[entry]).not.toContain('import.meta.url');
    expect(modules[echo]).toBe(worker);
    expect(modules[sibling]).toContain('import "' + entry + '"');
    expect(styles).toEqual(['.note {color:red}']);
    expect(fetch).toHaveBeenCalledTimes(4);
    for (const url of files.keys()) {
      expect(fetch).toHaveBeenCalledWith(url, expect.objectContaining({
        credentials: 'same-origin', redirect: 'error', signal,
      }));
    }
  });

  it.each([
    'import "https://other.test/unsafe.js";',
    'import "/api/v1/plugins/demo/assets/client.mjs";',
    'import("../client.mjs");',
    'export * from "./assets/../../other/client.mjs";',
    'import "./%2e%2e/client.mjs";',
    'import "./ok.js?again";',
    'import "other-plugin";',
    'import(name);',
    'export const __agistack_styles = [new URL("../abc.12345678.css",import.meta.url).href];',
    'export const __agistack_styles = [getStyles()];',
  ])('rejects an unapproved dependency before fetching it in %s', async source => {
    const fetch = vi.fn().mockResolvedValue(response(source));
    vi.stubGlobal('fetch', fetch);
    await expect(frameResources(entry, controller().signal)).rejects.toThrow();
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it('does not send credentialed requests to a foreign origin or after cancellation', async () => {
    const request = controller();
    const fetch = vi.fn();
    vi.stubGlobal('fetch', fetch);
    await expect(frameResources('https://other.test/client.mjs', request.signal)).rejects.toThrow();
    request.abort();
    await expect(frameResources(entry, request.signal)).rejects.toMatchObject({ name: 'AbortError' });
    expect(fetch).not.toHaveBeenCalled();
  });

  it('checks both module and stylesheet response types', async () => {
    const fetch = vi.fn()
      .mockResolvedValueOnce(response('error page', 'text/html'))
      .mockResolvedValueOnce(response('export const __agistack_styles = [new URL("./assets/a.12345678.css",import.meta.url).href];'))
      .mockResolvedValueOnce(response('error page', 'text/html'));
    vi.stubGlobal('fetch', fetch);
    for (let i = 0; i < 2; ++i) {
      await expect(frameResources(entry, controller().signal)).rejects.toThrow();
    }
    expect(fetch).toHaveBeenCalledTimes(3);
  });

  it('bounds both module count and streamed bytes without relying on content-length', async () => {
    const imports = Array.from({ length: 200 }, (_, i) => 'import "./c' + i + '.js";');
    const cancel = vi.fn();
    const stream = new ReadableStream<Uint8Array>({
      pull(c) { c.enqueue(new Uint8Array(1024 * 1024)); }, cancel,
    });
    const fetch = vi.fn()
      .mockResolvedValueOnce(response(imports.join('\n')))
      .mockResolvedValueOnce(new Response(stream, { headers: { 'content-type': 'text/javascript' } }));
    vi.stubGlobal('fetch', fetch);
    await expect(frameResources(entry, controller().signal)).rejects.toThrow();
    expect(fetch).toHaveBeenCalledTimes(1);
    await expect(frameResources(entry, controller().signal)).rejects.toThrow();
    expect(cancel).toHaveBeenCalledOnce();
  });
});
