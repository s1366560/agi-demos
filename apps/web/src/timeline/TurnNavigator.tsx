import React, { useState } from 'react';

import { useI18n } from '@/i18n/localeRuntime';

import type { TimelineTurn } from '@/timeline/timelineAssembler';

export interface TurnNavigatorProps {
  turns: readonly TimelineTurn[];
  activeTurn?: number;
  onJumpToTurn?: (turnNum: number) => void;
}

export function TurnNavigator({
  turns,
  activeTurn,
  onJumpToTurn,
}: TurnNavigatorProps): React.JSX.Element | null {
  const { t } = useI18n();
  const [hoveredTurn, setHoveredTurn] = useState<number | null>(null);

  if (turns.length < 2) return null;

  const effectiveActive = activeTurn ?? turns[turns.length - 1]?.turn;
  const previewTurn =
    hoveredTurn !== null ? turns.find((item) => item.turn === hoveredTurn) : undefined;

  const jumpTo = (turnNum: number): void => {
    if (onJumpToTurn) {
      onJumpToTurn(turnNum);
      return;
    }
    const el = document.getElementById(`timeline-turn-${turnNum}`);
    if (el && typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  };

  return (
    <nav
      className="turn-navigator"
      aria-label="Turn navigator"
      data-testid="turn-navigator"
      onMouseLeave={() => setHoveredTurn(null)}
    >
      {previewTurn && (
        <div
          className="turn-nav-tooltip"
          role="tooltip"
          data-testid="turn-nav-tooltip"
        >
          <div className="turn-nav-tooltip-prompt">
            <span className="turn-nav-tooltip-num mono">#{previewTurn.turn}</span>
            <span>
              {previewTurn.previewPrompt ||
                t('timeline.turnNavLabel', { turn: previewTurn.turn })}
            </span>
          </div>
          <div className="turn-nav-tooltip-response">
            {previewTurn.previewResponse || t('timeline.turnPreviewEmpty')}
          </div>
        </div>
      )}

      <div className="turn-nav-rail">
        {turns.map((turn) => {
          const preview = turn.previewPrompt || turn.userMessages[0]?.text?.slice(0, 60) || '';
          const label = preview
            ? `${t('timeline.turnNavLabel', { turn: turn.turn })}: ${preview}`
            : t('timeline.turnNavLabel', { turn: turn.turn });
          const isActive = effectiveActive === turn.turn;

          const statusClass =
            turn.status === 'awaiting_human'
              ? 'awaiting'
              : turn.status === 'running' || turn.status === 'failed' || turn.status === 'stopped'
                ? turn.status
                : '';

          return (
            <button
              key={`${turn.turn}-${turn.anchorSeq}`}
              type="button"
              className={`turn-nav-tick ${isActive ? 'active' : ''} ${statusClass}`.trim()}
              aria-label={label}
              aria-current={isActive ? 'true' : undefined}
              onMouseEnter={() => setHoveredTurn(turn.turn)}
              onFocus={() => setHoveredTurn(turn.turn)}
              onBlur={() => setHoveredTurn((cur) => (cur === turn.turn ? null : cur))}
              onClick={() => jumpTo(turn.turn)}
            />
          );
        })}
      </div>
    </nav>
  );
}
