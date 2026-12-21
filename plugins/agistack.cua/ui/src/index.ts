import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { ComputerUseSettingsPanel } from './ComputerUseSettingsPanel';
import { CuaLiveTab } from './CuaLiveTab';
import { en, zhCN } from './locale';
import './styles.css';

export {
  ComputerUseSettingsPanel,
  ComputerUseSettingsPanel as default,
} from './ComputerUseSettingsPanel';
export { CuaLiveTab } from './CuaLiveTab';

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  views: {
    'computer-use': ComputerUseSettingsPanel,
    'cua-live': CuaLiveTab,
  },
} satisfies ClientUiContributions;
