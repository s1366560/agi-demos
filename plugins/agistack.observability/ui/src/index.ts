import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { en, zhCN } from './locale';
import { ObservabilityPanel } from './ObservabilityPanel';

export { ObservabilityPanel, ObservabilityPanel as default } from './ObservabilityPanel';

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  views: { 'observability': ObservabilityPanel },
} satisfies ClientUiContributions;
