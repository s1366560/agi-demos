import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const root = new URL('../../../../', import.meta.url);

function text(relativePath) {
  return readFileSync(new URL(relativePath, root), 'utf8');
}

test('desktop production catalog keeps the host renderer and not deleted business clients', () => {
  const manifest = JSON.parse(text('config/plugin-manifests-v2/memstack-renderer-target-hosts.v2.json'));
  const refs = manifest.modules.map((module) => module.module_ref).sort();
  assert.deepEqual(refs, [
    'builtin://memstack/desktop/renderer-host',
    'builtin://memstack/web/renderer-host',
  ]);
  const profile = text('config/plugin-profiles/memstack-production-target-hosts.v2.yaml');
  const desktopRefs = [...profile.matchAll(/module_ref: (builtin:\/\/memstack\/desktop\/\S+)/gu)]
    .map((match) => match[1]);
  assert.deepEqual([...new Set(desktopRefs)].sort(), [
    'builtin://memstack/desktop/renderer-contribution',
    'builtin://memstack/desktop/renderer-contribution-registry',
    'builtin://memstack/desktop/renderer-feature',
    'builtin://memstack/desktop/renderer-host',
    'builtin://memstack/desktop/renderer-management',
  ]);
  const vite = text('agi-stack/apps/desktop/electron.vite.config.ts');
  const packageHost = text('agi-stack/apps/desktop/tsconfig.package-host.json');
  assert.doesNotMatch(vite, /@business/);
  assert.doesNotMatch(packageHost, /@business/);
  assert.match(packageHost, /src\/packageHost\/main\.tsx/);
  assert.doesNotMatch(packageHost, /fullHost\/main\.tsx/);
});
