import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { CloudEdgeSettingsView } from './CloudEdgeSettingsView';
import { DevicesAndTasksView } from './DevicesAndTasksView';
import { ExecutionTargetSelector } from './ExecutionTargetSelector';
import { en, zhCN } from './locale';

export { CloudEdgeSettingsView, DevicesAndTasksView, ExecutionTargetSelector };

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  views: {
    'execution-target-selector': ExecutionTargetSelector,
    'cloud-edge-devices': DevicesAndTasksView,
  },
  settings: {
    'cloud-edge-settings': CloudEdgeSettingsView,
  },
} satisfies ClientUiContributions;
