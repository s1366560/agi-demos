import { useCallback, useEffect, useMemo, useRef, useState, type JSX } from 'react';
import { ArrowUp, CircleAlert, Info, MessageSquareDashed, Plus, Trash2 } from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { errorText, type BotClient } from './client';
import { useBotI18n } from './i18n';
import { EmptyState } from './ui/Controls';
import { isImeComposing } from './ui/motion';
import './MemorySide.css';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotSideChat } from '@agistack/bot-contracts/generated/BotSideChat';

export type PendingSideQuestion = string | { question: string; seq: number };

export interface SideChatPaneProps {
  bot: BotDefinition;
  client: Pick<
    BotClient,
    'listSideChats' | 'askSideChat' | 'deleteSideChat' | 'getLocale'
  >;
  pendingQuestion?: PendingSideQuestion | null;
  onConsumedPending?: () => void;
}

function upsertSideChat(list: BotSideChat[], next: BotSideChat): BotSideChat[] {
  const filtered = list.filter((item) => item.id !== next.id);
  return [next, ...filtered].sort(
    (a, b) => b.updated_at - a.updated_at || a.id.localeCompare(b.id),
  );
}

function mergeLoadedChats(current: BotSideChat[], loaded: BotSideChat[]): BotSideChat[] {
  const byId = new Map<string, BotSideChat>();
  for (const item of loaded) byId.set(item.id, item);
  for (const item of current) {
    const existing = byId.get(item.id);
    if (!existing || item.turns.length > existing.turns.length || item.updated_at > existing.updated_at) {
      byId.set(item.id, item);
    }
  }
  return [...byId.values()].sort(
    (a, b) => b.updated_at - a.updated_at || a.id.localeCompare(b.id),
  );
}

