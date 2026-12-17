import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { LlmModelsSettingsPanel } from './LlmModelsSettingsPanel';

import './styles.css';
export { LlmModelsSettingsPanel, LlmModelsSettingsPanel as default } from './LlmModelsSettingsPanel';
export { ModelSelector } from './composer/ModelSelector';
export { LlmProvider } from './provider';
export { ActiveModelSelector } from './provider';

export const agistackUi = {
  sdkVersion: 1,
  settings: { 'models-config': LlmModelsSettingsPanel },
} satisfies ClientUiContributions;
