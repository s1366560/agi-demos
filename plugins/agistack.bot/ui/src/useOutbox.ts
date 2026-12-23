import { useCallback, useEffect, useRef, useState } from 'react';

import { lookupBotMessage } from './i18n';
import { useRecoveryStore } from './recovery';
import { resolveLocale, type BotClient } from './client';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotAcpSelection } from '@agistack/bot-contracts/generated/BotAcpSelection';
import type { BotMessage } from '@agistack/bot-contracts/generated/BotMessage';

export type Draft = { text: string; reply?: string; nonce?: string; remember?: string };
type Pending = { message: BotMessage; reselect?: 'workspace' | 'acp'; status: 'saving' | 'unsaved' | 'sending' | 'delivered' | 'checking' | 'unknown' | 'absent' };

// An operation keeps its exact payload until a durable receipt or authoritative
// echo is seen. Reading a missing receipt never automatically issues a POST.
export function useOutbox(client: BotClient, conversation: string, events?: BotEnvelope[]) {
  const store = useRecoveryStore(conversation);
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [pending, setPending] = useState<Pending[]>([]);
  const draft = drafts[conversation] ?? { text: '' };
  const { operation, refresh, notices } = client;
  const sending = useRef(new Set<string>());
  const lastSubmitted = useRef<Draft | undefined>(undefined);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);
  const known = useRef(new Set<string>());

  function setDraft(change: Partial<Draft>) {
    if (change.text != null) void store.saveDraft(change.text);
    // Consent is ephemeral and specific to this exact draft. An edit, reply,
    // account change or recovered draft always needs a new selection.
    setDrafts(prev => ({ ...prev, [conversation]: { ...(prev[conversation] ?? {text:''}), nonce: undefined, remember: undefined, ...change } }));
  }

  const settle = useCallback((message: BotMessage, status: Pending['status']) => {
    const id = message.message_id;
    setPending(list => list.map(item => item.message.message_id === id ? { ...item, status } : item));
    if (!known.current.has(id) && (status === 'unknown' || status === 'absent')) {
      notices?.delivery(conversation,id,true);
    }
    if (status === 'delivered') {
      notices?.delivery(conversation,id,false);
      void store.forget(id);
      setDrafts(prev => prev[conversation]?.nonce === id ? { ...prev, [conversation]: { text: '' } } : prev);
    }
  }, [conversation, store, notices]);

  const check = useCallback(async (message: BotMessage, restoreAcp = false) => {
    const id = message.message_id;
    if (known.current.has(id)) return;
    settle(message, 'checking');
    try {
      const receipt = await operation(id);
      if (receipt.status === 'not_found') {
        settle(message, 'absent');
        setDrafts(prev => {
          const active = prev[conversation];
          if (active?.nonce !== id && !(restoreAcp && !active?.text && !active?.nonce)) return prev;
          return { ...prev, [conversation]: { text: message.text, reply: message.reply_to, nonce: id } };
        });
      } else if (receipt.message_id === id && receipt.session_id === conversation) {
        settle(message, 'delivered');
        void refresh();
      } else settle(message, 'unknown');
    } catch { settle(message, 'unknown'); }
  }, [operation, refresh, conversation, settle]);

  useEffect(() => {
    if (!conversation) return;
    let active = true;
    void store.load().then(({ draft: text, operations }) => {
      if (!active) return;
      if (text) setDrafts(prev => prev[conversation] ? prev : { ...prev, [conversation]: { text } });
      for (const op of operations) {
        if ((op.kind !== 'message' && op.kind !== 'workspace_message' && op.kind !== 'acp_message') || !op.text || sending.current.has(op.id)) continue;
        if (known.current.has(op.id)) { void store.forget(op.id); continue; }
        const message: BotMessage = {
          message_id: op.id, conversation_id: conversation, text: op.text, reply_to: op.reply, mentions: op.mentions,
        };
        const reselect = op.kind === 'acp_message' ? 'acp' : op.kind === 'workspace_message' ? 'workspace' : undefined;
        setPending(prev => prev.some(x => x.message.message_id === op.id) ? prev : [...prev, { message, reselect, status: 'checking' }]);
        void check(message, op.kind === 'acp_message');
      }
    });
    return () => { active = false; };
  }, [conversation, store, check, client.reconnected]);

  useEffect(() => {
    const received = new Set(events?.filter(e => e.from === 'user').map(e => e.message_id));
    known.current = received;
    if (!received.size) return;
    setPending(list => list.some(item => received.has(item.message.message_id))
      ? list.filter(item => !received.has(item.message.message_id)) : list);
    setDrafts(prev => {
      const stale = Object.keys(prev).filter(key => prev[key].nonce && received.has(prev[key].nonce!));
      if (!stale.length) return prev;
      const updated = { ...prev };
      for (const key of stale) delete updated[key];
      return updated;
    });
  }, [events]);

  async function discard(id: string) {
    if (!await store.forget(id)) {
      const locale = client.getLocale?.() ?? resolveLocale();
      client.setError(lookupBotMessage(locale, 'bot.error.localRemoveFailed'));
      return;
    }
    notices?.delivery(conversation,id,false,true);
    setPending(list => list.filter(item => item.message.message_id !== id));
    if (draft.nonce === id) setDraft({ text: '', reply: undefined });
  }

  async function submit(message: BotMessage, clear: boolean) {
    const { message_id: id } = message;
    if (sending.current.has(id) || known.current.has(id)) return;
    sending.current.add(id);
    // Render an optimistic row immediately. Only the durable transaction
    // unlocks transport. A later draft never belongs to this operation.
    if (clear) setDrafts(prev => prev[conversation] === draft
      ? { ...prev, [conversation]: { text: '', nonce: id } } : prev);
    setPending(list => [...list.filter(item => item.message.message_id !== id), { message, reselect: message.acp_selection ? 'acp' : undefined, status: 'saving' }]);
    const persisted = await store.remember({
      id, text: message.text, reply: message.reply_to, kind: message.acp_selection ? 'acp_message' : message.workspace_once ? 'workspace_message' : 'message', mentions: message.mentions,
    }, clear);
    if (!persisted) {
      sending.current.delete(id);
      if (lastSubmitted.current === draft) lastSubmitted.current = undefined;
      if (clear) setDrafts(prev => prev[conversation]?.nonce === id
        ? { ...prev, [conversation]: { text: message.text, reply: message.reply_to, nonce: id } } : prev);
      settle(message, 'unsaved');
      return;
    }
    if (!alive.current) return;
    settle(message, 'sending');
    try {
      const receipt = await client.send(message);
      if (receipt.message_id !== id || !receipt.task_id) throw new Error('Invalid message receipt');
      settle(message, 'delivered');
    } catch {
      if (known.current.has(id)) await store.forget(id);
      else await check(message);
    } finally {
      sending.current.delete(id);
    }
  }

  const original = pending.find(item => item.message.message_id === draft.nonce);
  const requiresAcp = original?.reselect === 'acp';
  const requiresWorkspace = original?.reselect === 'workspace';
  function send(mentions: string[], workspaceOnce?: string, selection?: BotAcpSelection) {
    if ((requiresAcp && !selection) || (selection && original && !requiresAcp)) return;
    if (!draft.text.trim() || draft === lastSubmitted.current || (requiresWorkspace && !workspaceOnce)) return;
    if (original && original.status !== 'absent' && original.status !== 'unsaved') return;
    // Suppress two submissions before React commits the cleared composer.
    // A new draft, even with identical text, has its own operation ID.
    lastSubmitted.current = draft;
    if (original) {
      const message = { ...original.message };
      if (requiresAcp) message.acp_selection = selection;
      if (requiresWorkspace) message.workspace_once = workspaceOnce;
      void submit(message, true);
      return;
    }
    void submit({
      message_id: crypto.randomUUID(), conversation_id: conversation, text: draft.text.trim(),
      reply_to: draft.reply, mentions, remember: draft.remember, workspace_once: workspaceOnce, acp_selection: selection,
    }, true);
  }

  const delivered = new Set(events?.map(e => e.message_id));
  return {
    draft, setDraft, send, discard, requiresWorkspace, requiresAcp,
    retry(item: Pending) {
      if (item.status !== 'absent' && item.status !== 'unsaved') return void check(item.message);
      if (!item.reselect) return void submit(item.message, item.message.message_id === draft.nonce);
      // The pending record already owns this text. Persisting it again as an
      // ordinary draft would lose the selection requirement on the next reload.
      setDrafts(prev => prev[conversation]?.text || prev[conversation]?.reply ? prev : {
        ...prev, [conversation]: {text: item.message.text, nonce: item.message.message_id},
      });
    },
    items: pending.filter(item => item.message.conversation_id === conversation && !delivered.has(item.message.message_id)),
  };
}

export type Outbox = ReturnType<typeof useOutbox>;
