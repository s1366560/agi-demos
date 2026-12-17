import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { AgentChatPluginView } from './ChatView';
import { AgentSettings } from './AgentSettings';

import './styles.css';
export { AgentChatPluginView as default } from './ChatView';
export { ChatWorkbench } from './ChatWorkbench';
export { AgentRuntimeProvider } from './AgentRuntimeContext';
export { AgentPortsProvider } from './ports';
export { TimelineSettings } from './timeline/TimelineSettings';
export { activeSession } from './activeSession';
export { SessionNavigator, useSessionNavigation } from './navigation';
export { RecoveryProvider } from './recovery';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'chat': AgentChatPluginView },
  settings: { 'permissions-config': AgentSettings },
} satisfies ClientUiContributions;
