import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { ObservabilityPanel } from './ObservabilityPanel';

export { ObservabilityPanel, ObservabilityPanel as default } from './ObservabilityPanel';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'observability': ObservabilityPanel },
} satisfies ClientUiContributions;
