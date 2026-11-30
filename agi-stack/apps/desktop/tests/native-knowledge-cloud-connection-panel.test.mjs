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

test('native knowledge connection UI is not compiled into the desktop host', () => {
  absent('agi-stack/apps/desktop/src/features/project-knowledge/NativeKnowledgeCloudConnectionPanel.tsx');
  present('plugins/business/knowledge/ui/signed/MemoriesPage.tsx');
  const packageHost = readFileSync(
    new URL('agi-stack/apps/desktop/tsconfig.package-host.json', repo),
    'utf8',
  );
  assert.doesNotMatch(packageHost, /@business/);
  assert.match(packageHost, /src\/packageHost\/main\.tsx/);
});
