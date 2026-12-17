import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { McpSettingsPanel } from './McpSettingsPanel';

export { McpSettingsPanel, McpSettingsPanel as default } from './McpSettingsPanel';
export { McpProvider } from './McpProvider';
export { useMcpCommands } from './McpProvider';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'mcp': McpSettingsPanel },
} satisfies ClientUiContributions;
