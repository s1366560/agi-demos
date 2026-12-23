import { StandaloneProvider } from './StandaloneProvider';
import { RecoveryProvider } from './recovery';
import { en, zhCN } from './i18n';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import BotWorkspace from './BotWorkspace';

export { default } from './BotWorkspace';
export { BotHeaderAction } from './BotHeaderAction';

export { RecoveryProvider };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { RecoveryProvider, StandaloneProvider } },
  translations: { en, 'zh-CN': zhCN },
  views: { 'workspace': BotWorkspace },
} satisfies ClientUiContributions;
