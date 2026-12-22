import { useCallback, useEffect, useMemo, useRef, useState, type JSX } from 'react';
import { BookOpen, CircleAlert, History, Pencil, Plus, RotateCcw, Trash2 } from 'lucide-react';

import { errorText, type BotClient } from './client';
import { useBotI18n } from './i18n';
import { Dialog, EmptyState, Segmented, type SegmentedOption } from './ui/Controls';
import { isImeComposing } from './ui/motion';
import './MemorySide.css';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotMemory } from '@agistack/bot-contracts/generated/BotMemory';
import type { BotMemoryJournalEntry } from '@agistack/bot-contracts/generated/BotMemoryJournalEntry';
import type { BotMemoryScope } from '@agistack/bot-contracts/generated/BotMemoryScope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';

export const MEMORY_BUDGETS: Readonly<Record<BotMemoryScope, { soft: number; hard: number; maxEntries: number }>> = {
  bot: { soft: 8000, hard: 16000, maxEntries: 128 },
  group: { soft: 12000, hard: 12000, maxEntries: 128 },
  team: { soft: 4000, hard: 4000, maxEntries: 128 },
};

const UNDO_CONFIRM_WINDOW_MS = 4000;
const JOURNAL_PAGE_SIZE = 50;

type ModalTab = BotMemoryScope | 'history';

export interface MemoryModalProps {
  bot?: BotDefinition;
  room?: BotRoom;
  client: Pick<
    BotClient,
    'memoriesByScope' | 'controlMemory' | 'memoryJournal' | 'undoMemory' | 'getLocale'
  >;
  onClose: () => void;
  open?: boolean;
}

