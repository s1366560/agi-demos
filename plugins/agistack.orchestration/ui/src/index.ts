import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { SchedulesPanel } from './SchedulesPanel';
import { en, zhCN } from './locale';

import './styles.css';
export { SchedulesPanel } from './SchedulesPanel';
export { SchedulesPanel as default } from './SchedulesPanel';

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  views: { 'schedules': SchedulesPanel },
} satisfies ClientUiContributions;
