import { checkpointHintKeys } from './budget';
import { lookupBotMessage } from './i18n';
import { useCallback, useEffect, useRef, useState } from 'react';

import { botNotices } from './botNotices';
import { acknowledgedControl, useControlReceipts } from './useControlReceipts';
import { useRecoveryStore } from './recovery';
import type { FailureInfo } from '@agistack/plugin-contracts/generated/FailureInfo';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { BotAcpPaths } from '@agistack/bot-contracts/generated/BotAcpPaths';
import type { BotAcpSelection } from '@agistack/bot-contracts/generated/BotAcpSelection';
import type { BotBatchModelRequest } from '@agistack/bot-contracts/generated/BotBatchModelRequest';
import type { BotBatchModelResult } from '@agistack/bot-contracts/generated/BotBatchModelResult';
import type { BotBoardTask } from '@agistack/bot-contracts/generated/BotBoardTask';
import type { BotBoardTaskCommand } from '@agistack/bot-contracts/generated/BotBoardTaskCommand';
import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotFolder } from '@agistack/bot-contracts/generated/BotFolder';
import type { BotGroupGoal } from '@agistack/bot-contracts/generated/BotGroupGoal';
import type { BotGroupGoalCommand } from '@agistack/bot-contracts/generated/BotGroupGoalCommand';
import type { BotGroupTodo } from '@agistack/bot-contracts/generated/BotGroupTodo';
import type { BotGroupTodoCommand } from '@agistack/bot-contracts/generated/BotGroupTodoCommand';
import type { BotControl } from '@agistack/bot-contracts/generated/BotControl';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotMessage } from '@agistack/bot-contracts/generated/BotMessage';
import type { BotMemory } from '@agistack/bot-contracts/generated/BotMemory';
import type { BotMemoryControl } from '@agistack/bot-contracts/generated/BotMemoryControl';
import type { BotMemoryJournalEntry } from '@agistack/bot-contracts/generated/BotMemoryJournalEntry';
import type { BotMemoryReceipt } from '@agistack/bot-contracts/generated/BotMemoryReceipt';
import type { BotMemoryScope } from '@agistack/bot-contracts/generated/BotMemoryScope';
import type { BotMemoryUndoCommand } from '@agistack/bot-contracts/generated/BotMemoryUndoCommand';
import type { BotPrivateArchive } from '@agistack/bot-contracts/generated/BotPrivateArchive';
import type { BotReceipt } from '@agistack/bot-contracts/generated/BotReceipt';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotRoomStopCommand } from '@agistack/bot-contracts/generated/BotRoomStopCommand';
import type { BotRoutine } from '@agistack/bot-contracts/generated/BotRoutine';
import type { BotRoutineControl } from '@agistack/bot-contracts/generated/BotRoutineControl';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';
import type { BotSearchResult } from '@agistack/bot-contracts/generated/BotSearchResult';
import type { BotSection } from '@agistack/bot-contracts/generated/BotSection';
import type { BotSectionCommand } from '@agistack/bot-contracts/generated/BotSectionCommand';
import type { BotSideAskRequest } from '@agistack/bot-contracts/generated/BotSideAskRequest';
import type { BotSideChat } from '@agistack/bot-contracts/generated/BotSideChat';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { BotUsageRange } from '@agistack/bot-contracts/generated/BotUsageRange';
import type { BotUsageReport } from '@agistack/bot-contracts/generated/BotUsageReport';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export function draftBot(): BotDefinition {
  return {
    id: '', version: 0, name: '', avatar: '', description: '', role: '', instructions: '', greeting: '',
    provider: '', model: '', reasoning: '', context_tokens: 16000, memory: '', skills: [],
    autonomous: true, workspace: '', approval_mode: 'ask_before_action', tools: [], preapproved: [], allow_network: false, allow_public_links: false, targets: [], concurrency: 3,
    max_depth: 3, timeout_seconds: 0, token_budget: 0, disabled: false, archived: false, introduce: true, muted: false,
  };
}