export function MemoryModal({
  bot,
  room,
  client,
  onClose,
  open = true,
}: MemoryModalProps): JSX.Element | null {
  const { bt, locale } = useBotI18n();
  const isGroup = Boolean(room);
  const defaultScope: BotMemoryScope = isGroup ? 'group' : 'bot';

  const [tab, setTab] = useState<ModalTab>(defaultScope);
  const [lastScope, setLastScope] = useState<BotMemoryScope>(defaultScope);
  const [journalScope, setJournalScope] = useState<BotMemoryScope>(defaultScope);

  const [entries, setEntries] = useState<BotMemory[] | null>(null);
  const [entriesRev, setEntriesRev] = useState(0);
  const [journal, setJournal] = useState<BotMemoryJournalEntry[] | null>(null);
  const [journalRev, setJournalRev] = useState(0);
  const [journalHasMore, setJournalHasMore] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);

  const [newText, setNewText] = useState('');
  const [newTopic, setNewTopic] = useState('');
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editText, setEditText] = useState('');
  const [editTopic, setEditTopic] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const [armedUndoId, setArmedUndoId] = useState<string | null>(null);
  const undoTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const olderJournalAbortRef = useRef<AbortController | null>(null);
  const loadedEntriesScopeRef = useRef<string | null>(null);
  const loadedJournalScopeRef = useRef<string | null>(null);
  const mountedRef = useRef(true);

  const clearUndoTimer = useCallback(() => {
    if (undoTimerRef.current !== null) {
      clearTimeout(undoTimerRef.current);
      undoTimerRef.current = null;
    }
  }, []);

  const abortOlderJournal = useCallback(() => {
    olderJournalAbortRef.current?.abort();
    olderJournalAbortRef.current = null;
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearUndoTimer();
      abortOlderJournal();
    };
  }, [clearUndoTimer, abortOlderJournal]);

  useEffect(() => {
    const nextDefault: BotMemoryScope = isGroup ? 'group' : 'bot';
    abortOlderJournal();
    loadedEntriesScopeRef.current = null;
    loadedJournalScopeRef.current = null;
    setTab(nextDefault);
    setLastScope(nextDefault);
    setJournalScope(nextDefault);
    setEntries(null);
    setJournal(null);
    setJournalHasMore(false);
    setLoadingOlder(false);
    setEditingId(null);
    setError('');
    setArmedUndoId(null);
    clearUndoTimer();
  }, [bot?.id, room?.id, isGroup, clearUndoTimer, abortOlderJournal]);

  useEffect(() => {
    if (!open) {
      abortOlderJournal();
      setLoadingOlder(false);
      setArmedUndoId(null);
      clearUndoTimer();
    }
  }, [open, clearUndoTimer, abortOlderJournal]);

  const scopeIdFor = useCallback(
    (scope: BotMemoryScope): string => {
      if (scope === 'team') return 'team';
      if (scope === 'group') return room?.id ?? '';
      return bot?.id ?? '';
    },
    [bot?.id, room?.id],
  );

  const activeScope: BotMemoryScope = tab === 'history' ? journalScope : tab;
  const { memoriesByScope, memoryJournal, getLocale } = client;

  // Lazy load entries only when modal is open on a memory scope tab.
  useEffect(() => {
    if (!open || tab === 'history') return;
    const scopeId = scopeIdFor(tab);
    if (!scopeId) return;
    const scopeKey = `${tab}:${scopeId}`;
    const switchingScope = loadedEntriesScopeRef.current !== scopeKey;
    loadedEntriesScopeRef.current = scopeKey;
    const controller = new AbortController();
    if (switchingScope) setEntries(null);
    memoriesByScope(tab, scopeId, controller.signal)
      .then((rows) => {
        if (!controller.signal.aborted && mountedRef.current) {
          setEntries(rows);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && mountedRef.current) {
          setEntries((prev) => prev ?? []);
          setError(errorText(err, getLocale()));
        }
      });
    return () => controller.abort();
  }, [open, tab, entriesRev, scopeIdFor, memoriesByScope, getLocale]);

  // Lazy load change history only when modal is open on the Change history tab.
  useEffect(() => {
    if (!open || tab !== 'history') return;
    const scopeId = scopeIdFor(journalScope);
    if (!scopeId) return;
    const scopeKey = `${journalScope}:${scopeId}`;
    const switchingScope = loadedJournalScopeRef.current !== scopeKey;
    loadedJournalScopeRef.current = scopeKey;
    abortOlderJournal();
    setLoadingOlder(false);
    const controller = new AbortController();
    if (switchingScope) {
      setJournal(null);
      setJournalHasMore(false);
    }
    setArmedUndoId(null);
    clearUndoTimer();
    memoryJournal(journalScope, scopeId, undefined, controller.signal)
      .then((rows) => {
        if (!controller.signal.aborted && mountedRef.current) {
          setJournal(rows);
          setJournalHasMore(rows.length >= JOURNAL_PAGE_SIZE);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && mountedRef.current) {
          setJournal((prev) => prev ?? []);
          setError(errorText(err, getLocale()));
        }
      });
    return () => {
      controller.abort();
      abortOlderJournal();
    };
  }, [open, tab, journalScope, journalRev, scopeIdFor, memoryJournal, getLocale, clearUndoTimer, abortOlderJournal]);

  const tabOptions = useMemo<ReadonlyArray<SegmentedOption<ModalTab>>>(() => {
    if (isGroup) {
      return [
        { value: 'group', label: bt('bot.memoryModal.tabGroup') },
        { value: 'history', label: bt('bot.memoryModal.tabHistory') },
      ];
    }
    return [
      { value: 'bot', label: bt('bot.memoryModal.tabBot') },
      { value: 'team', label: bt('bot.memoryModal.tabTeam') },
      { value: 'history', label: bt('bot.memoryModal.tabHistory') },
    ];
  }, [isGroup, bt]);

  const budget = MEMORY_BUDGETS[activeScope];
  const { usedChars, entryCount } = useMemo(() => {
    const list = entries ?? [];
    let chars = list.reduce((sum, item) => sum + [...item.text].length, 0);
    if (activeScope === 'bot' && bot?.memory && !list.some((item) => item.id === 'definition')) {
      chars += [...bot.memory].length;
    }
    const count = list.filter((item) => item.id !== 'definition').length;
    return { usedChars: chars, entryCount: count };
  }, [entries, activeScope, bot?.memory]);

  const fillPct = Math.min(100, Math.round((usedChars / budget.hard) * 100));
  const budgetLevel =
    usedChars >= Math.floor(budget.hard * 0.95)
      ? 'danger'
      : usedChars > budget.soft
        ? 'warn'
        : undefined;

  function handleTabChange(next: ModalTab) {
    abortOlderJournal();
    setLoadingOlder(false);
    setError('');
    setEditingId(null);
    setArmedUndoId(null);
    clearUndoTimer();
    if (next === 'history') {
      setJournalScope(isGroup ? 'group' : lastScope);
    } else {
      setLastScope(next);
    }
    setTab(next);
  }

  function handleJournalScopeChange(next: 'bot' | 'team') {
    abortOlderJournal();
    setLoadingOlder(false);
    setError('');
    setJournalScope(next);
    setArmedUndoId(null);
    clearUndoTimer();
  }

  async function handleAdd() {
    const trimmedText = newText.trim();
    if (!trimmedText || busy || tab === 'history') return;
    const trimmedTopic = newTopic.trim();
    setBusy(true);
    setError('');
    try {
      await client.controlMemory({
        bot_id: bot?.id ?? '',
        id: '',
        version: 0,
        action: 'add',
        text: trimmedText,
        scope: tab,
        scope_id: scopeIdFor(tab),
        ...(trimmedTopic ? { topic: trimmedTopic } : {}),
      });
      if (!mountedRef.current) return;
      setNewText('');
      setNewTopic('');
      setEntriesRev((n) => n + 1);
      setJournalRev((n) => n + 1);
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function handleSaveEdit(row: BotMemory) {
    const trimmedText = editText.trim();
    if (!trimmedText || busy || tab === 'history') return;
    const trimmedTopic = editTopic.trim();
    const topicChanged = trimmedTopic !== (row.topic ?? '');
    if (trimmedText === row.text && !topicChanged) return;
    setBusy(true);
    setError('');
    try {
      await client.controlMemory({
        bot_id: bot?.id ?? '',
        id: row.id,
        version: row.version,
        action: 'edit',
        text: trimmedText,
        scope: tab,
        scope_id: scopeIdFor(tab),
        ...(topicChanged ? { topic: trimmedTopic } : {}),
      });
      if (!mountedRef.current) return;
      setEditingId(null);
      setEntriesRev((n) => n + 1);
      setJournalRev((n) => n + 1);
    } catch (err) {
      if (mountedRef.current) {
        setError(errorText(err, client.getLocale()));
        setEntriesRev((n) => n + 1);
      }
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function handleRowAction(row: BotMemory, action: 'confirm' | 'delete') {
    if (busy || tab === 'history') return;
    setBusy(true);
    setError('');
    try {
      await client.controlMemory({
        bot_id: bot?.id ?? '',
        id: row.id,
        version: row.version,
        action,
        scope: tab,
        scope_id: scopeIdFor(tab),
      });
      if (!mountedRef.current) return;
      if (editingId === row.id) setEditingId(null);
      setEntriesRev((n) => n + 1);
      setJournalRev((n) => n + 1);
    } catch (err) {
      if (mountedRef.current) {
        setError(errorText(err, client.getLocale()));
        setEntriesRev((n) => n + 1);
      }
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function handleUndoClick(entry: BotMemoryJournalEntry) {
    if (busy || entry.undone) return;
    if (armedUndoId !== entry.id) {
      clearUndoTimer();
      setArmedUndoId(entry.id);
      undoTimerRef.current = setTimeout(() => {
        undoTimerRef.current = null;
        if (mountedRef.current) setArmedUndoId(null);
      }, UNDO_CONFIRM_WINDOW_MS);
      return;
    }

    clearUndoTimer();
    setArmedUndoId(null);
    setBusy(true);
    setError('');
    try {
      await client.undoMemory({
        entry_id: entry.id,
        scope: entry.scope,
        scope_id: entry.scope_id,
      });
      if (!mountedRef.current) return;
      setJournalRev((n) => n + 1);
      setEntriesRev((n) => n + 1);
    } catch (err) {
      if (mountedRef.current) {
        setError(errorText(err, client.getLocale()));
        setJournalRev((n) => n + 1);
      }
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function handleLoadOlderJournal() {
    if (!journal?.length || loadingOlder) return;
    abortOlderJournal();
    const controller = new AbortController();
    olderJournalAbortRef.current = controller;
    const requestedScope = journalScope;
    const requestedScopeId = scopeIdFor(journalScope);
    const before = journal[journal.length - 1].seq;
    setLoadingOlder(true);
    setError('');
    try {
      const older = await memoryJournal(requestedScope, requestedScopeId, before, controller.signal);
      if (controller.signal.aborted || !mountedRef.current || olderJournalAbortRef.current !== controller) {
        return;
      }
      setJournal((prev) => {
        const existing = new Set((prev ?? []).map((item) => item.id));
        return [...(prev ?? []), ...older.filter((item) => !existing.has(item.id))];
      });
      setJournalHasMore(older.length >= JOURNAL_PAGE_SIZE);
    } catch (err) {
      if (!controller.signal.aborted && mountedRef.current && olderJournalAbortRef.current === controller) {
        setError(errorText(err, getLocale()));
      }
    } finally {
      if (mountedRef.current && olderJournalAbortRef.current === controller) {
        olderJournalAbortRef.current = null;
        setLoadingOlder(false);
      }
    }
  }

  const subjectName = room?.name ?? bot?.name;
  const dialogTitle = subjectName
    ? bt('bot.memoryModal.titleFor', { name: subjectName })
    : bt('bot.memoryModal.title');

  const scopeHint =
    tab === 'team'
      ? bt('bot.memoryModal.scopeHintTeam')
      : tab === 'group'
        ? bt('bot.memoryModal.scopeHintGroup')
        : bt('bot.memoryModal.scopeHintBot');

  const budgetText =
    activeScope === 'bot'
      ? bt('bot.memoryModal.budgetBot', {
          used: usedChars.toLocaleString(locale),
          soft: budget.soft.toLocaleString(locale),
          hard: budget.hard.toLocaleString(locale),
        })
      : bt('bot.memoryModal.budgetScope', {
          used: usedChars.toLocaleString(locale),
          hard: budget.hard.toLocaleString(locale),
        });

  if (!open) return null;

  return (
    <Dialog open={open} onClose={onClose} title={dialogTitle} size="lg">
      <div className="bt-mem-shell">
        <div className="bt-mem-top">
          <Segmented<ModalTab>
            value={tab}
            options={tabOptions}
            onChange={handleTabChange}
            label={bt('bot.memoryModal.tabsLabel')}
          />
          {tab !== 'history' && <span className="bt-mem-hint">{scopeHint}</span>}
        </div>

        {error && (
          <div className="bt-mem-alert" role="alert">
            <CircleAlert size={15} aria-hidden="true" />
            <span>{error}</span>
          </div>
        )}

        {tab !== 'history' ? (
          <>
            <section className="bt-mem-budget">
              <div className="bt-mem-budget-meta">
                <span>{budgetText}</span>
                <span>
                  {bt('bot.memoryModal.entryCount', { count: entryCount, max: budget.maxEntries })}
                </span>
              </div>
              <div
                className="bt-mem-budget-track"
                role="progressbar"
                aria-label={bt('bot.memoryModal.budgetAria')}
                aria-valuemin={0}
                aria-valuemax={budget.hard}
                aria-valuenow={usedChars}
              >
                <div
                  className="bt-mem-budget-fill"
                  data-level={budgetLevel}
                  style={{ width: `${fillPct}%` }}
                />
              </div>
            </section>

            <form
              className="bt-mem-add"
              onSubmit={(e) => {
                e.preventDefault();
                void handleAdd();
              }}
            >
              <textarea
                className="text-area"
                rows={2}
                aria-label={bt('bot.memoryModal.textAria')}
                placeholder={bt('bot.memoryModal.addPlaceholder')}
                value={newText}
                disabled={busy}
                onChange={(e) => setNewText(e.target.value)}
                onKeyDown={(e) => {
                  if (isImeComposing(e)) return;
                  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                    e.preventDefault();
                    void handleAdd();
                  }
                }}
              />
              <div className="bt-mem-add-row">
                <input
                  type="text"
                  className="text-input"
                  maxLength={64}
                  aria-label={bt('bot.memoryModal.topicAria')}
                  placeholder={bt('bot.memoryModal.topicPlaceholder')}
                  value={newTopic}
                  disabled={busy}
                  onChange={(e) => setNewTopic(e.target.value)}
                />
                <button
                  type="submit"
                  className="btn primary sm"
                  disabled={busy || !newText.trim()}
                >
                  <Plus size={14} aria-hidden="true" />
                  <span>{bt('bot.memoryModal.addButton')}</span>
                </button>
              </div>
            </form>

            {entries === null ? (
              <small role="status">{bt('bot.memoryModal.loading')}</small>
            ) : entries.length === 0 ? (
              <EmptyState
                icon={<BookOpen size={22} aria-hidden="true" />}
                title={bt('bot.memoryModal.emptyTitle')}
                description={bt('bot.memoryModal.emptyDesc')}
              />
            ) : (
              <div className="bt-mem-list">
                {entries.map((row) => {
                  const isManual = row.id === 'definition';
                  const isPending = row.state === 'pending';
                  const isEditing = editingId === row.id;
                  return (
                    <article key={`${row.id}:${row.version}`} className="bt-mem-item">
                      <div className="bt-mem-item-head">
                        <div className="bt-mem-item-meta">
                          {row.topic && <span className="bt-mem-topic">{row.topic}</span>}
                          {isManual && <span className="pill">{bt('bot.memoryModal.settingsNote')}</span>}
                          {isPending && <span className="pill">{bt('bot.memoryModal.pendingBadge')}</span>}
                          <span>v{row.version}</span>
                          <span>{new Date(row.updated_at).toLocaleString(locale)}</span>
                        </div>
                        {!isManual && !isEditing && (
                          <div className="bt-mem-actions">
                            {isPending ? (
                              <>
                                <button
                                  type="button"
                                  className="btn primary sm"
                                  disabled={busy}
                                  onClick={() => void handleRowAction(row, 'confirm')}
                                >
                                  {bt('bot.memoryModal.confirm')}
                                </button>
                                <button
                                  type="button"
                                  className="btn ghost sm"
                                  disabled={busy}
                                  onClick={() => void handleRowAction(row, 'delete')}
                                >
                                  {bt('bot.common.dismiss')}
                                </button>
                              </>
                            ) : (
                              <>
                                <button
                                  type="button"
                                  className="btn ghost sm"
                                  disabled={busy}
                                  onClick={() => {
                                    setEditingId(row.id);
                                    setEditText(row.text);
                                    setEditTopic(row.topic ?? '');
                                  }}
                                >
                                  <Pencil size={12} aria-hidden="true" />
                                  <span>{bt('bot.common.edit')}</span>
                                </button>
                                <button
                                  type="button"
                                  className="btn ghost sm"
                                  disabled={busy}
                                  onClick={() => void handleRowAction(row, 'delete')}
                                >
                                  <Trash2 size={12} aria-hidden="true" />
                                  <span>{bt('bot.memoryModal.delete')}</span>
                                </button>
                              </>
                            )}
                          </div>
                        )}
                      </div>

                      {isEditing ? (
                        <div
                          className="bt-inline-edit"
                          onKeyDown={(e) => {
                            if (isImeComposing(e)) return;
                            if (e.key === 'Escape') {
                              e.preventDefault();
                              e.stopPropagation();
                              setEditingId(null);
                            } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                              e.preventDefault();
                              void handleSaveEdit(row);
                            }
                          }}
                        >
                          <textarea
                            className="text-area"
                            rows={3}
                            aria-label={bt('bot.memoryModal.editTextAria')}
                            value={editText}
                            autoFocus
                            disabled={busy}
                            onChange={(e) => setEditText(e.target.value)}
                          />
                          <div className="bt-mem-add-row">
                            <input
                              type="text"
                              className="text-input"
                              maxLength={64}
                              aria-label={bt('bot.memoryModal.editTopicAria')}
                              placeholder={bt('bot.memoryModal.topicPlaceholder')}
                              value={editTopic}
                              disabled={busy}
                              onChange={(e) => setEditTopic(e.target.value)}
                            />
                            <button
                              type="button"
                              className="btn ghost sm"
                              disabled={busy}
                              onClick={() => setEditingId(null)}
                            >
                              {bt('bot.common.cancel')}
                            </button>
                            <button
                              type="button"
                              className="btn primary sm"
                              disabled={
                                busy ||
                                !editText.trim() ||
                                (editText.trim() === row.text && editTopic.trim() === (row.topic ?? ''))
                              }
                              onClick={() => void handleSaveEdit(row)}
                            >
                              {bt('bot.common.save')}
                            </button>
                          </div>
                        </div>
                      ) : (
                        <div className="bt-mem-text">{row.text}</div>
                      )}
                    </article>
                  );
                })}
              </div>
            )}
          </>
        ) : (
          <>
            {!isGroup && (
              <div className="bt-mem-journal-bar">
                <Segmented<'bot' | 'team'>
                  value={journalScope === 'team' ? 'team' : 'bot'}
                  options={[
                    { value: 'bot', label: bt('bot.memoryModal.tabBot') },
                    { value: 'team', label: bt('bot.memoryModal.tabTeam') },
                  ]}
                  onChange={handleJournalScopeChange}
                  label={bt('bot.memoryModal.journalScopeLabel')}
                />
              </div>
            )}

            {journal === null ? (
              <small role="status">{bt('bot.memoryModal.historyLoading')}</small>
            ) : journal.length === 0 ? (
              <EmptyState
                icon={<History size={22} aria-hidden="true" />}
                title={bt('bot.memoryModal.historyEmptyTitle')}
                description={bt('bot.memoryModal.historyEmptyDesc')}
              />
            ) : (
              <div className="bt-mem-list">
                {journal.map((entry) => {
                  const opLabel =
                    entry.op === 'add'
                      ? bt('bot.memoryModal.opAdd')
                      : entry.op === 'edit'
                        ? bt('bot.memoryModal.opEdit')
                        : bt('bot.memoryModal.opDelete');
                  const actorLabel =
                    entry.actor === 'user' ? bt('bot.memoryModal.actorUser') : entry.actor;
                  const isArmed = armedUndoId === entry.id;
                  return (
                    <article key={entry.id} className="bt-mem-item">
                      <div className="bt-mem-item-head">
                        <div className="bt-mem-item-meta">
                          <span className="pill bt-mem-op" data-op={entry.op}>
                            {opLabel}
                          </span>
                          <span>{actorLabel}</span>
                          <span>{new Date(entry.created_at).toLocaleString(locale)}</span>
                          {entry.undone && (
                            <span className="pill">{bt('bot.memoryModal.undoneBadge')}</span>
                          )}
                        </div>
                        {!entry.undone && (
                          <button
                            type="button"
                            className={isArmed ? 'btn sm bt-mem-undo-armed' : 'btn ghost sm'}
                            disabled={busy}
                            onClick={() => void handleUndoClick(entry)}
                          >
                            <RotateCcw size={12} aria-hidden="true" />
                            <span>
                              {isArmed ? bt('bot.memoryModal.confirmUndo') : bt('bot.memoryModal.undo')}
                            </span>
                          </button>
                        )}
                      </div>
                      <div className="bt-mem-diff">
                        {entry.before && (
                          <div className="bt-mem-diff-line" data-kind="before">
                            <span className="bt-mem-diff-tag">{bt('bot.memoryModal.beforeLabel')}</span>
                            <span>{entry.before}</span>
                          </div>
                        )}
                        {entry.after && (
                          <div className="bt-mem-diff-line" data-kind="after">
                            <span className="bt-mem-diff-tag">{bt('bot.memoryModal.afterLabel')}</span>
                            <span>{entry.after}</span>
                          </div>
                        )}
                      </div>
                    </article>
                  );
                })}
                {journalHasMore && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={loadingOlder}
                    onClick={() => void handleLoadOlderJournal()}
                  >
                    {loadingOlder ? bt('bot.common.loading') : bt('bot.memoryModal.loadOlder')}
                  </button>
                )}
              </div>
            )}
          </>
        )}
      </div>
    </Dialog>
  );
}
