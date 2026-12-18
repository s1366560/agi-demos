import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { ComputerUseSettingsPanel } from './ComputerUseSettingsPanel';
import './styles.css';

export {
  ComputerUseSettingsPanel,
  ComputerUseSettingsPanel as default,
} from './ComputerUseSettingsPanel';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'computer-use': ComputerUseSettingsPanel },
} satisfies ClientUiContributions;
