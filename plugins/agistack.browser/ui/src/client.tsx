import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { BrowserLiveTab } from './BrowserLiveTab';
import { en, zhCN } from './locale';

export { BrowserLiveTab, BrowserLiveTab as default } from './BrowserLiveTab';

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  views: {
    'browser-live': BrowserLiveTab,
  },
} satisfies ClientUiContributions;
