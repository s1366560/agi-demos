import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { FloatingBarView } from './FloatingBarView';
import { OpenskyLiveTab } from './OpenskyLiveTab';
import { OpenskySettingsPanel } from './OpenskySettingsPanel';
import { OpenskyWorkbench } from './OpenskyWorkbench';
import { en, ko, zhCN, zhTW } from './locale';
import './styles.css';

export { FloatingBarView, OpenskyHeaderAction } from './FloatingBarView';
export { OpenskyLiveTab } from './OpenskyLiveTab';
export { OpenskySettingsPanel } from './OpenskySettingsPanel';
export { OpenskyWorkbench, OpenskyWorkbench as default } from './OpenskyWorkbench';

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN, 'zh-TW': zhTW, ko },
  views: {
    'opensky-bar': FloatingBarView,
    'opensky-workbench': OpenskyWorkbench,
    'opensky-live': OpenskyLiveTab,
  },
  settings: {
    'opensky-settings': OpenskySettingsPanel,
  },
} satisfies ClientUiContributions;
