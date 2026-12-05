import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { test } from 'node:test';

const require = createRequire(import.meta.url);
const { interpolate } = require('/tmp/agistack-desktop-test-dist/src/i18nContext.js');
const i18nModule = require('/tmp/agistack-desktop-test-dist/src/i18n.js');

const localesDir = join(process.cwd(), 'src', 'locales');
const enUS = JSON.parse(readFileSync(join(localesDir, 'en-US.json'), 'utf8'));
const zhCN = JSON.parse(readFileSync(join(localesDir, 'zh-CN.json'), 'utf8'));

test('desktop locale JSON bundles load cleanly with key parity and non-empty strings', () => {
  const enKeys = Object.keys(enUS).sort();
  const zhKeys = Object.keys(zhCN).sort();
  assert.ok(enKeys.length > 4000, `expected >4000 keys, got ${enKeys.length}`);
  assert.deepEqual(enKeys, zhKeys);

  for (const key of enKeys) {
    assert.equal(typeof enUS[key], 'string', `en-US key ${key} must be string`);
    assert.ok(enUS[key].length > 0, `en-US key ${key} must be non-empty`);
    assert.equal(typeof zhCN[key], 'string', `zh-CN key ${key} must be string`);
    assert.ok(zhCN[key].length > 0, `zh-CN key ${key} must be non-empty`);
  }
});

test('i18n module exports provider/hook and interpolates placeholders', () => {
  assert.equal(typeof i18nModule.I18nProvider, 'function');
  assert.equal(typeof i18nModule.useI18n, 'function');
  assert.equal(
    interpolate(enUS['task.continueInWorkspace'], { workspace: 'repo-a' }),
    'Continue in repo-a',
  );
  assert.equal(
    interpolate(zhCN['task.planEditsSubmitted'], { count: 3 }),
    '已提交 3 项经审查的计划修改。',
  );
});
