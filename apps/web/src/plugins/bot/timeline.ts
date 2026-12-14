import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

import { errorText, mergeMessages, type BotClient } from './client';

import type { BotEnvelope } from '@/generated/BotEnvelope';

// Conversation and exchange components are keyed by their scope. The server
// returns ascending pages. The scrolling cursor is independent of live polling.
export function useTimeline(live: BotEnvelope[], page: BotClient['page'], query: string) {
  const [history, setHistory] = useState<BotEnvelope[]>([]);
  const [before, setBefore] = useState<number>();
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const request = useRef<AbortController | null>(null);
  const load = useCallback(async (cursor?: number) => {
    request.current?.abort();
    const abort = new AbortController();
    request.current = abort;
    setLoading(true);
    setError('');
    try {
      const entries = await page(query, cursor, abort.signal);
      if (abort.signal.aborted) return;
      setHistory(prev => mergeMessages(entries, prev));
      setBefore(entries.length === 50 ? entries[0].seq : undefined);
    } catch (e) {
      if (!abort.signal.aborted) setError(errorText(e));
    } finally {
      if (!abort.signal.aborted) setLoading(false);
    }
  }, [page, query]);
  useEffect(() => {
    void load();
    return () => request.current?.abort();
  }, [load]);
  const messages = useMemo(() => mergeMessages(history, live), [live, history]);
  return { messages, error, loading, more: before != null, fetchOlder: () => void load(before) };
}

// A visibility change, switching to an exchange, or an overlay can prevent the
// newest message from reaching the user. Never use the account revision here.
export function useReadCursor(
  viewport: React.RefObject<HTMLElement | null>, control: BotClient['control'],
  conversation: string, messages: BotEnvelope[], enabled: boolean,
) {
  const seen = useRef(0);
  const pending = useRef(0);
  useEffect(() => {
    const root = viewport.current;
    if (!root || !enabled || !messages.length) return;
    let observer: IntersectionObserver | undefined;
    let active = true;
    const overlay = () => !!root.closest('.bot-app')?.querySelector('dialog[open]');
    const mark = (seq: number) => {
      if (!active || document.hidden || overlay() || !seq || seq <= Math.max(seen.current, pending.current)) return;
      pending.current = seq;
      void control({ task_id: '', action: 'read', text: conversation, through_seq: seq }).then(ok => {
        if (ok) seen.current = Math.max(seen.current, seq);
        if (pending.current === seq) pending.current = 0;
      });
    };
    function track() {
      observer?.disconnect();
      if (document.hidden || overlay() || !root) return;
      const entries = root.querySelectorAll<HTMLElement>('[data-bot-seq]');
      if (!window.IntersectionObserver) {
        const box = root.getBoundingClientRect();
        let last = 0;
        for (const item of entries) {
          const bounds = item.getBoundingClientRect();
          if (bounds.bottom >= box.top && bounds.top <= box.bottom) last = Number(item.dataset.botSeq);
        }
        mark(last);
        return;
      }
      observer = new IntersectionObserver(records => {
        let last = 0;
        for (const item of records) {
          if (item.isIntersecting) last = Math.max(last, Number((item.target as HTMLElement).dataset.botSeq));
        }
        mark(last);
      }, { root });
      for (const item of entries) observer.observe(item);
    }
    track();
    document.addEventListener('visibilitychange', track);
    document.addEventListener('bot-modal-change', track);
    return () => {
      active = false;
      observer?.disconnect();
      document.removeEventListener('visibilitychange', track);
      document.removeEventListener('bot-modal-change', track);
    };
  }, [control, conversation, enabled, messages, viewport]);
}
