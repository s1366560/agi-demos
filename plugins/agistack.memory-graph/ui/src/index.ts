import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { MemoryGraphPanel } from './MemoryGraphPanel';

import './styles.css';
export { MemoryGraphPanel } from './MemoryGraphPanel';
export { MemoryGraphPanel as default } from './MemoryGraphPanel';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'memory': MemoryGraphPanel },
} satisfies ClientUiContributions;
