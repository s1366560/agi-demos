import { DeliverablesProvider, useDeliverablesHydration } from './provider';
import { en, zhCN } from './locale';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { ChangesDeliverablesPanel } from './ChangesDeliverablesPanel';

import './styles.css';
export { useDeliverables } from './provider';
export { ChangesReviewTab, ChangesTabSlot } from './ChangesReviewTab';
export {
  ChangesDeliverablesPanel,
  ChangesDeliverablesPanel as default,
} from './ChangesDeliverablesPanel';

export { DeliverablesProvider, useDeliverablesHydration };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { DeliverablesProvider, useDeliverablesHydration } },
  translations: { en, 'zh-CN': zhCN },
  views: { 'changes': ChangesDeliverablesPanel },
} satisfies ClientUiContributions;
