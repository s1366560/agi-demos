// @vitest-environment node
import { cpSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'smol-toml';
import { expect, it } from 'vitest';
import { buildPlugin, checkSignatures } from '../build.mjs';

const root = fileURLToPath(new URL('../example', import.meta.url));
const source = readFileSync(join(root, 'backend/src/index.ts'), 'utf8');
const toml = readFileSync(join(root, 'agistack-plugin.toml'), 'utf8');

it('supports Schema 2.2 QuickJS sources without accepting Wasm process options', () => {
  const manifest = { ...parse(toml), schema_version: '2.2' };
  expect(() => checkSignatures(source, manifest)).not.toThrow();
  for (const field of ['execution = "process"', 'activation = "on_request"']) {
    const unsupported = parse(toml.replace('[runtime]', `[runtime]\n${field}`));
    expect(() => checkSignatures(source, unsupported)).toThrow('wasm_module');
  }
});

it('emits a self-contained QuickJS function body and preserves declared permissions', async () => {
  const output = mkdtempSync(join(tmpdir(), 'agistack-sdk-'));
  try {
    await buildPlugin(root, output);
    const manifest = JSON.parse(readFileSync(join(output, 'agistack-plugin.json'), 'utf8'));
    expect(manifest).toEqual(parse(toml));
    const code = readFileSync(join(output, manifest.runtime.entry), 'utf8');
    const run = new Function('host', code + '\nreturn handleTool("sdk_echo", { text:"Hi" }, { prefix:"> " });');
    expect(await run(undefined)).toEqual({ message: '> Hi' });
    const bound = new Function('host', code + '\nreturn { activate, handleTool, onConfigChange, dispose };')(undefined);
    await bound.activate(undefined, { prefix: 'a' });
    expect(bound.handleTool('sdk_echo', { text: 'b' }, {})).toEqual({ message: 'ab' });
    await bound.onConfigChange({ prefix: 'c' });
    expect(bound.handleTool('sdk_echo', { text: 'b' }, {})).toEqual({ message: 'cb' });
    await bound.dispose();
    expect(code).not.toContain(root);
    expect(code).not.toMatch(/\brequire\(|\bimport\(/);
  } finally {
    rmSync(output, { recursive: true, force: true });
  }
});

it.each([
  ['tools', source.replace('sdk_echo(', 'rogue(')],
  ['routes', source.replace('POST /echo', 'GET /echo')],
  ['handles', source.replace('example.last', 'other.topic')],
  ['subscribes', source.replace('handles:', 'subscribes:')],
  ['intercepts', source.replace('handles:', 'intercepts:')],
  ['dynamic', source.replace('sdk_echo(', '[name](')],
  ['spread', source.replace('sdk_echo(', '...extra, sdk_echo(')],
  ['duplicate', source.replace('sdk_echo(', 'sdk_echo() {}, sdk_echo(')],
])('rejects %s signature drift without executing plugin code', (_reason, altered) => {
  expect(() => checkSignatures(altered, parse(toml))).toThrow();
});

it.each([
  ['route:register:/echo', toml.replace('"route:register:/echo",', '')],
  ['event:handle:tools.invoke.sdk_echo', toml.replace('"event:handle:tools.invoke.sdk_echo",', '')],
  ['event:intercept:tools.catalog', toml.replace('"event:intercept:tools.catalog",', '')],
  ['duplicate', toml + '\n[[events.handles]]\ntopic = "example.last"'],
  ['entry', toml.replace('backend/entry.mjs', '../escape.js')],
])('rejects missing or invalid source declarations for %s', (reason, input) => {
  expect(() => checkSignatures(source, parse(input))).toThrow(reason);
});

it('builds a standalone plugin with an explicit SDK path outside the workspace', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'standalone-plugin-'));
  try {
    cpSync(root, dir, { recursive: true });
    const sdkEntry = fileURLToPath(new URL('../src/index.ts', import.meta.url));
    await buildPlugin(dir, join(dir, 'dist'), { sdkEntry });
    const bundle = readFileSync(join(dir, 'dist/backend/entry.mjs'), 'utf8');
    expect(bundle).toContain('handleRoute');
    expect(bundle).not.toContain(sdkEntry);
    expect(bundle).not.toContain(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
