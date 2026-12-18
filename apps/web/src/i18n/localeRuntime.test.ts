import { afterEach, describe, expect, it } from 'vitest';

import { EN_DICTIONARY } from '@/i18n/dictionaries/en';
import { ZH_CN_DICTIONARY } from '@/i18n/dictionaries/zh-CN';
import { agistackUi } from '@agistack/agent-runtime-ui';
import { localeRuntime } from '@/i18n/localeRuntime';

describe('LocaleRuntime & i18n Dictionary Parity', () => {
  afterEach(() => {
    localeRuntime.setLocale('en');
    localStorage.clear();
  });

  it('maintains 100% key parity between en and zh-CN dictionaries with no empty translations', () => {
    const enKeys = Object.keys(EN_DICTIONARY).sort();
    const zhKeys = Object.keys(ZH_CN_DICTIONARY).sort();
    expect(zhKeys).toEqual(enKeys);

    for (const key of enKeys) {
      expect(EN_DICTIONARY[key as keyof typeof EN_DICTIONARY].trim().length).toBeGreaterThan(0);
      expect(ZH_CN_DICTIONARY[key as keyof typeof ZH_CN_DICTIONARY].trim().length).toBeGreaterThan(
        0,
      );
    }
  });

  it('switches locales live, updates documentElement.lang, interpolates params, and formats durations', () => {
    localeRuntime.setLocale('en');
    expect(document.documentElement.lang).toBe('en');
    expect(document.title).toBe('AGI Stack — Unified Agent Runtime');
    const release = localeRuntime.registerMessages('en', agistackUi.translations.en);
    expect(localeRuntime.translate('timeline.turnCompleted', { duration: '4s' })).toBe(
      'Completed in 4s',
    );
    release();
    expect(localeRuntime.translate('timeline.turnCompleted')).toBe('timeline.turnCompleted');
    expect(localeRuntime.formatDuration(75_000)).toBe('1m 15s');

    localeRuntime.setLocale('zh-CN');
    expect(document.documentElement.lang).toBe('zh-CN');
    expect(document.title).toBe('AGI Stack — 统一智能体运行时');
    expect(localeRuntime.translate('settings.title')).toBe('设置');
    expect(localeRuntime.formatDuration(75_000)).toBe('1 分 15 秒');
  });

  it('supports dynamically registering additional language packs with deterministic fallback', () => {
    const removeLang = localeRuntime.addLanguage({
      id: 'ja-JP',
      label: '日本語',
      fallback: 'en',
    });
    const removeMsgs = localeRuntime.registerMessages('ja-JP', {
      'settings.title': '設定',
    });

    localeRuntime.setLocale('ja-JP');
    expect(localeRuntime.translate('settings.title')).toBe('設定');
    // Unregistered keys deterministically fall back to English
    expect(localeRuntime.translate('shell.brand')).toBe('AGI Stack');

    removeMsgs();
    removeLang();
    expect(localeRuntime.getSnapshot().active).toBe('en');
  });
});