export function memberMentions(text: string, members: BotDefinition[]): string[] {
  return members.filter(({name}) => {
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    return new RegExp('(?:^|[\\s，。!?！？、,])@' + escaped + '(?=$|[\\s，。!?！？、,:：.])', 'u').test(text);
  }).map(({id}) => id);
}

export function isActive(task: BotTask) {
  return !task.tracking_stopped && !['completed', 'cancelled', 'failed'].includes(task.state);
}

export function inChat(event: BotEnvelope) {
  if (event.visible != null) return event.visible;
  // Older snapshots did not have per-message visibility.
  return (event.to === 'user' || event.from === 'user')
    && !['task.accepted', 'task.progress', 'task.cancel'].includes(event.type);
}

export function mergeMessages(earlier: BotEnvelope[], later: BotEnvelope[]) {
  if (!later.length) return earlier;
  const messages = new Map(earlier.map(item => [item.message_id, item]));
  for (const item of later) messages.set(item.message_id, item);
  return [...messages.values()].sort((a, b) => a.seq - b.seq);
}

export function nameFor(target: string, bots: BotDefinition[]) {
  return bots.find((item) => 'bot:' + item.id === target)?.name ?? target;
}

export function combine(current: BotSnapshot, change: BotSnapshot): BotSnapshot {
  if (change.revision <= current.revision) return current;
  const tasks = new Map(current.tasks.map((item) => [item.task_id, item]));
  for (const item of change.tasks) {
    const previous = tasks.get(item.task_id);
    if (previous?.revision != null && (item.revision == null || item.revision < previous.revision)) continue;
    tasks.set(item.task_id, item);
  }
  const all = [...tasks.values()];
  // Keep every member of open trees, including completed peers needed for
  // review. Closed trees and ordinary events are recoverable by conversation.
  const open = new Set(all.filter(t => isActive(t) || t.state === 'unknown').map(t => t.root_task_id));
  const closed = all.filter(t => !open.has(t.root_task_id));
  const recent = new Set(closed.sort((a,b) => (b.revision ?? 0) - (a.revision ?? 0))
    .slice(0,256).map(t => t.task_id));
  const kept = all.filter(t => open.has(t.root_task_id) || recent.has(t.task_id));
  const mergedBase = {
    ...change,
    sections: change.sections ?? current.sections,
    private_archives: change.private_archives ?? current.private_archives,
    inbox: change.inbox ?? current.inbox,
    unread_by_conversation: change.unread_by_conversation ?? current.unread_by_conversation,
  };
  const messages = mergeMessages(current.messages, change.messages);
  if (messages.length <= 512) return { ...mergedBase, tasks: kept, messages };
  // Only the latest outstanding action per task needs to survive eviction.
  const pending = new Map<string, BotEnvelope>();
  for (const event of messages) {
    const state = tasks.get(event.task_id)?.state;
    if ((state === 'waiting_input' && event.type === 'task.input_required') ||
        (state === 'waiting_approval' && event.type === 'task.approval_required') ||
        (state === 'unknown' && event.type === 'task.progress')) pending.set(event.task_id, event);
  }
  return { ...mergedBase, tasks: kept, messages: messages.filter((event, i) =>
    i >= messages.length - 512 || pending.get(event.task_id) === event) };
}

function executing(snapshot: BotSnapshot | null) {
  return snapshot?.tasks.some(task => isActive(task) &&
    !['waiting_approval','waiting_input','unknown'].includes(task.state));
}

export function statusOf(e: unknown) {
  return e && typeof e === 'object' && 'status' in e && typeof e.status === 'number' ? e.status : 0;
}

export function resolveLocale(sdk?: Pick<PluginUiSdk, 'scope'>): string {
  const scoped = sdk?.scope?.getSnapshot?.()?.locale;
  if (scoped) return scoped;
  return typeof document !== 'undefined' && document.documentElement.lang
    ? document.documentElement.lang : 'en';
}

