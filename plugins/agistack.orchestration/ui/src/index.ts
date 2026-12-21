import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { SchedulesProvider } from './SchedulesProvider';
import { SchedulesPanel } from './SchedulesPanel';
import { en, zhCN } from './locale';

import './styles.css';
export { SchedulesPanel } from './SchedulesPanel';
export { SchedulesPanel as default } from './SchedulesPanel';

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  ports: { version: 1, bindings: { SchedulesProvider } },
  views: { schedules: SchedulesPanel },
} satisfies ClientUiContributions;
