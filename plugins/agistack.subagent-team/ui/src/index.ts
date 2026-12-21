import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { TeamBoardView } from './TeamBoardPanel';
import { en, zhCN } from './locale';

import './styles.css';
export { TeamBoardPanel, TeamBoardView, TeamBoardView as default } from './TeamBoardPanel';

export const agistackUi = {
  sdkVersion: 1,
  translations: { en, 'zh-CN': zhCN },
  views: { 'team': TeamBoardView },
} satisfies ClientUiContributions;
