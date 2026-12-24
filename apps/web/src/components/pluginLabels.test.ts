import { describe, expect, it } from 'vitest';

import { marketIndexName, type PluginTranslate } from './pluginLabels';
import { ZH_CN_DICTIONARY } from '@/i18n/dictionaries/zh-CN';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';

const t = ((key: keyof typeof ZH_CN_DICTIONARY) => ZH_CN_DICTIONARY[key]) as PluginTranslate;

describe('marketIndexName', () => {
  it('localizes the unmodified official GitHub market for both v2 and legacy v1 URLs', () => {
    const base: MarketIndexConfigDto = {
      id: 'agistack-github',
      name: 'AGI Stack GitHub Market',
      url: 'https://s1366560.github.io/agi-stack/v2/index.json',
      kind: 'dsh_v1',
      enabled: true,
      priority: 0,
      public_key: '7iEaAj88ZEoy18luPOgHtC/h2oEBbJ5/L4xynjxlCvo=',
    };
    expect(marketIndexName(t, base)).toBe('AGI Stack GitHub 插件市场');
    expect(marketIndexName(t, { ...base, url: 'https://s1366560.github.io/agi-stack/index.json' }))
      .toBe('AGI Stack GitHub 插件市场');
    expect(marketIndexName(t, { ...base, name: 'My Custom Label' })).toBe('My Custom Label');
    expect(marketIndexName(t, { ...base, url: 'https://example.org/v2/index.json' }))
      .toBe('AGI Stack GitHub Market');
  });
});
