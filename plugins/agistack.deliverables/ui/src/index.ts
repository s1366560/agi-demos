import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { ChangesDeliverablesPanel } from './ChangesDeliverablesPanel';

import './styles.css';
export { DeliverablesProvider, useDeliverables } from './provider';
export { ChangesReviewTab, ChangesTabSlot } from './ChangesReviewTab';
export {
  ChangesDeliverablesPanel,
  ChangesDeliverablesPanel as default,
} from './ChangesDeliverablesPanel';
export { useDeliverablesHydration } from './provider';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'changes': ChangesDeliverablesPanel },
} satisfies ClientUiContributions;
