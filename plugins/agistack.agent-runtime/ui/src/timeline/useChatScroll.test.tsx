import '@testing-library/jest-dom/vitest';
import React from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';

import { useChatScroll } from './useChatScroll';

function ScrollHarness({
  mounted,
  sessionId,
  turnCount,
  contentSignal,
  isStreaming,
  oldestEventSeq = null,
}: {
  mounted: boolean;
  sessionId: string;
  turnCount: number;
  contentSignal: number;
  isStreaming: boolean;
  oldestEventSeq?: number | null;
}): React.JSX.Element {
  const {
    scrollContainerRef,
    isFollowing,
    showScrollBottom,
    scrollToBottom,
    preparePrependAnchor,
  } = useChatScroll({
    sessionId,
    turnCount,
    contentSignal,
    isStreaming,
    oldestEventSeq,
  });

  if (!mounted) {
    return <div data-testid="welcome-stage">welcome</div>;
  }

  return (
    <div>
      <button type="button" data-testid="prepare-prepend-btn" onClick={preparePrependAnchor}>
        Prepare prepend
      </button>
      <div
        ref={scrollContainerRef}
        data-testid="scroll-pane"
        data-following={isFollowing ? 'true' : 'false'}
      >
        <button type="button" data-testid="inline-timeline-btn">
          Expand details
        </button>
      </div>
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

    // Clicking an interactive button inside the timeline must NOT detach auto-follow
    fireEvent.pointerDown(screen.getByTestId('inline-timeline-btn'));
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

  it('keeps a notification target in view when new output arrives during the jump', () => {
    const props = {mounted:true,sessionId:'sess-review',turnCount:4,isStreaming:true};
    const {rerender} = render(<ScrollHarness {...props} contentSignal={100} />);
    const pane = screen.getByTestId('scroll-pane');
    Object.defineProperty(pane, 'scrollHeight', {value:2400,configurable:true});
    Object.defineProperty(pane, 'clientHeight', {value:600,configurable:true});
    const target = screen.getByTestId('inline-timeline-btn');
    target.setAttribute('data-review-target','true');
    fireEvent.focusIn(target);
    pane.scrollTop = 320;
    rerender(<ScrollHarness {...props} contentSignal={101} />);
    expect(pane.scrollTop).toBe(320);
    expect(pane).toHaveAttribute('data-following','false');
  });

  it('restores saved scroll position when returning to a session after visiting an empty Welcome session', () => {
    const { rerender } = render(
      <ScrollHarness
        mounted={true}
        sessionId="sess-a"
        turnCount={2}
        contentSignal={200}
        isStreaming={false}
      />,
    );

    const paneA = screen.getByTestId('scroll-pane');
    Object.defineProperty(paneA, 'scrollHeight', { value: 2000, configurable: true });
    Object.defineProperty(paneA, 'clientHeight', { value: 500, configurable: true });
    fireEvent.wheel(paneA, { deltaY: -120 });
    paneA.scrollTop = 320;
    fireEvent.scroll(paneA);
    rerender(
      <ScrollHarness
        mounted={true}
        sessionId="sess-a"
        turnCount={2}
        contentSignal={201}
        isStreaming={false}
      />,
    );
    expect(paneA.scrollTop).toBe(320);

    // Switch to empty Welcome session (unmounts scroll container)
    rerender(
      <ScrollHarness
        mounted={false}
        sessionId="sess-empty-b"
        turnCount={0}
        contentSignal={0}
        isStreaming={false}
      />,
    );
    expect(screen.getByTestId('welcome-stage')).toBeInTheDocument();

    // Switch back to sess-a -> scroll position must be restored to 320 (not reset to top/bottom)
    rerender(
      <ScrollHarness
        mounted={true}
        sessionId="sess-a"
        turnCount={2}
        contentSignal={201}
        isStreaming={false}
      />,
    );
    const paneAReturn = screen.getByTestId('scroll-pane');
    expect(paneAReturn.scrollTop).toBe(320);
    expect(paneAReturn).toHaveAttribute('data-following', 'false');
  });

  it('preserves viewport scroll anchor when older paginated events prepend above the fold', () => {
    const { rerender } = render(
      <ScrollHarness
        mounted={true}
        sessionId="sess-prepend"
        turnCount={5}
        contentSignal={200_000_000}
        isStreaming={false}
        oldestEventSeq={200}
      />,
    );

    const pane = screen.getByTestId('scroll-pane');
    Object.defineProperty(pane, 'scrollHeight', { value: 1200, configurable: true });
    Object.defineProperty(pane, 'clientHeight', { value: 500, configurable: true });
    fireEvent.wheel(pane, { deltaY: -120 });
    pane.scrollTop = 90;
    fireEvent.scroll(pane);

    // Explicitly prepare anchor (as TimelineHistoryLoader click does)
    fireEvent.click(screen.getByTestId('prepare-prepend-btn'));
    expect(pane).toHaveAttribute('data-following', 'false');

    // Simulate prepended turns adding 750px above viewport
    Object.defineProperty(pane, 'scrollHeight', { value: 1950, configurable: true });
    rerender(
      <ScrollHarness
        mounted={true}
        sessionId="sess-prepend"
        turnCount={10}
        contentSignal={200_000_000}
        isStreaming={false}
        oldestEventSeq={100}
      />,
    );

    expect(pane.scrollTop).toBe(90 + 750);
    expect(pane).toHaveAttribute('data-following', 'false');

    // Second prepend without calling preparePrependAnchor directly also preserves anchor
    Object.defineProperty(pane, 'scrollHeight', { value: 2450, configurable: true });
    rerender(
      <ScrollHarness
        mounted={true}
        sessionId="sess-prepend"
        turnCount={14}
        contentSignal={200_000_000}
        isStreaming={false}
        oldestEventSeq={0}
      />,
    );
    expect(pane.scrollTop).toBe(90 + 750 + 500);
    expect(pane).toHaveAttribute('data-following', 'false');
  });
});
