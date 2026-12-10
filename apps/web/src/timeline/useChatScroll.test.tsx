import React from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { useChatScroll } from '@/timeline/useChatScroll';

function ScrollHarness({
  mounted,
  sessionId,
  turnCount,
  contentSignal,
  isStreaming,
}: {
  mounted: boolean;
  sessionId: string;
  turnCount: number;
  contentSignal: number;
  isStreaming: boolean;
}): React.JSX.Element {
  const { scrollContainerRef, isFollowing, showScrollBottom, scrollToBottom } = useChatScroll({
    sessionId,
    turnCount,
    contentSignal,
    isStreaming,
  });

  if (!mounted) {
    return <div data-testid="welcome-stage">welcome</div>;
  }

  return (
    <div>
      <div
        ref={scrollContainerRef}
        data-testid="scroll-pane"
        data-following={isFollowing ? 'true' : 'false'}
      />
      {showScrollBottom && (
        <button type="button" onClick={() => scrollToBottom('auto')}>
          Jump to bottom
        </button>
      )}
    </div>
  );
}

describe('useChatScroll', () => {
  it('attaches wheel and scroll listeners after transitioning from Welcome to active timeline', () => {
    const { rerender } = render(
      <ScrollHarness
        mounted={false}
        sessionId="sess-welcome-to-chat"
        turnCount={0}
        contentSignal={0}
        isStreaming={false}
      />,
    );

    expect(screen.getByTestId('welcome-stage')).toBeInTheDocument();

    // First message arrives and mounts the scrollable chat container
    rerender(
      <ScrollHarness
        mounted={true}
        sessionId="sess-welcome-to-chat"
        turnCount={1}
        contentSignal={100}
        isStreaming={true}
      />,
    );

    const pane = screen.getByTestId('scroll-pane');
    Object.defineProperty(pane, 'scrollHeight', { value: 2400, configurable: true });
    Object.defineProperty(pane, 'clientHeight', { value: 600, configurable: true });
    pane.scrollTop = 1800;

    expect(pane).toHaveAttribute('data-following', 'true');

    // User scrolls up with wheel during streaming -> must immediately detach auto-follow
    fireEvent.wheel(pane, { deltaY: -120 });
    expect(pane).toHaveAttribute('data-following', 'false');

    // User reads near top of long output; subsequent streaming tokens must NOT yank scrollTop back to bottom
    pane.scrollTop = 200;
    rerender(
      <ScrollHarness
        mounted={true}
        sessionId="sess-welcome-to-chat"
        turnCount={1}
        contentSignal={450}
        isStreaming={true}
      />,
    );

    expect(pane.scrollTop).toBe(200);
    expect(screen.getByRole('button', { name: 'Jump to bottom' })).toBeInTheDocument();

    // Clicking jump-to-bottom re-pins and scrolls to bottom
    fireEvent.click(screen.getByRole('button', { name: 'Jump to bottom' }));
    expect(pane).toHaveAttribute('data-following', 'true');
  });
});
