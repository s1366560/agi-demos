// @vitest-environment node
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { build, type Plugin } from 'vite';
import { afterEach, beforeEach, expect, it } from 'vitest';
import { createVitest } from 'vitest/node';
import { pluginBoundaries, workspaceTestFiles } from './plugin-workspace';

let repo: string;
let web: string;

function file(name: string, source: string) {
  const filename = path.join(repo, name);
  mkdirSync(path.dirname(filename), { recursive: true });
  writeFileSync(filename, source);
}

function linkPackage(directory: string, name: string, target: string) {
  const link = path.join(repo, directory, 'node_modules', name);
  mkdirSync(path.dirname(link), { recursive: true });
  symlinkSync(path.join(repo, target), link, 'dir');
}

beforeEach(() => {
  repo = realpathSync(mkdtempSync(path.join(tmpdir(), 'agistack-web-')));
  web = path.join(repo, 'apps/web');
  file('apps/web/package.json', '{"name":"@agistack/web"}');
  file('apps/web/index.html', '<script type="module" src="/src/main.ts"></script>');
  file('apps/web/src/main.ts', 'import "@/private";');
  file('apps/web/src/private.ts', 'export const secret = 1;');
  file('plugins/agistack.writer/ui/package.json', '{"name":"@fixture/writer"}');
  file('plugins/agistack.writer/ui/tsconfig.json',
    '{"compilerOptions":{"paths":{"#private/*":["../../../apps/web/src/*"]}}}');
  file('plugins/agistack.reader/ui/package.json', '{"name":"@fixture/reader"}');
  file('plugins/agistack.reader/ui/src/store.ts', 'export const privateStore = {};');
  file('plugins/agistack.reader/contracts/package.json', '{"name":"@fixture/contracts"}');
});

afterEach(() => rmSync(repo, { recursive: true, force: true }));

function buildFixture(extraPlugins: Plugin[] = []) {
  return build({
    root: web,
    configFile: false,
    plugins: [pluginBoundaries(repo), ...extraPlugins],
    resolve: { alias: { '@': path.join(web, 'src'), 'host-internals': path.join(web, 'src') } },
    logLevel: 'silent',
    build: { write: false },
  });
}

it.each([
  'import type { Secret } from "@/services/httpBase";',
  'export * from "../../../../apps/web/src/private";',
  'const call = () => import(`@/stores/store`);',
  'import "@agistack/web/src/components/Chat";',
  'import "#private/private";',
  'import "host-internals/private";',
  'import.meta.glob(["./*.tsx", "../../../../apps/web/src/*.ts"]);',
  'import "file:///repo/apps/web/src/main.ts";',
  'export { privateStore } from "../../../agistack.reader/ui/src/store";',
  'const other = () => import("@fixture/reader");',
  'const other = require("@fixture/reader/src/store");',
  'type User = import("@fixture/reader").User;',
  'const lazy = (file: string) => import(file);',
])('blocks unregistered plugin code in the web build: %s', async (source) => {
  file('plugins/agistack.writer/ui/src/entry.ts', source);
  await expect(buildFixture()).rejects.toThrow(/agistack.writer\/ui\/src\/entry.ts:1/);
});

it.each(['dependencies', 'peerDependencies', 'devDependencies'])(
  'rejects a private plugin dependency in %s before an import is added', async field => {
    file('plugins/agistack.writer/ui/package.json', JSON.stringify({
      name: '@fixture/writer', [field]: { '@fixture/reader': 'workspace:*' },
    }));
    await expect(buildFixture()).rejects.toThrow(/forbidden plugin dependency "@fixture\/reader"/);
  },
);

it('checks workspace package symlinks and joint tests', async () => {
  file('plugins/agistack.writer/tests/demo.test.ts', 'import "./linked/private";');
  symlinkSync(path.join(web, 'src'), path.join(repo, 'plugins/agistack.writer/tests/linked'), 'dir');
  await expect(buildFixture()).rejects.toThrow(/agistack.writer\/tests\/demo.test.ts:1/);
});

it('audits standalone Node tests without resolving their builtins for the browser', async () => {
  file('plugins/agistack.writer/tests/guest.mjs', 'import "node:test"; import "node:fs/promises";');
  const requests: string[] = [];
  await buildFixture([{
    name: 'capture-builtin-requests',
    enforce: 'pre',
    resolveId(id) {
      if (id.startsWith('node:')) requests.push(id);
    },
  }]);
  expect(requests).toEqual([]);
});

it('allows web aliases, local code, public SDKs and sibling contract packages', async () => {
  file('apps/web/src/main.ts', 'import "@/private"; void import("@fixture/writer");');
  file('plugins/agistack.writer/ui/package.json',
    '{"name":"@fixture/writer","exports":"./src/entry.tsx"}');
  file('plugins/agistack.reader/contracts/package.json',
    '{"name":"@fixture/contracts","types":"./index.d.ts"}');
  file('plugins/agistack.reader/contracts/index.d.ts', 'export type User = string;');
  file('packages/plugin-ui-sdk/package.json', '{"name":"@agistack/plugin-ui-sdk","exports":"./index.ts"}');
  file('packages/plugin-ui-sdk/index.ts', 'export const usePluginSdk = () => null;');
  linkPackage('apps/web', '@fixture/writer', 'plugins/agistack.writer/ui');
  linkPackage('plugins/agistack.writer/ui', '@fixture/contracts', 'plugins/agistack.reader/contracts');
  linkPackage('plugins/agistack.writer/ui', '@agistack/plugin-ui-sdk', 'packages/plugin-ui-sdk');
  file('plugins/agistack.writer/ui/src/entry.tsx', [
    'import type { User } from "@fixture/contracts";',
    'import { usePluginSdk } from "@agistack/plugin-ui-sdk";',
    'export const lazy = () => import("./view");',
    'export function getUser(): User | null { return usePluginSdk(); }',
    '// import "@/components/Private";',
  ].join('\n'));
  file('plugins/agistack.writer/ui/src/view.tsx', 'export default () => <div />;');
  await expect(buildFixture()).resolves.toBeDefined();
});

it('discovers unit and joint tests outside the SPA without collecting build artifacts', async () => {
  const tests = [
    'apps/web/src/app.spec.tsx',
    'packages/plugin-sdk/src/define.test.ts',
    'plugins/agistack.writer/ui/src/view.test.tsx',
    'plugins/agistack.writer/tests/joint.test.mjs',
    'plugins/agistack.reader/backend/src/plugin.spec.js',
    'plugins/agistack.reader/contracts/event.test.ts',
  ];
  for (const name of tests) file(name, 'test("discovered", () => {});');
  file('plugins/agistack.reader/ui/dist/view.test.js', 'throw new Error();');
  file('plugins/agistack.reader/ui/node_modules/a/dep.test.js', 'throw new Error();');
  const runner = await createVitest('test', { root: web, config: false, ...workspaceTestFiles(repo) });
  try {
    const found = await runner.globTestSpecifications();
    expect(found.map((spec) => path.relative(repo, spec.moduleId)).sort()).toEqual(tests.sort());
  } finally {
    await runner.close();
  }
});
