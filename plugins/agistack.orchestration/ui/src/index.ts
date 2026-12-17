import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { SchedulesPanel } from './SchedulesPanel';

import './styles.css';
export { SchedulesPanel } from './SchedulesPanel';
export { SchedulesPanel as default } from './SchedulesPanel';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'schedules': SchedulesPanel },
} satisfies ClientUiContributions;
