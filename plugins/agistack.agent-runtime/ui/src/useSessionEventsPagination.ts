import { useCallback, useEffect, useRef } from 'react';
import type React from 'react';

import {
  DEFAULT_EVENTS_PAGE_LIMIT,
  type AgentRuntimeClient,
} from './agentRuntimeClient';
import {
  getSessionStoreResetEpoch,
  useSessionStore,
  type SessionEventsPaginationMeta,
} from './sessionStore';

import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { HostRuntimeBridgeApi } from '@agistack/plugin-ui-sdk';

export interface UseSessionEventsPaginationArgs {
  readonly client: AgentRuntimeClient;
  readonly hostRuntime: HostRuntimeBridgeApi;
  readonly translate?: (key: string) => string;
  readonly selectSeqRef: React.MutableRefObject<number>;
  readonly prependOlderEvents: (
    sessionId: string,
    olderEvents: SessionEventDto[],
    pagination: SessionEventsPaginationMeta,
  ) => void;
  readonly setLoadingOlderEvents: (sessionId: string, loading: boolean) => void;
}

export interface UseSessionEventsPaginationResult {
  readonly invalidateSessionPagination: (sessionId?: string) => void;
  /**
   * Loads the next older page. `onStart` runs synchronously only when a request
   * actually starts (not when refused as a no-op, in flight, or hydrating).
   */
  readonly handleLoadOlderEvents: (sessionId?: string, onStart?: () => void) => Promise<void>;
  /**
   * Marks a latest-page hydrate as pending for `sessionId`. Invalidates any
   * in-flight older-page request and refuses new ones until the returned token
   * is passed to `endSessionHydrate`, because the cached `hasMore`/`oldestSeq`
   * cursor still belongs to the previous visit while the fetch is pending.
   */
  readonly beginSessionHydrate: (sessionId: string) => number;
  readonly endSessionHydrate: (sessionId: string, token: number) => void;
}

/**
 * Race-guarded backward session-events pagination hook.
 * Protects against concurrent double-clicks, rapid A -> B -> A session switches,
 * session deletion, store resets, and unmounts using a synchronous per-session
 * mutex + monotonic per-session generation counter.
 */
export function useSessionEventsPagination({
  client,
  hostRuntime,
  translate,
  selectSeqRef,
  prependOlderEvents,
  setLoadingOlderEvents,
}: UseSessionEventsPaginationArgs): UseSessionEventsPaginationResult {
  const mountedRef = useRef(true);
  const inFlightSessionsRef = useRef<Set<string>>(new Set());
  const paginationGenBySessionRef = useRef<Map<string, number>>(new Map());
  const hydrateTokenRef = useRef(0);
  const hydratingSessionsRef = useRef<Map<string, number>>(new Map());

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      for (const sid of paginationGenBySessionRef.current.keys()) {
        paginationGenBySessionRef.current.set(
          sid,
          (paginationGenBySessionRef.current.get(sid) ?? 0) + 1,
        );
      }
      inFlightSessionsRef.current.clear();
      hydratingSessionsRef.current.clear();
    };
  }, []);

  const invalidateSessionPagination = useCallback(
    (sessionId?: string) => {
      if (sessionId) {
        const nextGen = (paginationGenBySessionRef.current.get(sessionId) ?? 0) + 1;
        paginationGenBySessionRef.current.set(sessionId, nextGen);
        inFlightSessionsRef.current.delete(sessionId);
        if (mountedRef.current) {
          setLoadingOlderEvents(sessionId, false);
        }
        return;
      }
      const tracked = new Set<string>([
        ...paginationGenBySessionRef.current.keys(),
        ...inFlightSessionsRef.current.keys(),
      ]);
      for (const sid of tracked) {
        paginationGenBySessionRef.current.set(
          sid,
          (paginationGenBySessionRef.current.get(sid) ?? 0) + 1,
        );
        if (mountedRef.current) {
          setLoadingOlderEvents(sid, false);
        }
      }
      inFlightSessionsRef.current.clear();
    },
    [setLoadingOlderEvents],
  );

  const handleLoadOlderEvents = useCallback(
    async (explicitSessionId?: string, onStart?: () => void): Promise<void> => {
      const store = useSessionStore.getState();
      const sid = explicitSessionId ?? store.activeSessionId;
      if (!sid) return;

      const hasMore = Boolean(store.hasMoreEventsBySession[sid]);
      const existingEvents = store.eventsBySession[sid] ?? [];
      const beforeSeq =
        store.oldestEventSeqBySession[sid] ??
        (existingEvents.length > 0 ? existingEvents[0].seq : null);

      if (!hasMore || beforeSeq === null || beforeSeq <= 0) {
        return;
      }
      if (inFlightSessionsRef.current.has(sid)) {
        return;
      }
      if (hydratingSessionsRef.current.has(sid)) {
        // The cursor above is from a previous visit; the latest page is still
        // being fetched and will replace it. Prepending onto it would leave a gap.
        return;
      }

      inFlightSessionsRef.current.add(sid);
      const reqGen = (paginationGenBySessionRef.current.get(sid) ?? 0) + 1;
      paginationGenBySessionRef.current.set(sid, reqGen);
      const reqSelectSeq = selectSeqRef.current;
      const reqResetEpoch = getSessionStoreResetEpoch();

      onStart?.();
      setLoadingOlderEvents(sid, true);

      const isStale = (): boolean =>
        !mountedRef.current ||
        paginationGenBySessionRef.current.get(sid) !== reqGen ||
        selectSeqRef.current !== reqSelectSeq ||
        getSessionStoreResetEpoch() !== reqResetEpoch ||
        useSessionStore.getState().activeSessionId !== sid;

      try {
        const page = await client.getEventsPage(sid, {
          beforeSeq,
          limit: DEFAULT_EVENTS_PAGE_LIMIT,
        });
        if (isStale()) return;
        prependOlderEvents(sid, page.events, {
          hasMore: page.hasMore,
          oldestSeq: page.oldestSeq,
        });
      } catch {
        if (isStale()) return;
        const key = 'timeline.loadOlderEventsFailed';
        const label = translate?.(key);
        hostRuntime.notify(label && label !== key ? label : 'Failed to load earlier messages');
      } finally {
        if (paginationGenBySessionRef.current.get(sid) === reqGen) {
          inFlightSessionsRef.current.delete(sid);
          if (mountedRef.current && getSessionStoreResetEpoch() === reqResetEpoch) {
            setLoadingOlderEvents(sid, false);
          }
        }
      }
    },
    [client, hostRuntime, prependOlderEvents, selectSeqRef, setLoadingOlderEvents, translate],
  );

  const beginSessionHydrate = useCallback(
    (sessionId: string): number => {
      invalidateSessionPagination(sessionId);
      hydrateTokenRef.current += 1;
      const token = hydrateTokenRef.current;
      hydratingSessionsRef.current.set(sessionId, token);
      return token;
    },
    [invalidateSessionPagination],
  );

  const endSessionHydrate = useCallback((sessionId: string, token: number): void => {
    if (hydratingSessionsRef.current.get(sessionId) === token) {
      hydratingSessionsRef.current.delete(sessionId);
    }
  }, []);

  return {
    invalidateSessionPagination,
    handleLoadOlderEvents,
    beginSessionHydrate,
    endSessionHydrate,
  };
}
