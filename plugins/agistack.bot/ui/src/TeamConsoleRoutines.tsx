import { useCallback, useEffect, useMemo, useRef, useState, type JSX } from 'react';
import {
  ArrowLeft, CalendarClock, CalendarPlus, ChevronRight, ExternalLink,
  ListChecks, Pause, PenLine, Play, RotateCw, Trash2,
} from 'lucide-react';

import { errorText, isActive, type BotClient } from './client';
import { FailureNotice } from './FailureNotice';
import { useBotI18n } from './i18n';
import { ScheduleFields, draftRoutine, nextLabel, scheduleKindKeys } from './Routines';
import { StateLabel } from './shared';
import { EmptyState } from './ui/Controls';

import type { BotRoutine } from '@agistack/bot-contracts/generated/BotRoutine';
import type { BotRoutineAction } from '@agistack/bot-contracts/generated/BotRoutineAction';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

interface ConversationOption {
  key: string;
  label: string;
}

function isAbortError(err: unknown): boolean {
  return err instanceof DOMException && err.name === 'AbortError';
}

function conversationDisplayName(conversationId: string, data: BotSnapshot): string {
  if (conversationId.startsWith('bot:')) {
    const id = conversationId.slice(4);
    return data.bots.find((b) => b.id === id)?.name || id;
  }
  if (conversationId.startsWith('room:')) {
    const id = conversationId.slice(5);
    return data.rooms.find((r) => r.id === id)?.name || id;
  }
  return conversationId;
}

function isConversationActive(conversationId: string, data: BotSnapshot): boolean {
  if (conversationId.startsWith('bot:')) {
    const id = conversationId.slice(4);
    return data.bots.some((b) => b.id === id && !b.archived && !b.disabled);
  }
  if (conversationId.startsWith('room:')) {
    const id = conversationId.slice(5);
    return data.rooms.some((r) => r.id === id && !r.archived);
  }
  return false;
}

function RoutineRunHistory({
  item,
  sdk,
  client,
  liveTasks,
}: {
  item: BotRoutine;
  sdk: PluginUiSdk;
  client: BotClient;
  liveTasks: BotTask[];
}): JSX.Element {
  const { bt, locale } = useBotI18n();
  const [opened, setOpened] = useState(false);
  const [entries, setEntries] = useState<BotRun[]>([]);
  const [before, setBefore] = useState<number>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [selectedId, setSelectedId] = useState('');

  const sdkRef = useRef(sdk);
  sdkRef.current = sdk;
  const clientRef = useRef(client);
  clientRef.current = client;
  const abortRef = useRef<AbortController | null>(null);
  const mountedRef = useRef(true);

  const loadPage = useCallback(async (cursor?: number) => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    setBusy(true);
    setError('');
    try {
      const page =
        typeof clientRef.current.runs === 'function'
          ? await clientRef.current.runs(item.id, cursor, controller.signal)
          : await sdkRef.current.routes.fetch<BotRun[]>(
              '/runs?routine_id=' + encodeURIComponent(item.id) + (cursor != null ? '&before=' + cursor : ''),
              { signal: controller.signal, cache: 'no-store' },
            );
      if (controller.signal.aborted || !mountedRef.current) return;
      setEntries((prev) => (cursor == null ? page : [...prev, ...page]));
      setBefore(page.length === 20 ? page.at(-1)?.seq : undefined);
    } catch (err) {
      if (controller.signal.aborted || !mountedRef.current || isAbortError(err)) return;
      setError(errorText(err, clientRef.current.getLocale()));
    } finally {
      if (!controller.signal.aborted && mountedRef.current) setBusy(false);
    }
  }, [item.id]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      abortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    if (!opened) return;
    void loadPage();
    return () => abortRef.current?.abort();
  }, [opened, loadPage]);

  const runs = useMemo(() => {
    const map = new Map<string, BotTask>();
    for (const entry of entries) {
      const task = entry.task;
      if (task.routine_id === item.id && task.conversation_id === item.conversation_id && !map.has(task.task_id)) {
        map.set(task.task_id, task);
      }
    }
    for (const task of liveTasks) {
      map.set(task.task_id, task);
    }
    return [...map.values()].sort((a, b) => b.created_at - a.created_at);
  }, [entries, liveTasks, item.id, item.conversation_id]);

  const hasMore = before != null || Boolean(error);

  return (
    <details
      className="bt-console-history"
      onToggle={(event) => {
        if (event.currentTarget.open) setOpened(true);
      }}
    >
      <summary>{bt('bot.routines.runHistory')}</summary>
      <div className="bt-console-history-body">
        {runs.map((task) => {
          const expanded = selectedId === task.task_id;
          return (
            <div key={task.task_id}>
              <button
                type="button"
                className="bot-entry bot-row"
                aria-expanded={expanded}
                onClick={() => setSelectedId(expanded ? '' : task.task_id)}
              >
                <time>{new Date(task.created_at).toLocaleString(locale)}</time>
                <StateLabel state={task.state} />
                <ChevronRight size={14} />
              </button>
              {expanded && (
                <div className="bot-stack bot-run-detail">
                  <strong className="bot-text">{task.objective}</strong>
                  {task.state === 'failed' ? (
                    <FailureNotice compact failure={task.failure} />
                  ) : (
                    task.result && <p className="bot-text">{task.result}</p>
                  )}
                  <small>{bt('bot.routines.archivedRun')} · {task.tokens} tokens</small>
                </div>
              )}
            </div>
          );
        })}
        {busy && <p className="bt-console-sub">{bt('bot.routines.loadingRuns')}</p>}
        {error && <p role="alert" className="bt-batch-err">{error}</p>}
        {hasMore && (
          <button
            type="button"
            className="btn sm ghost"
            disabled={busy}
            onClick={() => void loadPage(before)}
          >
            {error ? bt('bot.common.retry') : bt('bot.routines.olderRuns')}
          </button>
        )}
        {!runs.length && !busy && !error && (
          <p className="bt-console-sub">{bt('bot.routines.noRunsYet')}</p>
        )}
      </div>
    </details>
  );
}