export function errorText(e: unknown, locale?: string) {
  const resolved = locale || resolveLocale();
  const code = (e as { failure?: FailureInfo } | null)?.failure?.code;
  if (code && Object.hasOwn(checkpointHintKeys, code)) {
    return lookupBotMessage(resolved, checkpointHintKeys[code as keyof typeof checkpointHintKeys]);
  }
  if (code === 'MEMORY_FULL') {
    return lookupBotMessage(resolved, 'bot.error.memoryFull');
  }
  if (code === 'MEMORY_SECRET_REJECTED') {
    return lookupBotMessage(resolved, 'bot.error.memorySecretRejected');
  }
  if (code === 'MEMORY_ALREADY_UNDONE') {
    return lookupBotMessage(resolved, 'bot.error.memoryAlreadyUndone');
  }
  if (code === 'BOT_BUSY') {
    return lookupBotMessage(resolved, 'bot.error.botBusy');
  }
  if (code === 'SIDE_CHAT_NOT_FOUND') {
    return lookupBotMessage(resolved, 'bot.error.sideChatNotFound');
  }
  if (code === 'INVALID_SIDE_ANSWER') {
    return lookupBotMessage(resolved, 'bot.error.invalidSideAnswer');
  }
  switch (statusOf(e)) {
    case 400: return lookupBotMessage(resolved, 'bot.error.badRequest');
    case 401: return lookupBotMessage(resolved, 'bot.error.unauthorized');
    case 403: return lookupBotMessage(resolved, 'bot.error.forbidden');
    case 409: return lookupBotMessage(resolved, 'bot.error.conflict');
    case 429: return lookupBotMessage(resolved, 'bot.error.rateLimited');
    default: return lookupBotMessage(resolved, 'bot.error.generic');
  }
}

function hasNewMemoryUpdate(before: BotSnapshot | null, next: BotSnapshot): boolean {
  if (!before || next.revision <= before.revision || !next.messages?.length) return false;
  let beforeMaxSeq = 0;
  const seenIds = new Set<string>();
  for (const m of before.messages) {
    if (m.seq > beforeMaxSeq) beforeMaxSeq = m.seq;
    seenIds.add(m.message_id);
  }
  return next.messages.some(
    (m) =>
      m.type === 'task.progress' &&
      (m.payload?.progress_code === 'memory_updated' || m.payload?.text === 'Memory updated') &&
      m.seq > beforeMaxSeq &&
      !seenIds.has(m.message_id),
  );
}

