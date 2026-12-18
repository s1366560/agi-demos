import { RecoveryProvider } from './recovery';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import BotWorkspace from './BotWorkspace';

export { default } from './BotWorkspace';
export { BotHeaderAction } from './BotHeaderAction';

export { RecoveryProvider };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { RecoveryProvider } },
  views: { 'workspace': BotWorkspace },
} satisfies ClientUiContributions;
