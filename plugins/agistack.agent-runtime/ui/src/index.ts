import { AgentRuntimeProvider } from './AgentRuntimeContext';
import { AgentPortsProvider } from './ports';
import { SessionNavigator, useSessionNavigation } from './navigation';
import { activeSession } from './activeSession';
import { TimelineSettings } from './timeline/TimelineSettings';
import { RecoveryProvider } from './recovery';
import { en, zhCN } from './locale';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { AgentChatPluginView } from './ChatView';
import { AgentSettings } from './AgentSettings';

import './styles.css';
export { AgentChatPluginView as default } from './ChatView';
export { useAgentRuntime } from './AgentRuntimeContext';
export { SessionActions } from './SessionMenu';
export { useTimelinePreferences } from './timeline/preferences';
export { ChatWorkbench } from './ChatWorkbench';

export {
    AgentRuntimeProvider, AgentPortsProvider, SessionNavigator,
    useSessionNavigation, activeSession, TimelineSettings,
    RecoveryProvider,
  };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: {
    AgentRuntimeProvider, AgentPortsProvider, SessionNavigator,
    useSessionNavigation, activeSession, TimelineSettings,
    RecoveryProvider,
  } },
  translations: { en, 'zh-CN': zhCN },
  views: { 'chat': AgentChatPluginView },
  settings: { 'permissions-config': AgentSettings },
} satisfies ClientUiContributions;
