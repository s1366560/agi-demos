import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';

interface SavedScrollPosition {
  scrollTop: number;
  pinnedToBottom: boolean;
}

interface PendingPrependAnchor {
  sessionId: string | null;
  prevScrollHeight: number;
  prevScrollTop: number;
  explicit: boolean;
}

interface CommittedScrollSnapshot {
  sessionId: string | null;
  oldestEventSeq: number | null;
  scrollHeight: number;
  scrollTop: number;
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
  oldestEventSeq?: number | null;
}

export interface UseChatScrollResult {
  scrollContainerRef: (node: HTMLDivElement | null) => void;
  isFollowing: boolean;
  showScrollBottom: boolean;
  activeTurn: number | undefined;
  scrollToBottom: (behavior?: ScrollBehavior) => void;
  scrollToTurn: (turnNum: number) => void;
  preparePrependAnchor: () => void;
}

/**
 * Scroll engine aligned with deepseek-harness `use-chat-scroll.ts`:
 * - Uses a callback ref so listeners always attach when transitioning from the
 *   empty Welcome stage to the active scrollable chat timeline.
 * - Snaps to bottom on first open of a session; restores saved position on revisit.
 * - Preserves viewport scroll anchor in `useLayoutEffect` when older paginated
 *   events prepend ahead of existing turns (`oldestEventSeq` decreases).
 * - Auto-follows streaming output within 24px threshold (sets `data-following` so CSS applies `overflow-anchor: none`).
 * - Immediately detaches on user `wheel` up, `pointerdown`, or `touchstart`.
 * - Tracks `activeTurn` in O(log n) via rAF-throttled binary search over `[data-turn-anchor]`.
 */
