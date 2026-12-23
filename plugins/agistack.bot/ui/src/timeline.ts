import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';

import { errorText, mergeMessages, type BotClient } from './client';

import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';

const windowSize = 300;
interface WindowPage { rows:BotEnvelope[]; more:boolean; archived:boolean }

function latestPage(items: BotEnvelope[], more: boolean): WindowPage {
  return {rows:items.slice(-windowSize), more:more || items.length > windowSize, archived:false};
}

// Conversation and exchange components are keyed by their scope. Keep a
// contiguous window. When paging would evict the tail, keep the reader in
// history until they explicitly return to the latest page.
export function useTimeline(live: BotEnvelope[], page: BotClient['page'], query: string) {
  const [history, setHistory] = useState(() => latestPage(live, false));
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const request = useRef<AbortController | null>(null);
  const anchor = useRef<string | undefined>(undefined);
  const latest = useRef(live);
  latest.current = live;
  useLayoutEffect(() => {
    setHistory(prev => {
      if (prev.archived || !live.length) return prev;
      const floor = prev.more ? prev.rows[0]?.seq ?? 0 : 0;
      const merged = mergeMessages(prev.rows,live.filter(item => item.seq >= floor));
      const next = latestPage(merged,prev.more);
      if (anchor.current && prev.rows.some(item => item.message_id === anchor.current) &&
          !next.rows.some(item => item.message_id === anchor.current)) {
        return {...prev,archived:true};
      }
      return next.rows.length === prev.rows.length && next.rows.every((row,i) =>
        row.message_id === prev.rows[i].message_id) ? prev : next;
    });
  },[live]);

  const load = useCallback(async (cursor?: number) => {
    request.current?.abort();
    const abort = new AbortController();
    request.current = abort;
    setLoading(true);
    setError('');
    try {
      const entries = await page(query, cursor, abort.signal);
      if (abort.signal.aborted) return;
      if (cursor == null) {
        const floor = entries.length === 50 ? entries[0].seq : 0;
        const tail = latest.current.filter(item => item.seq >= floor);
        setHistory(latestPage(mergeMessages(entries, tail), entries.length === 50));
      } else {
        setHistory(prev => {
          // A proxy replaying the same page must terminate a bookmark search.
          if (entries.length && entries[0].seq >= cursor) return {...prev, more:false};
          const rows = mergeMessages(entries,prev.rows);
          return {rows:rows.slice(0,windowSize), more:entries.length === 50,
            archived:prev.archived || rows.length > windowSize};
        });
      }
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
  return {messages:history.rows, error, loading, more:history.more, archived:history.archived, anchor,
    reloadLatest: () => load(), fetchOlder: () => void load(history.more ? history.rows[0]?.seq : undefined)};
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

export interface Location {
  messageId?: string;
  taskId?: string;
  seq?: number;
}

interface Bookmark {
  messageId: string;
  offset: number;
}
export type Bookmarks = Map<string, Bookmark>;

// Bind to a message, not its list index. Both prepending old pages and late
// replies may change the number of entries between the viewport and the tail.
export function useReadingPosition(
  viewport: React.RefObject<HTMLDivElement | null>,
  timeline: ReturnType<typeof useTimeline>,
  bookmarks: Bookmarks,
  scope: string,
  visible: boolean,
  jump?: Location,
) {
  const [detached, detach] = useState(() => bookmarks.has(scope));
  const [seeking, seek] = useState(() => bookmarks.has(scope) || !!jump);
  const [missing, setMissing] = useState(false);
  const pending = useRef<Location | undefined>(bookmarks.get(scope));
  const lastJump = useRef<Location | undefined>(undefined);

  function remember() {
    const el = viewport.current;
    if (!el || !visible || pending.current) return;
    const away = timeline.archived || el.scrollHeight - el.scrollTop - el.clientHeight >= 60;
    detach(away);
    if (!away) {
      bookmarks.delete(scope);
      timeline.anchor.current = undefined;
      return;
    }
    const top = el.getBoundingClientRect().top;
    for (const row of el.querySelectorAll<HTMLElement>('[data-message-id]')) {
      const box = row.getBoundingClientRect();
      if (box.bottom > top) {
        timeline.anchor.current = row.dataset.messageId;
        bookmarks.set(scope, { messageId:row.dataset.messageId!, offset:box.top - top });
        break;
      }
    }
  }

  // A panel resize, browser zoom or a taller composer can reflow the thread
  // without any new messages arriving. Honor the same reader's anchor.
  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el || !visible || typeof ResizeObserver === 'undefined') return;
    let width = el.clientWidth;
    let height = el.clientHeight;
    const observer = new ResizeObserver(() => {
      if (pending.current || !el.clientHeight || (el.clientWidth === width && el.clientHeight === height)) return;
      width = el.clientWidth;
      height = el.clientHeight;
      const anchor = bookmarks.get(scope);
      if (!anchor) {
        el.scrollTop = el.scrollHeight;
        return;
      }
      const row = Array.from(el.querySelectorAll<HTMLElement>('[data-message-id]'))
        .find(node => node.dataset.messageId === anchor.messageId);
      if (row) el.scrollTop += row.getBoundingClientRect().top - el.getBoundingClientRect().top - anchor.offset;
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [visible, scope, bookmarks, viewport]);

  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el || !visible) return;
    if (jump && jump !== lastJump.current) {
      lastJump.current = jump;
      pending.current = jump;
      setMissing(false);
      seek(true);
      if (timeline.archived) {
        timeline.anchor.current = undefined;
        void timeline.reloadLatest();
        return;
      }
    }
    const position = bookmarks.get(scope);
    const target: Location | undefined = pending.current ?? position;
    if (!target) {
      el.scrollTop = el.scrollHeight;
      return;
    }
    const row = Array.from(el.querySelectorAll<HTMLElement>('[data-message-id]')).find(node =>
      target.messageId
        ? node.dataset.messageId === target.messageId
        : target.seq != null
          ? node.dataset.botSeq === String(target.seq)
          : node.dataset.botTask === target.taskId);
    if (!row) {
      if (!pending.current || timeline.loading || timeline.error) return;
      if (timeline.more) {
        timeline.fetchOlder();
        return;
      }
      if (target === position) bookmarks.delete(scope);
      setMissing(true);
    } else if (target === position) {
      timeline.anchor.current = position.messageId;
      const delta = row.getBoundingClientRect().top - el.getBoundingClientRect().top - position.offset;
      if (Math.abs(delta) > 0.5) el.scrollTop += delta;
    } else {
      row.scrollIntoView?.({block:'center'});
      row.focus({preventScroll:true});
    }
    if (pending.current) {
      pending.current = undefined;
      seek(false);
      if (target !== position && row) remember();
    }
  }, [timeline.messages, timeline.loading, timeline.more, timeline.error, visible, jump]);

  function latest() {
    pending.current = undefined;
    bookmarks.delete(scope);
    seek(false);
    detach(false);
    setMissing(false);
    if (viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
  }
  return {remember, detached:detached || timeline.archived, seeking, missing, latest};
}
