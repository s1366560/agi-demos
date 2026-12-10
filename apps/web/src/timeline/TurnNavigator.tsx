import React from 'react';

import { useI18n } from '@/i18n/localeRuntime';

import type { TimelineTurn } from '@/timeline/timelineAssembler';

export interface TurnNavigatorProps {
  turns: readonly TimelineTurn[];
  activeTurn?: number;
}

export function TurnNavigator({ turns, activeTurn }: TurnNavigatorProps): React.JSX.Element | null {
  const { t } = useI18n();
  if (turns.length < 2) return null;

  const scrollToTurn = (turnNum: number): void => {
    const el = document.getElementById(`timeline-turn-${turnNum}`);
    if (el && typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  };

  return (
    <nav className="turn-navigator" aria-label="Turn navigator" data-testid="turn-navigator">
      {turns.map((turn) => {
        const preview = turn.userMessages[0]?.text?.slice(0, 60) ?? '';
        const label = preview
          ? `${t('timeline.turnNavLabel', { turn: turn.turn })}: ${preview}`
          : t('timeline.turnNavLabel', { turn: turn.turn });
        return (
          <button
            key={turn.turn}
            type="button"
            className={`turn-nav-tick ${activeTurn === turn.turn ? 'active' : ''}`}
            title={label}
            aria-label={label}
            onClick={() => scrollToTurn(turn.turn)}
          />
        );
      })}
    </nav>
  );
}
