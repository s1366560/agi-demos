import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { TeamBoardView } from './TeamBoardPanel';

import './styles.css';
export { TeamBoardPanel, TeamBoardView, TeamBoardView as default } from './TeamBoardPanel';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'team': TeamBoardView },
} satisfies ClientUiContributions;
