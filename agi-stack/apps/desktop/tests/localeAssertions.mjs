import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const locales = ['en-US', 'zh-CN'];
export const desktopLocale = Object.fromEntries(locales.map((locale) => [
  locale,
  JSON.parse(readFileSync(new URL(`../src/locales/${locale}.json`, import.meta.url), 'utf8')),
]));

export function assertDesktopLocaleKey(key) {
  for (const locale of locales) {
    assert.ok(Object.hasOwn(desktopLocale[locale], key), `${locale} must define ${key}`);
    const value = desktopLocale[locale][key];
    assert.equal(typeof value, 'string', `${locale} ${key} must be text`);
    assert.ok(value.trim(), `${locale} ${key} must not be empty`);
  }
}
