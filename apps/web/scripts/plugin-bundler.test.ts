// @vitest-environment node
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, expect, it } from 'vitest';
import { build } from 'vite';
import { pluginPreset } from '@agistack/plugin-bundler';

let tmp: string;
let root: string;
beforeEach(() => {
  tmp = mkdtempSync(join(tmpdir(), 'agi-bundler-'));
  root = join(tmp, 'plugins/demo/ui');
  mkdirSync(join(root, 'src'), { recursive: true });
});
afterEach(() => rmSync(tmp, { force: true, recursive: true }));

function compile(source: string) {
  writeFileSync(join(root, 'src/index.tsx'), source);
  return build({ ...pluginPreset({ pluginId: 'demo', root }), configFile: false, logLevel: 'silent' });
}

it('keeps React and SDK shared and emits scoped, relative styles and lazy chunks', async () => {
  writeFileSync(join(root, 'src/logo.svg'), '<svg xmlns="http://www.w3.org/2000/svg"></svg>');
  writeFileSync(join(root, 'src/slot.css'), '.box {color:var(--fg);background:url("./logo.svg")}');
  writeFileSync(join(root, 'src/lazy.js'), 'export const result = 3;');
  await compile(`
    import { useMemo } from 'react';
    import { usePluginSdk } from '@agistack/plugin-ui-sdk';
    import './slot.css';
    export const lazy = () => import('./lazy');
    export default function Card() { return <span>{useMemo(() => 1, [])}{usePluginSdk().pluginId}</span> }
  `);
  const client = readFileSync(join(root, 'dist/ui/client.mjs'), 'utf8');
  expect(client).toContain('"react/jsx-runtime"');
  expect(client).toContain('"react"');
  expect(client).toContain('"@agistack/plugin-ui-sdk"');
  expect(client).toMatch(/\.\/assets\/lazy\.[\w-]{8}\.mjs/);
  const file = client.match(/\.\/assets\/[\w-]+\.[\w-]{8}\.css/)?.[0];
  const css = readFileSync(join(root, 'dist/ui', file!), 'utf8');
  expect(css).toMatch(/@scope\s*\(\[data-plugin=["']?demo/);
  expect(css).toContain('to (');
  expect(css).toMatch(/logo\.[\w-]{8}\.svg/);
  expect(css).not.toContain('data:image');
});

it.each(['#eee', 'var(--missing,red)', 'rgb(0 0 0)', 'linear-gradient(blue, var(--token))'])(
  'rejects hard-coded style %s', async color => {
    writeFileSync(join(root, 'src/slot.css'), '.x { background:' + color + ' }');
    await expect(compile("import './slot.css';")).rejects.toThrow(/color/i);
  });

it.each(['@/stores/user', 'react-dom/client', '../../../other/ui/view.js'])(
  'rejects forbidden runtime import %s', async reference => {
    mkdirSync(join(tmp, 'plugins/other/ui'), { recursive: true });
    writeFileSync(join(tmp, 'plugins/other/ui/view.js'), 'export default 1');
    await expect(compile('export { default } from ' + JSON.stringify(reference))).rejects.toThrow(/forbidden/i);
  });