function ConsoleRoutineEditor({
  initial,
  conversations,
  busy,
  onSave,
  onCancel,
}: {
  initial: BotRoutine;
  conversations: ReadonlyArray<ConversationOption>;
  busy: boolean;
  onSave: (item: BotRoutine) => void;
  onCancel: () => void;
}): JSX.Element {
  const { bt } = useBotI18n();
  const [value, setValue] = useState<BotRoutine>(initial);
  const valid =
    Boolean(value.conversation_id)
    && Boolean(value.name.trim())
    && (value.report || Boolean(value.objective.trim()))
    && (value.schedule.kind !== 'weekly' || value.schedule.weekdays.length > 0);

  return (
    <form
      className="bot-stack bot-form bt-console-routine-form"
      onSubmit={(e) => {
        e.preventDefault();
        if (valid && !busy) onSave(value);
      }}
    >
      <div className="bot-row">
        <button type="button" className="btn ghost sm" disabled={busy} onClick={onCancel}>
          <ArrowLeft size={15} />
          {bt('bot.common.back')}
        </button>
        <strong>{value.report ? bt('bot.routines.scheduledReport') : bt('bot.routines.routine')}</strong>
      </div>

      <label>
        {bt('bot.console.routineTarget')}
        <select
          className="select-input"
          value={value.conversation_id}
          disabled={Boolean(value.id)}
          onChange={(e) => setValue({ ...value, conversation_id: e.target.value })}
        >
          {conversations.map((opt) => (
            <option key={opt.key} value={opt.key}>{opt.label}</option>
          ))}
        </select>
      </label>

      <label>
        {bt('bot.routines.name')}
        <input
          className="text-input"
          required
          maxLength={64}
          value={value.name}
          placeholder={value.report ? bt('bot.routines.reportPlaceholder') : bt('bot.routines.routinePlaceholder')}
          onChange={(e) => setValue({ ...value, name: e.target.value })}
        />
      </label>

      {value.report && <p className="bt-console-sub">{bt('bot.routines.reportHint')}</p>}

      <label>
        {value.report ? bt('bot.routines.reportFocus') : bt('bot.routines.instructions')}
        <textarea
          className="text-area"
          rows={3}
          required={!value.report}
          maxLength={4096}
          value={value.objective}
          onChange={(e) => setValue({ ...value, objective: e.target.value })}
        />
      </label>

      <ScheduleFields
        value={value.schedule}
        report={value.report}
        change={(schedule) => setValue({ ...value, schedule })}
      />

      <label className="bot-check">
        <input
          type="checkbox"
          checked={value.enabled}
          onChange={(e) => setValue({ ...value, enabled: e.target.checked })}
        />
        {bt('bot.routines.enableOnSave')}
      </label>

      <div className="bot-row bot-routine-actions">
        <button type="button" className="btn ghost sm" disabled={busy} onClick={onCancel}>
          {bt('bot.common.cancel')}
        </button>
        <button type="submit" className="btn primary sm" disabled={!valid || busy}>
          {bt('bot.common.save')}
        </button>
      </div>
    </form>
  );
}

export interface RoutinesPanelProps {
  sdk: PluginUiSdk;
  data: BotSnapshot;
  client: BotClient;
  onOpenRoutines?: (conversationKey: string) => boolean | void;
  onSelectConversation: (conversationKey: string) => void;
  onClose: () => void;
}

