import { McpProvider, useMcpCommands } from './McpProvider';
import { en, zhCN } from './locale';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { McpSettingsPanel } from './McpSettingsPanel';

export { McpSettingsPanel, McpSettingsPanel as default } from './McpSettingsPanel';

export { McpProvider, useMcpCommands };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { McpProvider, useMcpCommands } },
  translations: { en, 'zh-CN': zhCN },
  views: { 'mcp': McpSettingsPanel },
} satisfies ClientUiContributions;
