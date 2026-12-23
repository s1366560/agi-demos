import { useEffect, useMemo, useRef, useState, type JSX } from 'react';
import {
  CheckSquare, ChevronDown, ChevronRight, ClipboardList,
  MessageSquarePlus, Plus, Trash2, X,
} from 'lucide-react';

import { errorText, type BotClient } from './client';
import { useBotI18n, type BotMessageKey } from './i18n';
import { BotAvatar } from './ui/Avatar';
import { isImeComposing } from './ui/motion';

import type { BotBoardTask } from '@agistack/bot-contracts/generated/BotBoardTask';
import type { BotBoardTaskStatus } from '@agistack/bot-contracts/generated/BotBoardTaskStatus';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotGroupTodo } from '@agistack/bot-contracts/generated/BotGroupTodo';

function boardStatusKey(status: BotBoardTaskStatus): BotMessageKey {
  return `bot.board.status.${status}`;
}

export interface GroupTodosSectionProps {
  roomId: string;
  todos: BotGroupTodo[];
  client: BotClient;
}

export function GroupTodosSection({ roomId, todos, client }: GroupTodosSectionProps): JSX.Element {
  const { bt } = useBotI18n();
  const [adding, setAdding] = useState(false);
  const [newText, setNewText] = useState('');
  const [busy, setBusy] = useState(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setAdding(false);
    setNewText('');
  }, [roomId]);

  const ordered = useMemo(() => {
    const open = todos.filter((item) => !item.done);
    const done = todos.filter((item) => item.done);
    return [...open, ...done];
  }, [todos]);

  const completedCount = useMemo(() => todos.filter((item) => item.done).length, [todos]);

  async function runTodoMutation(action: 'add' | 'check' | 'remove' | 'clear', extra?: { todo_id?: string; text?: string; done?: boolean }) {
    if (busy) return;
    setBusy(true);
    try {
      await client.mutateRoomTodos({ room_id: roomId, action, ...extra });
      if (mountedRef.current && action === 'add') {
        setNewText('');
        setAdding(false);
      }
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  function submitAdd() {
    const trimmed = newText.trim();
    if (!trimmed) return;
    void runTodoMutation('add', { text: trimmed });
  }

  return (
    <section className="bt-details-card">
      <div className="bt-details-card-head">
        <span className="bt-details-card-title">
          <CheckSquare size={14} aria-hidden="true" />
          <span>{bt('bot.todos.title')}</span>
        </span>
        <div className="bot-row">
          {completedCount > 0 && (
            <button
              type="button"
              className="btn ghost sm"
              disabled={busy}
              onClick={() => void runTodoMutation('clear')}
            >
              {bt('bot.todos.clearCompleted')}
            </button>
          )}
          {!adding && (
            <button
              type="button"
              className="btn ghost sm"
              disabled={busy}
              onClick={() => setAdding(true)}
            >
              <Plus size={13} aria-hidden="true" />
              <span>{bt('bot.todos.addButton')}</span>
            </button>
          )}
        </div>
      </div>

      {adding && (
        <div className="bt-todo-form">
          <input
            type="text"
            className="text-input"
            autoFocus
            placeholder={bt('bot.todos.addPlaceholder')}
            aria-label={bt('bot.todos.addPlaceholder')}
            value={newText}
            maxLength={200}
            disabled={busy}
            onChange={(e) => setNewText(e.target.value)}
            onKeyDown={(e) => {
              if (isImeComposing(e)) return;
              if (e.key === 'Escape') {
                e.preventDefault();
                e.stopPropagation();
                setNewText('');
                setAdding(false);
              } else if (e.key === 'Enter') {
                e.preventDefault();
                submitAdd();
              }
            }}
          />
          <button
            type="button"
            className="btn primary sm"
            disabled={busy || !newText.trim()}
            onClick={submitAdd}
          >
            {bt('bot.todos.addButton')}
          </button>
          <button
            type="button"
            className="btn ghost icon-only sm"
            aria-label={bt('bot.common.cancel')}
            disabled={busy}
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => { setNewText(''); setAdding(false); }}
          >
            <X size={13} />
          </button>
        </div>
      )}

      {ordered.length === 0 ? (
        <small>{bt('bot.todos.empty')}</small>
      ) : (
        <ul className="bt-todo-list" aria-label={bt('bot.todos.title')}>
          {ordered.map((item) => (
            <li key={item.id} className="bt-todo-item">
              <label className="bt-todo-check">
                <input
                  type="checkbox"
                  checked={item.done}
                  disabled={busy}
                  onChange={() => void runTodoMutation('check', { todo_id: item.id, done: !item.done })}
                />
                <span className={item.done ? 'bt-todo-done bot-text' : 'bot-text'}>{item.text}</span>
              </label>
              <button
                type="button"
                className="btn ghost icon-only sm"
                aria-label={bt('bot.todos.removeItem', { text: item.text })}
                disabled={busy}
                onClick={() => void runTodoMutation('remove', { todo_id: item.id })}
              >
                <Trash2 size={13} aria-hidden="true" />
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

export interface GroupTaskBoardSectionProps {
  roomId: string;
  boardTasks: BotBoardTask[];
  members: BotDefinition[];
  allBots: BotDefinition[];
  client: BotClient;
}

export function GroupTaskBoardSection({
  roomId,
  boardTasks,
  members,
  allBots,
  client,
}: GroupTaskBoardSectionProps): JSX.Element {
  const { bt } = useBotI18n();
  const [notingTaskId, setNotingTaskId] = useState<string | null>(null);
  const [noteDraft, setNoteDraft] = useState('');
  const [historyOpen, setHistoryOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setNotingTaskId(null);
    setNoteDraft('');
    setHistoryOpen(false);
  }, [roomId]);

  const botById = useMemo(() => {
    const map = new Map<string, BotDefinition>();
    for (const item of allBots) map.set(item.id, item);
    for (const item of members) map.set(item.id, item);
    return map;
  }, [allBots, members]);

  const activeTasks = useMemo(
    () => boardTasks.filter((item) => item.status !== 'done' && item.status !== 'cancelled'),
    [boardTasks],
  );
  const historyTasks = useMemo(
    () => boardTasks.filter((item) => item.status === 'done' || item.status === 'cancelled'),
    [boardTasks],
  );

  async function submitNote(taskId: string) {
    const trimmed = noteDraft.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    try {
      await client.mutateRoomBoardTask({
        room_id: roomId,
        action: 'note',
        task_id: taskId,
        note: trimmed,
      });
      if (mountedRef.current) {
        setNotingTaskId(null);
        setNoteDraft('');
      }
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function cancelBoardTask(taskId: string) {
    if (busy) return;
    setBusy(true);
    try {
      await client.mutateRoomBoardTask({
        room_id: roomId,
        action: 'cancel',
        task_id: taskId,
      });
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  return (
    <section className="bt-details-card">
      <div className="bt-details-card-head">
        <span className="bt-details-card-title">
          <ClipboardList size={14} aria-hidden="true" />
          <span>{bt('bot.board.title')}</span>
        </span>
      </div>

      {activeTasks.length === 0 ? (
        <small>{bt('bot.board.empty')}</small>
      ) : (
        <div className="bt-board-list">
          {activeTasks.map((item) => {
            const member = botById.get(item.member_id);
            const memberName = member?.name ?? item.member_id;
            const isNoting = notingTaskId === item.id;
            return (
              <article key={item.id} className="bt-board-card">
                <div className="bt-board-card-head">
                  <span className="bt-board-owner">
                    <BotAvatar bot={member} size={18} showBadge={false} />
                    <span className="bot-cut">@{memberName}</span>
                  </span>
                  <span className="pill">{bt(boardStatusKey(item.status))}</span>
                </div>
                <div className="bt-board-objective">{item.objective}</div>
                {item.progress && <div className="bt-board-progress">{item.progress}</div>}
                {item.user_note && (
                  <div className="bt-board-note">
                    <strong>{bt('bot.board.userNoteLabel')}: </strong>
                    <span>{item.user_note}</span>
                  </div>
                )}

                {isNoting ? (
                  <div className="bt-inline-edit">
                    <div className="bt-inline-edit-row">
                      <input
                        type="text"
                        className="text-input"
                        autoFocus
                        maxLength={500}
                        disabled={busy}
                        value={noteDraft}
                        placeholder={bt('bot.board.notePlaceholder', { name: memberName })}
                        aria-label={bt('bot.board.notePlaceholder', { name: memberName })}
                        onChange={(e) => setNoteDraft(e.target.value)}
                        onKeyDown={(e) => {
                          if (isImeComposing(e)) return;
                          if (e.key === 'Escape') {
                            e.preventDefault();
                            e.stopPropagation();
                            setNotingTaskId(null);
                            setNoteDraft('');
                          } else if (e.key === 'Enter') {
                            e.preventDefault();
                            void submitNote(item.id);
                          }
                        }}
                      />
                      <button
                        type="button"
                        className="btn primary sm"
                        disabled={busy || !noteDraft.trim()}
                        onClick={() => void submitNote(item.id)}
                      >
                        {bt('bot.board.sendNote')}
                      </button>
                      <button
                        type="button"
                        className="btn ghost icon-only sm"
                        aria-label={bt('bot.common.cancel')}
                        disabled={busy}
                        onMouseDown={(e) => e.preventDefault()}
                        onClick={() => { setNotingTaskId(null); setNoteDraft(''); }}
                      >
                        <X size={13} />
                      </button>
                    </div>
                  </div>
                ) : (
                  <div className="bt-board-actions">
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={busy}
                      onClick={() => { setNotingTaskId(item.id); setNoteDraft(''); }}
                    >
                      <MessageSquarePlus size={12} aria-hidden="true" />
                      <span>{bt('bot.board.addNote')}</span>
                    </button>
                    <button
                      type="button"
                      className="btn ghost sm"
                      disabled={busy}
                      onClick={() => void cancelBoardTask(item.id)}
                    >
                      {bt('bot.board.cancelTask')}
                    </button>
                  </div>
                )}
              </article>
            );
          })}
        </div>
      )}

      {historyTasks.length > 0 && (
        <div className="bt-board-history">
          <button
            type="button"
            className="bt-board-history-toggle"
            aria-expanded={historyOpen}
            onClick={() => setHistoryOpen((prev) => !prev)}
          >
            {historyOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
            <span>{bt('bot.board.history', { count: historyTasks.length })}</span>
          </button>
          {historyOpen && (
            <div className="bt-board-history-list">
              {historyTasks.map((item) => {
                const member = botById.get(item.member_id);
                const memberName = member?.name ?? item.member_id;
                return (
                  <article key={item.id} className="bt-board-card">
                    <div className="bt-board-card-head">
                      <span className="bt-board-owner">
                        <BotAvatar bot={member} size={18} showBadge={false} />
                        <span className="bot-cut">@{memberName}</span>
                      </span>
                      <span className="pill">{bt(boardStatusKey(item.status))}</span>
                    </div>
                    <div className="bt-board-objective">{item.objective}</div>
                    {item.result && <div className="bt-board-progress">{item.result}</div>}
                    {item.cancel_reason && <div className="bt-board-progress">{item.cancel_reason}</div>}
                  </article>
                );
              })}
            </div>
          )}
        </div>
      )}
    </section>
  );
}