/** Subscribe to scoped SSE /stream when available, with automatic /events long-poll fallback. */
export function useBotClient(sdk: PluginUiSdk) {
  const controlStore = useRecoveryStore('controls');
  const [reconnected, setReconnected] = useState(0);
  const failures = useRef(0);
  const http = useRef(sdk.routes);
  http.current = sdk.routes;
  const current = useRef<BotSnapshot | null>(null);
  const [data, setData] = useState<BotSnapshot | null>(null);
  const [offline, setOffline] = useState('');
  const [error, setError] = useState('');
  const [memoryUpdatedAt, setMemoryUpdatedAt] = useState(0);
  const controller = useRef<AbortController | null>(null);
  const streamController = useRef<AbortController | null>(null);
  const sseSupported = useRef(true);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const mounted = useRef(false);
  const refreshRef = useRef<(reset?: boolean, scheduled?: boolean) => Promise<BotSnapshot | null | undefined>>(async () => undefined);

  const startStream = useCallback((revision: number) => {
    const openEventSource = http.current.eventSource;
    if (!mounted.current || document.hidden || !sseSupported.current || typeof openEventSource !== 'function') {
      return false;
    }
    streamController.current?.abort();
    const abort = new AbortController();
    streamController.current = abort;
    const open = async () => {
      if (abort.signal.aborted || !mounted.current) return;
      let receivedFrame = false;
      try {
        const iterable = openEventSource<BotSnapshot>(
          '/stream?after=' + revision,
          { signal: abort.signal, lastEventId: String(revision) },
        );
        for await (const next of iterable) {
          if (abort.signal.aborted || !mounted.current) return;
          receivedFrame = true;
          const before = current.current;
          if (before && next.revision < before.revision) {
            streamController.current = null;
            abort.abort();
            void refreshRef.current(true);
            return;
          }
          setOffline('');
          if (failures.current) setReconnected(n => n + 1);
          failures.current = 0;
          if (before && next.revision === before.revision) {
            if (before.has_more) {
              current.current = { ...before, has_more: false };
              setData(current.current);
            }
            continue;
          }
          const memoryUpdated = hasNewMemoryUpdate(before, next);
          const merged = before ? combine(before, next) : next;
          current.current = merged;
          setData(merged);
          if (memoryUpdated) setMemoryUpdatedAt(Date.now());
        }
        if (!abort.signal.aborted && mounted.current && streamController.current === abort) {
          streamController.current = null;
          timer.current = setTimeout(() => void refreshRef.current(false, true), 250);
        }
      } catch (e) {
        if (abort.signal.aborted || !mounted.current) return;
        if ((e as {failure?:FailureInfo})?.failure?.code === 'STREAM_IN_USE') {
          poll();
          return;
        }
        streamController.current = null;
        const status = statusOf(e);
        if (!receivedFrame && status !== 401 && status !== 403) {
          sseSupported.current = false;
          if (status === 404 || status === 405 || status === 501) {
            void refreshRef.current(false, true);
          } else {
            const delay = document.hidden ? 12000 : executing(current.current) ? 800 : 3000;
            timer.current = setTimeout(() => void refreshRef.current(false, true), delay);
          }
          return;
        }
        failures.current++;
        if (status === 401 || status === 403) {
          current.current = null;
          setData(null);
        }
        const retry = (!status || [408, 429, 500, 502, 503, 504].includes(status)) && failures.current <= 3;
        setOffline(status === 401 ? 'auth' : status === 403 ? 'permission' : status === 429 ? 'rate'
          : status ? 'service' : retry ? 'reconnecting' : 'offline');
        if (retry && mounted.current) {
          const delay = 1000 * 2 ** (failures.current - 1) * (1 + Math.random() * 0.2);
          timer.current = setTimeout(() => void refreshRef.current(false, true), delay);
        }
      }
    };
    // An HTTP/1 connection occupied by each workspace and its shell can
    // stall even POST /messages. Keep one Bot stream per origin and let
    // other tabs reconcile their own cursors without holding a socket.
    const poll = () => {
      if (abort.signal.aborted || !mounted.current || streamController.current !== abort) return;
      streamController.current = null;
      const delay = executing(current.current) ? 800 : 3000;
      timer.current = setTimeout(() => void refreshRef.current(), delay);
    };
    // Opaque frames delegate the mutex to the host's authenticated SSE bridge.
    if (window.origin !== 'null' && navigator.locks) {
      void navigator.locks.request('agistack.bot.stream', {ifAvailable: true}, lock =>
        lock ? open() : poll()
      ).catch(poll);
    } else {
      void open();
    }
    return true;
  }, []);

  const refresh = useCallback(async (reset = false, scheduled = false) => {
    if (!mounted.current) return;
    clearTimeout(timer.current);
    streamController.current?.abort();
    streamController.current = null;
    let retry = true;
    let retryAfter = 0;
    let before = reset ? null : current.current;
    controller.current?.abort();
    const abort = new AbortController();
    controller.current = abort;
    let negotiated = false;
    const timeout = setTimeout(() => abort.abort('timeout'), 20000);
    try {
      // Yield to the renderer between batches, even on a loopback Host.
      for (let page = 0; page < 4; page++) {
        const wait = scheduled && page === 0 && !document.hidden && !before?.has_more
          ? (executing(before) ? 1500 : 5000) : 0;
        const next: BotSnapshot = await http.current.fetch<BotSnapshot>(
          before ? '/events?after=' + before.revision + '&page=1&wait_ms=' + wait : '/snapshot',
          { signal: abort.signal, cache: 'no-store' },
        );
        if (abort.signal.aborted) return;
        negotiated = typeof next.has_more === 'boolean';
        if (before && next.revision < before.revision) return void refresh(true);
        if (before && next.revision === before.revision && next.has_more) throw new Error('Stalled cursor');
        setOffline('');
        if (failures.current) setReconnected(n => n + 1);
        failures.current = 0;
        if (before && next.revision === before.revision) {
          // A compact idle reply carries no definitions. Retain the cache.
          if (before.has_more) {
            current.current = {...before, has_more:false};
            setData(current.current);
          }
          return current.current;
        }
        const memoryUpdated = hasNewMemoryUpdate(before, next);
        before = before ? combine(before, next) : next;
        current.current = before;
        setData(before);
        if (memoryUpdated) setMemoryUpdatedAt(Date.now());
        if (!next.has_more) break;
      }
      return before;
    } catch (e) {
      if (abort.signal.aborted && abort.signal.reason !== 'timeout') return;
      const status = statusOf(e);
      failures.current++;
      if (status === 401 || status === 403) {
        current.current = null;
        setData(null);
      }
      const hint = (e as { failure?: FailureInfo } | null)?.failure?.retry_after_ms;
      if (typeof hint === 'number' && Number.isFinite(hint)) retryAfter = Math.max(0, hint);
      retry = (!status || [408,429,500,502,503,504].includes(status)) && failures.current <= 3 && retryAfter < 2 ** 31;
      setOffline(status === 401 ? 'auth' : status === 403 ? 'permission' : status === 429 ? 'rate'
        : status ? 'service' : retry ? 'reconnecting' : 'offline');
    } finally {
      clearTimeout(timeout);
      if (retry && mounted.current && abort === controller.current) {
        if (
          !failures.current
          && current.current
          && !current.current.has_more
          && !document.hidden
          && startStream(current.current.revision)
        ) {
          return;
        }
        const delay = failures.current ? 1000 * 2 ** (failures.current - 1) * (1 + Math.random() * 0.2)
          : current.current?.has_more ? 0 : document.hidden ? 12000
          : negotiated ? 150 : executing(current.current) ? 800 : 3000;
        timer.current = setTimeout(() => void refresh(false,true), Math.max(delay, retryAfter));
      }
    }
  }, [startStream]);
  refreshRef.current = refresh;
  useEffect(() => {
    mounted.current = true;
    function visible() {
      if (document.hidden) {
        streamController.current?.abort();
        streamController.current = null;
      } else {
        void refresh();
      }
    }
    void refresh();
    document.addEventListener('visibilitychange', visible);
    window.addEventListener('online', visible);
    return () => {
      mounted.current = false;
      clearTimeout(timer.current);
      controller.current?.abort();
      streamController.current?.abort();
      document.removeEventListener('visibilitychange', visible);
      window.removeEventListener('online', visible);
    };
  }, [refresh]);

  const post = useCallback(async <T,>(
    path: string,
    payload:
      | BotMessage
      | BotControl
      | BotMemoryControl
      | BotMemoryUndoCommand
      | BotDefinition
      | BotRoom
      | BotSectionCommand
      | BotGroupTodoCommand
      | BotBoardTaskCommand
      | BotGroupGoalCommand
      | BotSideAskRequest
      | BotBatchModelRequest
      | BotRoutine
      | BotRoutineControl
      | Record<string, unknown>,
    merge?: (prev: BotSnapshot, saved: T) => BotSnapshot,
  ) => {
    // A local outbox write may have completed after an account switch.
    if (!mounted.current) throw new DOMException('Workspace closed','AbortError');
    const result = await http.current.fetch<T>(path, {
      method: 'POST', body: JSON.stringify(payload),
      signal: path.endsWith('/messages') || path === '/control' ? AbortSignal.timeout(20000) : undefined,
    });
    if (!mounted.current) return result;
    if (merge) {
      if (current.current) {
        const merged = merge(current.current, result);
        current.current = merged;
        setData(merged);
      }
      if (!streamController.current) {
        void refresh(false);
      }
      return result;
    }
    if (!('action' in payload && payload.action === 'read') && !streamController.current) {
      void refresh(false);
    }
    return result;
  }, [refresh]);
  const operation = useCallback(async (id: string) => {
    if (!mounted.current) throw new DOMException('Workspace closed','AbortError');
    const receipt = await http.current.fetch<OperationReceipt>('/operations/' + encodeURIComponent(id),
      {cache:'no-store', signal: AbortSignal.timeout(10000)});
    if (receipt.operation_id !== id) throw new Error('Invalid receipt');
    return receipt;
  }, []);

  const notices = botNotices(sdk);
  const { mark, inFlight, count, checkControls, missing, setMissing } = useControlReceipts(
    controlStore, operation, refresh, reconnected, notices,
  );

  const control = useCallback(async (request: BotControl) => {
    const read = request.action === 'read' || request.action === 'read_activity';
    const id = read ? undefined : request.operation_id ?? crypto.randomUUID();
    if (id) {
      setError('');
      inFlight.current.add(id);
      if (!await controlStore.remember({ kind: 'control', id })) {
        inFlight.current.delete(id);
        setError(lookupBotMessage(resolveLocale(sdk), 'bot.error.localSaveFailed'));
        return false;
      }
    }
    try {
      await post('/control', { ...request, operation_id: id });
      if (id) await controlStore.forget(id);
      return true;
    } catch (e) {
      if (id && ![400, 401, 403, 409].includes(statusOf(e))) {
        try {
          const receipt = await operation(id);
          if (acknowledgedControl(receipt)) {
            await controlStore.forget(id);
            void refresh();
            return true;
          }
          if (receipt.status !== 'not_found') { mark(id, true); return false; }
          await controlStore.forget(id);
          setMissing(true);
          return false;
        } catch {
          mark(id, true);
          return false;
        }
      }
      if (id) {
        await controlStore.forget(id);
        if (statusOf(e) === 409) void refresh(true);
        setError(errorText(e, resolveLocale(sdk)));
      } else if (request.action === 'read_activity') {
        if (statusOf(e) === 409) void refresh(true);
        setError(errorText(e, resolveLocale(sdk)));
      }
      return false;
    } finally {
      if (id) inFlight.current.delete(id);
    }
  }, [post, operation, refresh, controlStore, inFlight, mark, setMissing, sdk]);

  const page = useCallback((query: string, before?: number, signal?: AbortSignal) => {
    const path = query + (before == null ? '' : '&before=' + before);
    return http.current.fetch<BotEnvelope[]>(path, { signal, cache: 'no-store' });
  }, []);
  const getLocale = useCallback(() => resolveLocale(sdk), [sdk]);
  const memoriesByScope = useCallback((scope: BotMemoryScope, scopeId: string, signal?: AbortSignal) => {
    const resolvedId = scope === 'team' ? (scopeId || 'team') : scopeId;
    const path = '/memories?scope=' + encodeURIComponent(scope) + '&scope_id=' + encodeURIComponent(resolvedId);
    return http.current.fetch<BotMemory[]>(path, { signal, cache: 'no-store' });
  }, []);
  const memoryJournal = useCallback((scope: BotMemoryScope, scopeId: string, before?: number, signal?: AbortSignal) => {
    const resolvedId = scope === 'team' ? (scopeId || 'team') : scopeId;
    const cursor = before != null && before > 0 ? '&before=' + before : '';
    const path = '/memories/journal?scope=' + encodeURIComponent(scope) + '&scope_id=' + encodeURIComponent(resolvedId) + cursor;
    return http.current.fetch<BotMemoryJournalEntry[]>(path, { signal, cache: 'no-store' });
  }, []);
  const undoMemory = useCallback(async (command: BotMemoryUndoCommand) => {
    const undone = await post<BotMemoryJournalEntry>('/memories/undo', command);
    if (mounted.current) setMemoryUpdatedAt(Date.now());
    return undone;
  }, [post]);
  const searchMessages = useCallback((
    query: string,
    opts?: { conversationId?: string; before?: number; limit?: number; signal?: AbortSignal },
  ) => {
    const params = ['q=' + encodeURIComponent(query)];
    if (opts?.conversationId) params.push('conversation_id=' + encodeURIComponent(opts.conversationId));
    if (opts?.before != null && opts.before > 0) params.push('before=' + opts.before);
    if (opts?.limit != null && opts.limit > 0) params.push('limit=' + opts.limit);
    return http.current.fetch<BotSearchResult[]>('/search?' + params.join('&'), {
      signal: opts?.signal, cache: 'no-store',
    });
  }, []);
  const listSideChats = useCallback((botId: string, signal?: AbortSignal) =>
    http.current.fetch<BotSideChat[]>('/side?bot_id=' + encodeURIComponent(botId), { signal, cache: 'no-store' }), []);
  const askSideChat = useCallback((request: BotSideAskRequest) =>
    post<BotSideChat>('/side', request), [post]);
  const deleteSideChat = useCallback(async (chatId: string, botId: string) => {
    if (!mounted.current) throw new DOMException('Workspace closed', 'AbortError');
    const result = await http.current.fetch<{ ok: boolean }>(
      '/side/' + encodeURIComponent(chatId) + '?bot_id=' + encodeURIComponent(botId),
      { method: 'DELETE' },
    );
    if (mounted.current && !streamController.current) void refresh(false);
    return result;
  }, [refresh]);
  const newPart = useCallback((conversationId: string, target?: string) => {
    const trimmed = target?.trim();
    const payload: BotControl = {
      action: 'new_part',
      task_id: conversationId,
      ...(trimmed ? { text: trimmed } : {}),
    };
    return post<{ ok: boolean; receipt?: BotReceipt }>('/control', payload);
  }, [post]);
  const usageReport = useCallback((range: BotUsageRange = '7d', signal?: AbortSignal) =>
    http.current.fetch<BotUsageReport>('/usage?range=' + encodeURIComponent(range), { signal, cache: 'no-store' }), []);
  const batchModels = useCallback((request: BotBatchModelRequest) =>
    post<BotBatchModelResult>('/bots/batch-model', request), [post]);
  const routines = useCallback((signal?: AbortSignal) =>
    http.current.fetch<BotRoutine[]>('/routines', { signal, cache: 'no-store' }), []);
  const saveRoutine = useCallback((routine: BotRoutine) =>
    post<BotRoutine>('/routines/save', routine), [post]);
  const controlRoutine = useCallback((command: BotRoutineControl) =>
    post<BotRoutine>('/routines/control', command), [post]);
  const runs = useCallback((routineId: string, before?: number, signal?: AbortSignal) => {
    const cursor = before != null ? '&before=' + before : '';
    return http.current.fetch<BotRun[]>('/runs?routine_id=' + encodeURIComponent(routineId) + cursor, {
      signal, cache: 'no-store',
    });
  }, []);

  return {
    notices, checkControls, unchecked:count, missing, setMissing, getLocale, memoryUpdatedAt,
    page, data, syncing:data?.has_more === true, offline, error, setError, refresh, control, operation, reconnected,
    memories: useCallback((bot: string, signal: AbortSignal) =>
      http.current.fetch<BotMemory[]>('/memories?bot_id=' + encodeURIComponent(bot), { signal, cache: 'no-store' }), []),
    memoriesByScope, memoryJournal, undoMemory, searchMessages,
    listSideChats, askSideChat, deleteSideChat, newPart, usageReport, batchModels,
    routines, saveRoutine, controlRoutine, runs,
    controlMemory: async (command: BotMemoryControl) => {
      const receipt = await post<BotMemoryReceipt>('/memories/control', command);
      if (mounted.current) setMemoryUpdatedAt(Date.now());
      return receipt;
    },
    directories: useCallback(async (path: string, mode: 'relative' | 'system' | 'resolve', signal: AbortSignal): Promise<BotFolder> => {
      const options = {signal, cache:'no-store'} as const;
      const query = 'path=' + encodeURIComponent(path);
      if (mode === 'relative') {
        const directories = await http.current.fetch<string[]>('/directories?' + query, options);
        const parent = path === '.' ? null : path.slice(0, Math.max(0, path.lastIndexOf('/'), path.lastIndexOf('\\'))) || '.';
        return {path, parent, directories};
      }
      const flags = mode === 'resolve' ? 'system=1&resolve=1&' : 'system=1&';
      return http.current.fetch<BotFolder>('/directories?' + flags + query, options);
    }, []),
    capabilities: useCallback(() => http.current.fetch<BotCapabilities>('/capabilities'), []),
    suggest: (request: BotDefinition) => http.current.fetch<BotDefinition>('/suggest', {
      method: 'POST', body: JSON.stringify(request),
    }),
    bootstrap: () => post<BotDefinition>(
      '/bootstrap',
      {},
      (prev, chief) => ({
        ...prev,
        bots: prev.bots.some(item => item.id === chief.id)
          ? prev.bots.map(item => (item.id === chief.id && chief.version >= item.version ? chief : item))
          : [...prev.bots, chief],
      }),
    ),
    saveSections: (command: BotSectionCommand) => post<BotSection[]>(
      '/sections',
      command,
      (prev, sections) => {
        const validIds = new Set(sections.map(s => s.id));
        return {
          ...prev,
          sections,
          bots: prev.bots.map(item => (item.section_id && !validIds.has(item.section_id) ? { ...item, section_id: undefined } : item)),
          rooms: prev.rooms.map(item => (item.section_id && !validIds.has(item.section_id) ? { ...item, section_id: undefined } : item)),
        };
      },
    ),
    releasePrivacy: (botId: string) => post<BotPrivateArchive[]>(
      '/privacy/release',
      { bot_id: botId },
      (prev, private_archives) => ({ ...prev, private_archives }),
    ),
    // Keep the wire fields for older definitions without reapplying their caps.
    saveBot: (bot: BotDefinition, confirmAuto = false) => post<BotDefinition>(
      confirmAuto ? '/bots?confirm_auto=true' : '/bots',
      { ...bot, token_budget:0, timeout_seconds:0 },
      (prev, saved) => ({
        ...prev,
        bots: prev.bots.some(item => item.id === saved.id)
          ? prev.bots.map(item => (item.id === saved.id && saved.version >= item.version ? saved : item))
          : [...prev.bots, saved],
      }),
    ),
    saveRoom: (room: BotRoom, confirmAuto = false) => post<BotRoom>(
      confirmAuto ? '/rooms?confirm_auto=true' : '/rooms',
      room,
      (prev, saved) => ({
        ...prev,
        rooms: prev.rooms.some(item => item.id === saved.id)
          ? prev.rooms.map(item => (item.id === saved.id && saved.version >= item.version ? saved : item))
          : [...prev.rooms, saved],
      }),
    ),
    stopRoom: (roomId: string, memberId?: string) => {
      const payload: BotRoomStopCommand = memberId ? { room_id: roomId, member_id: memberId } : { room_id: roomId };
      return post<{ ok: boolean; stopped: number }>('/rooms/stop', payload);
    },
    mutateRoomTodos: (command: BotGroupTodoCommand) => post<BotGroupTodo[]>(
      '/rooms/todos',
      command,
      (prev, todos) => {
        const targetId = command.room_id.replace(/^room:/, '');
        return {
          ...prev,
          rooms: prev.rooms.map(r => (r.id === targetId ? { ...r, todos } : r)),
        };
      },
    ),
    mutateRoomBoardTask: (command: BotBoardTaskCommand) => post<BotBoardTask[]>(
      '/rooms/tasks',
      command,
      (prev, board_tasks) => {
        const targetId = command.room_id.replace(/^room:/, '');
        return {
          ...prev,
          rooms: prev.rooms.map(r => (r.id === targetId ? { ...r, board_tasks } : r)),
        };
      },
    ),
    mutateRoomGoal: (command: BotGroupGoalCommand) => post<BotGroupGoal | null>(
      '/rooms/goal',
      command,
      (prev, goal) => {
        const targetId = command.room_id.replace(/^room:/, '');
        return {
          ...prev,
          rooms: prev.rooms.map(r => (r.id === targetId ? { ...r, goal: goal ?? undefined } : r)),
        };
      },
    ),
    acpFiles: useCallback((bot: string, signal: AbortSignal) => http.current.fetch<string[]>(
      '/acp/files?bot_id=' + encodeURIComponent(bot), {signal,cache:'no-store'}), []),
    previewAcp: (request: BotAcpPaths) => http.current.fetch<BotAcpSelection>('/acp/preview', {
      method:'POST', body:JSON.stringify(request), signal:AbortSignal.timeout(20000),
    }),
    // A host that predates file selection must reject this path, never ignore the restriction.
    send: (message: BotMessage) => post<BotReceipt>(message.acp_selection ? '/acp/messages' : '/messages', message),
  };
}

export type BotClient = ReturnType<typeof useBotClient>;
