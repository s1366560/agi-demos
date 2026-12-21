import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { TeamProvider } from './TeamProvider';
import { TeamBoardView } from './TeamBoardPanel';

import './styles.css';
export { TeamBoardPanel, TeamBoardView, TeamBoardView as default } from './TeamBoardPanel';

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: { TeamProvider } },
  views: { 'team': TeamBoardView },
} satisfies ClientUiContributions;
