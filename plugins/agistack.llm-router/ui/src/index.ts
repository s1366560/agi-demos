import { LlmProvider, ActiveModelSelector } from './provider';
import { en, zhCN } from './locale';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { LlmModelsSettingsPanel } from './LlmModelsSettingsPanel';

import './styles.css';
export { LlmModelsSettingsPanel, LlmModelsSettingsPanel as default } from './LlmModelsSettingsPanel';
export { ModelSelector } from './composer/ModelSelector';

export { LlmProvider, ActiveModelSelector };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { LlmProvider, ActiveModelSelector } },
  translations: { en, 'zh-CN': zhCN },
  settings: { 'models-config': LlmModelsSettingsPanel },
} satisfies ClientUiContributions;
