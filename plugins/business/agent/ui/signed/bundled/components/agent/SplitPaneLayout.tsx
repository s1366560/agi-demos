import type { CSSProperties, FC, ReactNode } from 'react';
import { useCallback, useRef } from 'react';

import { useTranslation } from 'react-i18next';

import { LAYOUT_BG_CLASSES, PANEL_BORDER_CLASSES } from './styles';

export interface SplitPaneLayoutProps {
  leftContent: ReactNode;
  rightContent: ReactNode;
  splitRatio: number;
  onSplitRatioChange: (ratio: number) => void;
  minRatio?: number;
  maxRatio?: number;
  /** Accent color for the drag handle hover state */
  handleAccentColor?: 'purple' | 'primary' | 'violet';
  /** Optional min-width for left pane */
  leftMinWidth?: string | undefined;
  /** Optional min-width for right pane */
  rightMinWidth?: string | undefined;
  /** Optional extra className for the right pane */
  rightClassName?: string;
  className?: string;
  statusBar: ReactNode;
}

type SplitPaneStyle = CSSProperties & {
  '--split-pane-min-width'?: string;
};

export const SplitPaneLayout: FC<SplitPaneLayoutProps> = ({
  leftContent,
  rightContent,
  splitRatio,
  onSplitRatioChange,
  minRatio = 0.2,
  maxRatio = 0.8,
  handleAccentColor = 'purple',
  leftMinWidth,
  rightMinWidth,
  rightClassName = '',
  className = '',
  statusBar,
}) => {
  const { t } = useTranslation();
  const drag = useRef<{ pointer: number; x: number; ratio: number; width: number } | null>(null);

  function beginResize(event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0 || drag.current) return;
    const width = event.currentTarget.parentElement?.offsetWidth;
    if (!width) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = { pointer: event.pointerId, x: event.clientX, ratio: splitRatio, width };
  }

  function resize(event: React.PointerEvent<HTMLDivElement>) {
    const start = drag.current;
    if (!start || start.pointer !== event.pointerId) return;
    const ratio = start.ratio + (event.clientX - start.x) / start.width;
    onSplitRatioChange(Math.min(maxRatio, Math.max(minRatio, ratio)));
  }

  const handleSplitKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      const step = e.shiftKey ? 0.05 : 0.02;
      let newRatio = splitRatio;
      if (e.key === 'ArrowRight') newRatio = splitRatio + step;
      else if (e.key === 'ArrowLeft') newRatio = splitRatio - step;
      else return;
      e.preventDefault();
      onSplitRatioChange(Math.max(minRatio, Math.min(maxRatio, newRatio)));
    },
    [splitRatio, onSplitRatioChange, minRatio, maxRatio]
  );

  const split = rightContent !== null && rightContent !== undefined;
  const leftPercent = split ? `${String(splitRatio * 100)}%` : '100%';
  const rightPercent = `${String((1 - splitRatio) * 100)}%`;
  const leftPaneStyle: SplitPaneStyle = {
    width: leftPercent,
    '--split-pane-min-width': leftMinWidth ?? '0px',
  };
  const rightPaneStyle: SplitPaneStyle = {
    width: rightPercent,
    '--split-pane-min-width': rightMinWidth ?? '0px',
  };

  const handleBgHover = {
    purple: 'hover:bg-purple-500/20 active:bg-purple-500/30',
    primary: 'hover:bg-primary-500/20 active:bg-primary-500/30',
    violet: 'hover:bg-violet-500/20 active:bg-violet-500/30',
  }[handleAccentColor];

  const handleIndicatorHover = {
    purple: 'group-hover:bg-purple-500/70',
    primary: 'group-hover:bg-primary-500/70',
    violet: 'group-hover:bg-violet-500/70',
  }[handleAccentColor];

  return (
    <div
      className={`flex flex-col h-full w-full overflow-hidden ${LAYOUT_BG_CLASSES} ${className}`}
    >
      <div className="flex-1 flex min-h-0 overflow-hidden mobile-stack">
        {/* Left: Chat */}
        <div
          className="split-pane-panel h-full overflow-hidden flex flex-col mobile-full"
          style={leftPaneStyle}
        >
          {leftContent}
        </div>

        {split && <>
        {/* Drag handle */}
        <div
          className={`flex-shrink-0 w-1.5 h-full cursor-col-resize relative group transition-colors z-10 mobile-hidden focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50 focus-visible:ring-inset ${handleBgHover}`}
          role="slider"
          aria-valuenow={Math.round(splitRatio * 100)}
          aria-valuemin={minRatio * 100}
          aria-valuemax={maxRatio * 100}
          tabIndex={0}
          aria-label={t('agent.layout.resizePanels', { defaultValue: 'Resize panels' })}
          onKeyDown={handleSplitKeyDown}
          style={{ touchAction: 'none' }}
          onPointerDown={beginResize}
          onPointerMove={resize}
          onLostPointerCapture={() => {
            drag.current = null;
          }}
        >
          <div
            className={`absolute top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2 w-0.5 h-8 rounded-full bg-slate-300/70 transition-colors dark:bg-slate-600/70 ${handleIndicatorHover}`}
          />
        </div>

        {/* Right Panel */}
        <div
          className={`split-pane-panel split-pane-right h-full overflow-hidden border-l ${PANEL_BORDER_CLASSES} mobile-full ${rightClassName}`}
          style={rightPaneStyle}
        >
          {rightContent}
        </div>
        </>}
      </div>

      {statusBar}
    </div>
  );
};
