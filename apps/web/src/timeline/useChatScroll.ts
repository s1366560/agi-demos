import { useCallback, useEffect, useRef, useState } from 'react';

interface SavedScrollPosition {
  scrollTop: number;
  pinnedToBottom: boolean;
}

const sessionScrollCache = new Map<string, SavedScrollPosition>();
const MAX_CACHED_SESSIONS = 50;
const BOTTOM_FOLLOW_THRESHOLD_PX = 24;
const JUMP_BUTTON_THRESHOLD_PX = 140;

function cacheScrollState(sessionId: string, state: SavedScrollPosition): void {
  sessionScrollCache.delete(sessionId);
  sessionScrollCache.set(sessionId, state);
  if (sessionScrollCache.size > MAX_CACHED_SESSIONS) {
    const oldest = sessionScrollCache.keys().next().value;
    if (oldest !== undefined) sessionScrollCache.delete(oldest);
  }
}

export interface UseChatScrollArgs {
  sessionId: string | null;
  turnCount: number;
  contentSignal: number;
  isStreaming: boolean;
}

export interface UseChatScrollResult {
  scrollContainerRef: React.RefObject<HTMLDivElement | null>;
  isFollowing: boolean;
  showScrollBottom: boolean;
  activeTurn: number | undefined;
  scrollToBottom: (behavior?: ScrollBehavior) => void;
  scrollToTurn: (turnNum: number) => void;
}

/**
 * Scroll engine aligned with deepseek-harness `use-chat-scroll.ts`:
 * - Snaps to bottom on first open of a session; restores saved position on revisit.
 * - Auto-follows streaming output within 24px threshold (sets `data-following` so CSS applies `overflow-anchor: none`).
 * - Immediately detaches on user `wheel` up, `pointerdown`, or `touchstart`.
 * - Tracks `activeTurn` in O(log n) via rAF-throttled binary search over `[data-turn-anchor]`.
 */