export function ConsoleRoutinesPanel({
  sdk,
  data,
  client,
  onOpenRoutines,
  onSelectConversation,
  onClose,
}: RoutinesPanelProps): JSX.Element {
  const { bt, locale } = useBotI18n();
  const [items, setItems] = useState<BotRoutine[]>([]);
  const [loading, setLoading] = useState(true);
  const [editing, setEditing] = useState<BotRoutine | null>(null);
  const [confirmRemoveId, setConfirmRemoveId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const sdkRef = useRef(sdk);
  sdkRef.current = sdk;
  const clientRef = useRef(client);
  clientRef.current = client;
  const mountedRef = useRef(true);

  const activeConversations = useMemo<ConversationOption[]>(
    () => [
      ...data.bots.filter((b) => !b.archived && !b.disabled).map((b) => ({ key: 'bot:' + b.id, label: b.name })),
      ...data.rooms.filter((r) => !r.archived).map((r) => ({ key: 'room:' + r.id, label: r.name })),
    ],
    [data.bots, data.rooms],
  );

  useEffect(() => {
    mountedRef.current = true;
    const controller = new AbortController();
    setLoading(true);
    setError('');
    const fetcher =
      typeof clientRef.current.routines === 'function'
        ? clientRef.current.routines(controller.signal)
        : sdkRef.current.routes.fetch<BotRoutine[]>('/routines', { signal: controller.signal, cache: 'no-store' });
    void fetcher
      .then((list) => {
        if (controller.signal.aborted || !mountedRef.current) return;
        setItems(list);
        setLoading(false);
      })
      .catch((err) => {
        if (controller.signal.aborted || !mountedRef.current || isAbortError(err)) return;
        setError(errorText(err, clientRef.current.getLocale()));
        setLoading(false);
      });
    return () => {
      mountedRef.current = false;
      controller.abort();
    };
  }, []);

  async function save(routine: BotRoutine) {
    if (busy) return;
    setBusy(true);
    setError('');
    try {
      const saved =
        typeof clientRef.current.saveRoutine === 'function'
          ? await clientRef.current.saveRoutine(routine)
          : await sdkRef.current.routes.fetch<BotRoutine>('/routines/save', {
              method: 'POST',
              body: JSON.stringify(routine),
            });
      if (!mountedRef.current) return;
      setItems((prev) => [...prev.filter((r) => r.id !== saved.id), saved]);
      setEditing(null);
      void clientRef.current.refresh();
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, clientRef.current.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function act(item: BotRoutine, action: BotRoutineAction) {
    if (busy) return;
    setBusy(true);
    setError('');
    try {
      const payload = { id: item.id, version: item.version, action };
      const updated =
        typeof clientRef.current.controlRoutine === 'function'
          ? await clientRef.current.controlRoutine(payload)
          : await sdkRef.current.routes.fetch<BotRoutine>('/routines/control', {
              method: 'POST',
              body: JSON.stringify(payload),
            });
      if (!mountedRef.current) return;
      setItems((prev) => [
        ...prev.filter((r) => r.id !== item.id && r.id !== updated.id),
        ...(action === 'remove' ? [] : [updated]),
      ]);
      if (action === 'remove') setConfirmRemoveId(null);
      void clientRef.current.refresh();
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, clientRef.current.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  function openInChat(conversationId: string) {
    if (!isConversationActive(conversationId, data)) {
      setError(bt('bot.workspace.restoreArchivedFirst'));
      return;
    }
    if (onOpenRoutines) {
      const opened = onOpenRoutines(conversationId);
      if (opened === false) {
        setError(bt('bot.workspace.restoreArchivedFirst'));
      }
    } else {
      onSelectConversation(conversationId);
      onClose();
    }
  }

  const sorted = useMemo(
    () =>
      [...items].sort(
        (a, b) => (a.next_run_at ?? Infinity) - (b.next_run_at ?? Infinity) || a.name.localeCompare(b.name),
      ),
    [items],
  );

  if (editing) {
    const editorOptions = activeConversations.some((c) => c.key === editing.conversation_id)
      ? activeConversations
      : [
          ...activeConversations,
          { key: editing.conversation_id, label: conversationDisplayName(editing.conversation_id, data) },
        ];
    return (
      <>
        <div className="bt-console-head">
          <h2>{bt('bot.console.routinesHeading')}</h2>
        </div>
        {error && <div className="bot-banner" role="alert">{error}</div>}
        <ConsoleRoutineEditor
          initial={editing}
          conversations={editorOptions}
          busy={busy}
          onSave={(item) => void save(item)}
          onCancel={() => {
            setEditing(null);
            setError('');
          }}
        />
      </>
    );
  }

  const defaultConversation = activeConversations[0]?.key ?? '';

  return (
    <>
      <div className="bt-console-head">
        <h2>{bt('bot.console.routinesHeading')}</h2>
        <div className="bt-console-actions">
          <button
            type="button"
            className="btn primary sm"
            disabled={busy || !defaultConversation}
            onClick={() => {
              setError('');
              setEditing(draftRoutine(defaultConversation, false));
            }}
          >
            <CalendarPlus size={14} />
            {bt('bot.routines.newRoutine')}
          </button>
          <button
            type="button"
            className="btn sm"
            disabled={busy || !defaultConversation}
            onClick={() => {
              setError('');
              setEditing(draftRoutine(defaultConversation, true));
            }}
          >
            <ListChecks size={14} />
            {bt('bot.routines.newReport')}
          </button>
        </div>
      </div>

      {error && <div className="bot-banner" role="alert">{error}</div>}

      {loading ? (
        <p role="status" className="bot-empty">{bt('bot.console.routinesLoading')}</p>
      ) : sorted.length === 0 ? (
        <EmptyState
          icon={<CalendarClock size={24} />}
          title={bt('bot.console.routinesEmpty')}
          description={bt('bot.console.routinesEmptyDesc')}
        />
      ) : (
        <div className="bt-console-list">
          {sorted.map((item) => {
            const convName = conversationDisplayName(item.conversation_id, data);
            const activeConv = isConversationActive(item.conversation_id, data);
            const liveTasks = data.tasks.filter(
              (t) => t.routine_id === item.id && t.conversation_id === item.conversation_id,
            );
            const running = liveTasks.some(isActive);
            return (
              <div key={item.id} className="bt-console-routine-card">
                <div className="bt-console-row-main">
                  {item.report ? <ListChecks size={18} /> : <CalendarClock size={18} />}
                  <div className="bt-console-card-meta">
                    <span className="bt-console-card-title">{item.name}</span>
                    <span className="bt-console-card-desc">
                      {bt('bot.console.routineConversation', { name: convName })}
                      {' · '}
                      {item.enabled && item.next_run_at
                        ? bt('bot.routines.nextRun', { when: nextLabel(item, locale) })
                        : item.exhausted
                          ? bt('bot.routines.ended')
                          : bt('bot.routines.paused')}
                    </span>
                    <div className="bt-console-pills">
                      <span className="bt-console-pill">{bt(scheduleKindKeys[item.schedule.kind])}</span>
                      {!activeConv && (
                        <span className="bt-console-pill">{bt('bot.workspace.archived')}</span>
                      )}
                      {item.last_error && (
                        <span className="bt-console-pill" data-tone="warn">
                          {bt('bot.routines.lastRunIncomplete')}
                        </span>
                      )}
                    </div>
                  </div>
                </div>

                <div className="bt-console-row-controls">
                  <button
                    type="button"
                    className="btn sm"
                    disabled={busy || running || !activeConv}
                    onClick={() => void act(item, 'run')}
                  >
                    <Play size={13} />
                    {running ? bt('bot.routines.inProgress') : bt('bot.routines.runNow')}
                  </button>
                  {!item.exhausted && (
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={busy}
                      onClick={() => void act(item, item.enabled ? 'pause' : 'resume')}
                    >
                      {item.enabled ? <Pause size={13} /> : <RotateCw size={13} />}
                      {item.enabled ? bt('bot.routines.pause') : bt('bot.routines.resume')}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busy}
                    onClick={() => {
                      setError('');
                      setEditing(item);
                    }}
                  >
                    <PenLine size={13} />
                    {bt('bot.common.edit')}
                  </button>
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busy}
                    onClick={() => setConfirmRemoveId(item.id)}
                  >
                    <Trash2 size={13} />
                    {bt('bot.common.remove')}
                  </button>
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={!activeConv}
                    title={!activeConv ? bt('bot.workspace.restoreArchivedFirst') : undefined}
                    onClick={() => openInChat(item.conversation_id)}
                  >
                    <ExternalLink size={13} />
                    {bt('bot.console.openRoutineEditor')}
                  </button>
                </div>

                {confirmRemoveId === item.id && (
                  <div className="bot-row bot-wrap">
                    <span className="bt-console-sub">{bt('bot.routines.removeConfirm')}</span>
                    <button
                      type="button"
                      className="btn sm ghost"
                      disabled={busy}
                      onClick={() => setConfirmRemoveId(null)}
                    >
                      {bt('bot.common.cancel')}
                    </button>
                    <button
                      type="button"
                      className="btn sm"
                      disabled={busy}
                      onClick={() => void act(item, 'remove')}
                    >
                      {bt('bot.common.confirmRemoval')}
                    </button>
                  </div>
                )}

                <RoutineRunHistory item={item} sdk={sdk} client={client} liveTasks={liveTasks} />
              </div>
            );
          })}
        </div>
      )}
    </>
  );
}
