import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { test } from 'node:test';

const repo = new URL('../../../../', import.meta.url);

function absent(relativePath) {
  assert.equal(existsSync(new URL(relativePath, repo)), false, relativePath);
}

function present(relativePath) {
  assert.equal(existsSync(new URL(relativePath, repo)), true, relativePath);
}

test('desktop generation uses the slot host context instead of the removed hook', () => {
  absent('agi-stack/apps/desktop/src/plugins/useDesktopPluginGenerationV2.ts');
  absent('agi-stack/apps/desktop/src/plugins/DesktopRendererGenerationHostV2.tsx');
  present('agi-stack/apps/desktop/src/plugins/desktopRendererGenerationContextV2.tsx');
  const packageHost = readFileSync(
    new URL('agi-stack/apps/desktop/tsconfig.package-host.json', repo),
    'utf8',
  );
  assert.doesNotMatch(packageHost, /@business/);
  assert.match(packageHost, /src\/packageHost\/main\.tsx/);
});