export function SideChatPane({
  bot,
  client,
  pendingQuestion,
  onConsumedPending,
}: SideChatPaneProps): JSX.Element {
  const { bt } = useBotI18n();
  const [chats, setChats] = useState<BotSideChat[]>([]);
  const [loading, setLoading] = useState(true);
  const [activeChatId, setActiveChatId] = useState<string | null>(null);
  const [draft, setDraft] = useState('');
  const [asking, setAsking] = useState(false);
  const [pendingPrompt, setPendingPrompt] = useState('');
  const [error, setError] = useState('');

  const inputRef = useRef<HTMLTextAreaElement>(null);
  const mountedRef = useRef(true);
  const creatingNewRef = useRef(false);
  const activeChatRef = useRef<string | null>(null);
  const lastConsumedTokenRef = useRef<string | null>(null);
  const askSeqRef = useRef(0);
  const inFlightPromptsRef = useRef<Map<number, string>>(new Map());
  const botIdRef = useRef(bot.id);
  botIdRef.current = bot.id;
  activeChatRef.current = activeChatId;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const { listSideChats, askSideChat, getLocale } = client;

  // Lazy load side chats only while SideChatPane is mounted inside the active Side Chat tab.
  useEffect(() => {
    const controller = new AbortController();
    creatingNewRef.current = false;
    askSeqRef.current += 1;
    inFlightPromptsRef.current.clear();
    setChats([]);
    setActiveChatId(null);
    setLoading(true);
    setAsking(false);
    setError('');
    setPendingPrompt('');

    listSideChats(bot.id, controller.signal)
      .then((loaded) => {
        if (controller.signal.aborted || !mountedRef.current) return;
        setChats((prev) => mergeLoadedChats(prev, loaded));
        if (!creatingNewRef.current && !activeChatRef.current && loaded.length > 0) {
          setActiveChatId(loaded[0].id);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && mountedRef.current) {
          setError(errorText(err, getLocale()));
        }
      })
      .finally(() => {
        if (!controller.signal.aborted && mountedRef.current) {
          setLoading(false);
        }
      });

    return () => controller.abort();
  }, [bot.id, listSideChats, getLocale]);

  const submitQuestion = useCallback(
    async (rawQuestion: string, targetChatId: string | undefined, clearDraft: boolean) => {
      const trimmed = rawQuestion.trim();
      if (!trimmed) return;
      const targetBotId = bot.id;
      const reqId = ++askSeqRef.current;
      inFlightPromptsRef.current.set(reqId, trimmed);
      setAsking(true);
      setPendingPrompt(trimmed);
      setError('');
      if (clearDraft) setDraft('');
      if (!targetChatId) {
        creatingNewRef.current = true;
        setActiveChatId(null);
      }
      try {
        const updated = await askSideChat({
          bot_id: targetBotId,
          ...(targetChatId ? { chat_id: targetChatId } : {}),
          question: trimmed,
        });
        if (!mountedRef.current || botIdRef.current !== targetBotId) return;
        setChats((prev) => upsertSideChat(prev, updated));
        if (reqId === askSeqRef.current) {
          creatingNewRef.current = false;
          setActiveChatId(updated.id);
        }
      } catch (err) {
        if (!mountedRef.current || botIdRef.current !== targetBotId) return;
        if (reqId === askSeqRef.current) {
          setError(errorText(err, getLocale()));
        }
      } finally {
        if (mountedRef.current && botIdRef.current === targetBotId) {
          inFlightPromptsRef.current.delete(reqId);
          if (inFlightPromptsRef.current.size === 0) {
            setAsking(false);
            setPendingPrompt('');
          } else if (reqId === askSeqRef.current) {
            setPendingPrompt('');
          }
        }
      }
    },
    [bot.id, askSideChat, getLocale],
  );

  // Consume question handed off from `/side <question>` in the main composer.
  useEffect(() => {
    if (!pendingQuestion) {
      lastConsumedTokenRef.current = null;
      return;
    }
    const text =
      typeof pendingQuestion === 'string'
        ? pendingQuestion.trim()
        : pendingQuestion.question.trim();
    const token =
      typeof pendingQuestion === 'string'
        ? `str:${bot.id}:${text}`
        : `seq:${bot.id}:${pendingQuestion.seq}:${text}`;
    if (!text || lastConsumedTokenRef.current === token) return;
    lastConsumedTokenRef.current = token;
    onConsumedPending?.();
    void submitQuestion(text, undefined, false);
  }, [pendingQuestion, bot.id, onConsumedPending, submitQuestion]);

  async function handleDelete(chat: BotSideChat) {
    if (asking) return;
    setError('');
    try {
      await client.deleteSideChat(chat.id, bot.id);
      if (!mountedRef.current) return;
      setChats((prev) => {
        const remaining = prev.filter((item) => item.id !== chat.id);
        if (activeChatRef.current === chat.id) {
          setActiveChatId(remaining[0]?.id ?? null);
        }
        return remaining;
      });
    } catch (err) {
      if (mountedRef.current) setError(errorText(err, client.getLocale()));
    }
  }

  const activeChat = useMemo(
    () => chats.find((item) => item.id === activeChatId) ?? null,
    [chats, activeChatId],
  );

  return (
    <div className="bt-side-pane">
      <div className="bt-side-banner" role="note">
        <Info size={14} aria-hidden="true" />
        <span>{bt('bot.side.banner')}</span>
      </div>

      <div className="bt-side-bar">
        <button
          type="button"
          className="btn ghost sm"
          disabled={asking}
          onClick={() => {
            creatingNewRef.current = true;
            setActiveChatId(null);
            setError('');
            inputRef.current?.focus({ preventScroll: true });
          }}
        >
          <Plus size={13} aria-hidden="true" />
          <span>{bt('bot.side.newThread')}</span>
        </button>

        {chats.length > 0 && (
          <div className="bt-side-threads" aria-label={bt('bot.side.threadsLabel')}>
            {chats.map((chat) => {
              const selected = chat.id === activeChatId;
              return (
                <div
                  key={chat.id}
                  className="bt-side-chip"
                  data-active={selected ? 'true' : undefined}
                >
                  <button
                    type="button"
                    className="bt-side-chip-select"
                    aria-pressed={selected}
                    title={chat.title}
                    onClick={() => {
                      creatingNewRef.current = false;
                      setActiveChatId(chat.id);
                      setError('');
                    }}
                  >
                    {chat.title}
                  </button>
                  <button
                    type="button"
                    className="bt-side-chip-del"
                    aria-label={bt('bot.side.deleteThread', { title: chat.title })}
                    disabled={asking}
                    onClick={() => void handleDelete(chat)}
                  >
                    <Trash2 size={11} aria-hidden="true" />
                  </button>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {error && (
        <div className="bt-mem-alert" role="alert">
          <CircleAlert size={14} aria-hidden="true" />
          <span>{error}</span>
        </div>
      )}

      <div className="bt-side-turns">
        {loading && chats.length === 0 && !asking ? (
          <small role="status">{bt('bot.side.loading')}</small>
        ) : activeChat ? (
          activeChat.turns.map((turn) => (
            <div key={turn.id} className="bt-side-turn">
              <div className="bt-side-q">{turn.question}</div>
              {turn.status === 'failed' ? (
                <div className="bt-mem-alert" role="alert">
                  <CircleAlert size={14} aria-hidden="true" />
                  <span>{turn.error || bt('bot.side.failedTurn')}</span>
                </div>
              ) : turn.answer ? (
                <div className="bt-side-a">
                  <MarkdownBody text={turn.answer} allowImages={false} />
                </div>
              ) : null}
            </div>
          ))
        ) : !asking ? (
          <EmptyState
            icon={<MessageSquareDashed size={22} aria-hidden="true" />}
            title={bt('bot.details.sideChatEmptyTitle')}
            description={bt('bot.side.emptyDesc')}
          />
        ) : null}

        {asking && pendingPrompt && (
          <div className="bt-side-turn">
            <div className="bt-side-q">{pendingPrompt}</div>
            <div className="bt-side-thinking" role="status">
              {bt('bot.side.thinking')}
            </div>
          </div>
        )}
      </div>

      <form
        className="bt-side-composer"
        onSubmit={(e) => {
          e.preventDefault();
          if (!asking && draft.trim()) {
            void submitQuestion(draft, activeChatId ?? undefined, true);
          }
        }}
      >
        <textarea
          ref={inputRef}
          rows={2}
          aria-label={bt('bot.side.inputAria')}
          placeholder={bt('bot.side.inputPlaceholder')}
          value={draft}
          disabled={asking}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (isImeComposing(e)) return;
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault();
              if (!asking && draft.trim()) {
                void submitQuestion(draft, activeChatId ?? undefined, true);
              }
            }
          }}
        />
        <button
          type="submit"
          className="btn primary sm"
          aria-label={bt('bot.side.send')}
          disabled={asking || !draft.trim()}
        >
          <ArrowUp size={14} aria-hidden="true" />
          <span>{bt('bot.side.send')}</span>
        </button>
      </form>
    </div>
  );
}