export function useChatScroll({
  sessionId,
  turnCount,
  contentSignal,
  isStreaming,
  oldestEventSeq = null,
}: UseChatScrollArgs): UseChatScrollResult {
  const containerNodeRef = useRef<HTMLDivElement | null>(null);
  const [scrollContainer, setScrollContainer] = useState<HTMLDivElement | null>(null);
  const followingRef = useRef(true);
  const programmaticRef = useRef(false);
  const programmaticTimerRef = useRef<number | null>(null);
  const rafRef = useRef<number | null>(null);
  const lastSessionRef = useRef<string | null>(null);
  const pendingPrependRef = useRef<PendingPrependAnchor | null>(null);
  const committedSnapshotRef = useRef<CommittedScrollSnapshot>({
    sessionId: null,
    oldestEventSeq: null,
    scrollHeight: 0,
    scrollTop: 0,
  });

  const [isFollowing, setIsFollowing] = useState(true);
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const [activeTurn, setActiveTurn] = useState<number | undefined>(undefined);

  const normalizedOldestSeq = oldestEventSeq ?? null;

  // Read-only capture of the live pre-commit geometry when `oldestEventSeq` shrinks
  // for the same session (an implicit prepend). Nothing is written during render;
  // the layout effect below closes over these values.
  const prevCommitted = committedSnapshotRef.current;
  const liveNode = containerNodeRef.current;
  const isImplicitPrepend =
    liveNode !== null &&
    prevCommitted.sessionId === sessionId &&
    prevCommitted.oldestEventSeq !== null &&
    normalizedOldestSeq !== null &&
    normalizedOldestSeq < prevCommitted.oldestEventSeq;
  const implicitPrevScrollHeight = isImplicitPrepend
    ? liveNode.scrollHeight !== prevCommitted.scrollHeight && prevCommitted.scrollHeight > 0
      ? prevCommitted.scrollHeight
      : liveNode.scrollHeight
    : null;
  const implicitPrevScrollTop = isImplicitPrepend ? liveNode.scrollTop : null;

  const scrollContainerRef = useCallback((node: HTMLDivElement | null) => {
    containerNodeRef.current = node;
    setScrollContainer(node);
  }, []);

  const clearProgrammaticLock = useCallback(() => {
    programmaticRef.current = false;
    if (programmaticTimerRef.current !== null && typeof window !== 'undefined') {
      window.clearTimeout(programmaticTimerRef.current);
      programmaticTimerRef.current = null;
    }
  }, []);

  const preparePrependAnchor = useCallback(() => {
    clearProgrammaticLock();
    followingRef.current = false;
    setIsFollowing(false);
    const el = containerNodeRef.current;
    if (!el) return;
    pendingPrependRef.current = {
      sessionId,
      prevScrollHeight: el.scrollHeight,
      prevScrollTop: el.scrollTop,
      explicit: true,
    };
  }, [clearProgrammaticLock, sessionId]);

  const computeActiveTurn = useCallback((): number | undefined => {
    const container = containerNodeRef.current;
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
    const el = containerNodeRef.current;
    if (!el) return;
    const scrollable = el.scrollHeight > el.clientHeight;
    const distFromBottom = Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight);
    if (programmaticRef.current) {
      if (distFromBottom <= BOTTOM_FOLLOW_THRESHOLD_PX) {
        clearProgrammaticLock();
      }
    } else if (scrollable && distFromBottom <= BOTTOM_FOLLOW_THRESHOLD_PX) {
      if (!followingRef.current) {
        followingRef.current = true;
        setIsFollowing(true);
      }
    } else if (followingRef.current && distFromBottom > BOTTOM_FOLLOW_THRESHOLD_PX * 2) {
      followingRef.current = false;
      setIsFollowing(false);
    }
    setShowScrollBottom(!followingRef.current && distFromBottom > JUMP_BUTTON_THRESHOLD_PX);
    if (sessionId && scrollable) {
      cacheScrollState(sessionId, {
        scrollTop: el.scrollTop,
        pinnedToBottom: followingRef.current,
      });
    }
    if (
      pendingPrependRef.current &&
      pendingPrependRef.current.explicit &&
      pendingPrependRef.current.sessionId === sessionId
    ) {
      pendingPrependRef.current.prevScrollHeight = el.scrollHeight;
      pendingPrependRef.current.prevScrollTop = el.scrollTop;
    }
    committedSnapshotRef.current = {
      sessionId,
      oldestEventSeq: committedSnapshotRef.current.oldestEventSeq,
      scrollHeight: el.scrollHeight,
      scrollTop: el.scrollTop,
    };
    const nextActive = computeActiveTurn();
    if (nextActive !== undefined) {
      setActiveTurn((prev) => (prev === nextActive ? prev : nextActive));
    }
  }, [clearProgrammaticLock, computeActiveTurn, sessionId]);

  // Adjust scrollTop synchronously before paint when older paginated events prepend.
  // The anchor is the explicit one captured by `preparePrependAnchor` or, for
  // implicit prepends, the pre-commit geometry read during this render.
  useLayoutEffect(() => {
    const el = containerNodeRef.current;
    const prevSnap = committedSnapshotRef.current;
    if (pendingPrependRef.current && pendingPrependRef.current.sessionId !== sessionId) {
      pendingPrependRef.current = null;
    }
    const didPrependOlder =
      prevSnap.sessionId === sessionId &&
      prevSnap.oldestEventSeq !== null &&
      normalizedOldestSeq !== null &&
      normalizedOldestSeq < prevSnap.oldestEventSeq;

    const pending: PendingPrependAnchor | null =
      pendingPrependRef.current ??
      (implicitPrevScrollHeight !== null && implicitPrevScrollTop !== null
        ? {
            sessionId,
            prevScrollHeight: implicitPrevScrollHeight,
            prevScrollTop: implicitPrevScrollTop,
            explicit: false,
          }
        : null);
    if (didPrependOlder && el && pending) {
      pendingPrependRef.current = null;
      const delta = el.scrollHeight - pending.prevScrollHeight;
      if (delta > 0) {
        el.scrollTop = pending.prevScrollTop + delta;
      }
      followingRef.current = false;
      setIsFollowing(false);
      committedSnapshotRef.current = {
        sessionId,
        oldestEventSeq: normalizedOldestSeq,
        scrollHeight: el.scrollHeight,
        scrollTop: el.scrollTop,
      };
      syncScrollMetrics();
      return;
    }

    committedSnapshotRef.current = {
      sessionId,
      oldestEventSeq: normalizedOldestSeq,
      scrollHeight: el?.scrollHeight ?? 0,
      scrollTop: el?.scrollTop ?? 0,
    };
  }, [normalizedOldestSeq, scrollContainer, sessionId, syncScrollMetrics, turnCount]);

  const scrollToBottom = useCallback(
    (behavior: ScrollBehavior = 'smooth') => {
      const el = containerNodeRef.current;
      if (!el) return;
      clearProgrammaticLock();
      pendingPrependRef.current = null;
      followingRef.current = true;
      setIsFollowing(true);
      setShowScrollBottom(false);
      programmaticRef.current = true;
      if (typeof el.scrollTo === 'function') {
        el.scrollTo({ top: el.scrollHeight, behavior });
      } else {
        el.scrollTop = el.scrollHeight;
      }
      if (behavior === 'smooth' && typeof window !== 'undefined') {
        programmaticTimerRef.current = window.setTimeout(() => {
          clearProgrammaticLock();
          syncScrollMetrics();
        }, 450);
      } else if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          clearProgrammaticLock();
          syncScrollMetrics();
        });
      } else {
        clearProgrammaticLock();
      }
    },
    [clearProgrammaticLock, syncScrollMetrics],
  );

  const scrollToTurn = useCallback(
    (turnNum: number) => {
      const container = containerNodeRef.current;
      const target =
        container?.querySelector<HTMLElement>(`[data-turn-anchor="${turnNum}"]`) ??
        document.getElementById(`timeline-turn-${turnNum}`);
      if (!target) return;
      clearProgrammaticLock();
      followingRef.current = false;
      setIsFollowing(false);
      setActiveTurn(turnNum);
      if (typeof target.scrollIntoView === 'function') {
        target.scrollIntoView({ behavior: 'smooth', block: 'start' });
      }
    },
    [clearProgrammaticLock],
  );

  // Restore scroll anchor on session switch or snap to bottom on first visit
  useEffect(() => {
    if (!scrollContainer) {
      lastSessionRef.current = null;
      return;
    }
    if (turnCount === 0) return;
    if (lastSessionRef.current === sessionId) return;
    lastSessionRef.current = sessionId;
    pendingPrependRef.current = null;

    const saved = sessionId ? sessionScrollCache.get(sessionId) : undefined;
    if (saved && !saved.pinnedToBottom) {
      clearProgrammaticLock();
      followingRef.current = false;
      setIsFollowing(false);
      scrollContainer.scrollTop = saved.scrollTop;
      syncScrollMetrics();
    } else {
      scrollToBottom('auto');
    }
  }, [clearProgrammaticLock, scrollContainer, scrollToBottom, sessionId, syncScrollMetrics, turnCount]);

  // Auto-follow when new content arrives while pinned to bottom
  useEffect(() => {
    if (!scrollContainer || turnCount === 0) return;
    if (followingRef.current) {
      programmaticRef.current = true;
      scrollContainer.scrollTop = scrollContainer.scrollHeight;
      if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          clearProgrammaticLock();
          syncScrollMetrics();
        });
      } else {
        clearProgrammaticLock();
      }
    } else {
      syncScrollMetrics();
    }
  }, [clearProgrammaticLock, contentSignal, isStreaming, scrollContainer, syncScrollMetrics, turnCount]);

  // Attach scroll + user-detachment listeners (`wheel`, `pointerdown`, `touchstart`) whenever scrollContainer mounts
  useEffect(() => {
    if (!scrollContainer) return undefined;

    const detach = (): void => {
      clearProgrammaticLock();
      if (followingRef.current) {
        followingRef.current = false;
        setIsFollowing(false);
      }
    };

    // A deliberate jump to an older tool must win over incoming stream deltas.
    const onReviewFocus = (event: FocusEvent): void => {
      if (event.target instanceof Element && event.target.closest('[data-review-target]')) detach();
    };

    const onWheel = (ev: WheelEvent): void => {
      if (ev.deltaY < 0) detach();
    };

    const onPointerDown = (ev: PointerEvent): void => {
      const target = ev.target;
      if (
        target instanceof Element &&
        target.closest('button, a, input, select, textarea, [role="button"]')
      ) {
        return;
      }
      detach();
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

    scrollContainer.addEventListener('focusin', onReviewFocus);
    scrollContainer.addEventListener('wheel', onWheel, { passive: true });
    scrollContainer.addEventListener('pointerdown', onPointerDown, { passive: true });
    scrollContainer.addEventListener('touchstart', detach, { passive: true });
    scrollContainer.addEventListener('scroll', onScroll, { passive: true });

    return () => {
      scrollContainer.removeEventListener('focusin', onReviewFocus);
      scrollContainer.removeEventListener('wheel', onWheel);
      scrollContainer.removeEventListener('pointerdown', onPointerDown);
      scrollContainer.removeEventListener('touchstart', detach);
      scrollContainer.removeEventListener('scroll', onScroll);
      if (rafRef.current !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
      clearProgrammaticLock();
    };
  }, [clearProgrammaticLock, scrollContainer, syncScrollMetrics]);

  return {
    scrollContainerRef,
    isFollowing,
    showScrollBottom,
    activeTurn,
    scrollToBottom,
    scrollToTurn,
    preparePrependAnchor,
  };
}