export function useChatScroll({
  sessionId,
  turnCount,
  contentSignal,
  isStreaming,
}: UseChatScrollArgs): UseChatScrollResult {
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const followingRef = useRef(true);
  const programmaticRef = useRef(false);
  const rafRef = useRef<number | null>(null);
  const lastSessionRef = useRef<string | null>(null);

  const [isFollowing, setIsFollowing] = useState(true);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const [activeTurn, setActiveTurn] = useState<number | undefined>(undefined);

  const computeActiveTurn = useCallback((): number | undefined => {
    const container = scrollContainerRef.current;
    if (!container) return undefined;
    const anchors = container.querySelectorAll<HTMLElement>('[data-turn-anchor]');
    const n = anchors.length;
    if (n === 0) return undefined;

    const containerTop = container.getBoundingClientRect().top;
    const thresholdY = containerTop + Math.min(120, container.clientHeight * 0.25);

    // Binary search for the last anchor whose top is <= thresholdY
    let lo = 0;
    let hi = n - 1;
    let best = 0;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const top = anchors[mid].getBoundingClientRect().top;
      if (top <= thresholdY) {
        best = mid;
        lo = mid + 1;
      } else {
        hi = mid - 1;
      }
    }

    const raw = anchors[best].getAttribute('data-turn-anchor');
    const parsed = raw ? Number(raw) : NaN;
    return Number.isFinite(parsed) ? parsed : undefined;
  }, []);

  const syncScrollMetrics = useCallback(() => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const distFromBottom = Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight);
    if (!programmaticRef.current) {
      if (distFromBottom <= BOTTOM_FOLLOW_THRESHOLD_PX) {
        if (!followingRef.current) {
          followingRef.current = true;
          setIsFollowing(true);
        }
      } else if (followingRef.current && distFromBottom > BOTTOM_FOLLOW_THRESHOLD_PX * 2) {
        followingRef.current = false;
        setIsFollowing(false);
      }
    }
    setShowScrollBottom(!followingRef.current && distFromBottom > JUMP_BUTTON_THRESHOLD_PX);
    if (sessionId) {
      cacheScrollState(sessionId, {
        scrollTop: el.scrollTop,
        pinnedToBottom: followingRef.current,
      });
    }
    const nextActive = computeActiveTurn();
    if (nextActive !== undefined) {
      setActiveTurn((prev) => (prev === nextActive ? prev : nextActive));
    }
  }, [computeActiveTurn, sessionId]);

  const scrollToBottom = useCallback(
    (behavior: ScrollBehavior = 'smooth') => {
      const el = scrollContainerRef.current;
      if (!el) return;
      followingRef.current = true;
      setIsFollowing(true);
      setShowScrollBottom(false);
      programmaticRef.current = true;
      if (typeof el.scrollTo === 'function') {
        el.scrollTo({ top: el.scrollHeight, behavior });
      } else {
        el.scrollTop = el.scrollHeight;
      }
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          programmaticRef.current = false;
          syncScrollMetrics();
        });
      } else {
        programmaticRef.current = false;
      }
    },
    [syncScrollMetrics],
  );

  const scrollToTurn = useCallback((turnNum: number) => {
    const container = scrollContainerRef.current;
    const target = container?.querySelector<HTMLElement>(`[data-turn-anchor="${turnNum}"]`) ??
      document.getElementById(`timeline-turn-${turnNum}`);
    if (!target) return;
    followingRef.current = false;
    setIsFollowing(false);
    setActiveTurn(turnNum);
    if (typeof target.scrollIntoView === 'function') {
      target.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  }, []);

  // Restore scroll anchor on session switch or snap to bottom on first visit
  useEffect(() => {
    const el = scrollContainerRef.current;
    if (!el || turnCount === 0) return;
    if (lastSessionRef.current === sessionId) return;
    lastSessionRef.current = sessionId;

    const saved = sessionId ? sessionScrollCache.get(sessionId) : undefined;
    if (saved && !saved.pinnedToBottom) {
      followingRef.current = false;
      setIsFollowing(false);
      el.scrollTop = saved.scrollTop;
      syncScrollMetrics();
    } else {
      scrollToBottom('auto');
    }
  }, [scrollToBottom, sessionId, syncScrollMetrics, turnCount]);

  // Auto-follow when new content arrives while pinned to bottom
  useEffect(() => {
    const el = scrollContainerRef.current;
    if (!el || turnCount === 0) return;
    if (followingRef.current) {
      programmaticRef.current = true;
      el.scrollTop = el.scrollHeight;
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          programmaticRef.current = false;
          syncScrollMetrics();
        });
      } else {
        programmaticRef.current = false;
      }
    } else {
      syncScrollMetrics();
    }
  }, [contentSignal, isStreaming, syncScrollMetrics, turnCount]);

  // Attach scroll + user-detachment listeners (`wheel`, `pointerdown`, `touchstart`)
  useEffect(() => {
    const el = scrollContainerRef.current;
    if (!el) return undefined;

    const detach = (): void => {
      if (followingRef.current) {
        followingRef.current = false;
        setIsFollowing(false);
      }
    };

    const onWheel = (ev: WheelEvent): void => {
      if (ev.deltaY < 0) detach();
    };

    const onScroll = (): void => {
      if (typeof requestAnimationFrame !== 'function') {
        syncScrollMetrics();
        return;
      }
      if (rafRef.current !== null) return;
      rafRef.current = requestAnimationFrame(() => {
        rafRef.current = null;
        syncScrollMetrics();
      });
    };

    el.addEventListener('wheel', onWheel, { passive: true });
    el.addEventListener('pointerdown', detach, { passive: true });
    el.addEventListener('touchstart', detach, { passive: true });
    el.addEventListener('scroll', onScroll, { passive: true });

    return () => {
      el.removeEventListener('wheel', onWheel);
      el.removeEventListener('pointerdown', detach);
      el.removeEventListener('touchstart', detach);
      el.removeEventListener('scroll', onScroll);
      if (rafRef.current !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    };
  }, [syncScrollMetrics]);

  return {
    scrollContainerRef,
    isFollowing,
    showScrollBottom,
    activeTurn,
    scrollToBottom,
    scrollToTurn,
  };
}
