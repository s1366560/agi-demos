import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import BotWorkspace from './BotWorkspace';

export { default } from './BotWorkspace';
export { BotHeaderAction } from './BotHeaderAction';
export { RecoveryProvider } from './recovery';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'workspace': BotWorkspace },
} satisfies ClientUiContributions;
