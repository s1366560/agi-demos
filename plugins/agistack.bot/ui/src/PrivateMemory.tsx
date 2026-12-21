import { useEffect, useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';

import { errorText, type BotClient } from './client';
import { useBotI18n } from './i18n';

import type { BotMemory } from '@agistack/bot-contracts/generated/BotMemory';
import type { BotMemoryAction } from '@agistack/bot-contracts/generated/BotMemoryAction';
import type { BotMemoryReceipt } from '@agistack/bot-contracts/generated/BotMemoryReceipt';

type Props = {
  bot: string;
  client: Pick<BotClient, 'memories' | 'controlMemory'>;
  receipt?: BotMemoryReceipt;
};

export function PrivateMemory({ bot, client, receipt }: Props) {
  const { bt } = useBotI18n();
  const [open, setOpen] = useState(false);
  const label = receipt?.status === 'pending' ? bt('bot.memory.suggestedTurn')
    : receipt?.status === 'saved' ? bt('bot.memory.savedTurn')
    : receipt?.status === 'full' ? bt('bot.memory.fullTurn')
    : receipt?.status === 'invalid' ? bt('bot.memory.invalidTurn')
    : bt('bot.memory.manage');

  return <section className="bot-private-memory">
    <button type="button" className="btn ghost sm" aria-expanded={open} onClick={() => setOpen(!open)}>
      {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}{label}
    </button>
    {open && <MemoryList key={bot} bot={bot} client={client} receipt={receipt} />}
  </section>;
}

function MemoryList({ bot, client, receipt }: Props) {
  const { bt } = useBotI18n();
  const [rows, setRows] = useState<BotMemory[]>();
  const [revision, setRevision] = useState(0);
  const [working, setWorking] = useState(false);
  const [result, setResult] = useState('');
  const [error, setError] = useState('');
  const { memories } = client;

  useEffect(() => {
    const controller = new AbortController();
    memories(bot, controller.signal).then(data => {
      if (controller.signal.aborted) return;
      // The manual compatibility note is edited with the Bot definition.
      setRows(data.filter(m => m.conversation_id === 'bot:' + bot && m.id !== 'definition'
        && (!receipt?.id || m.id === receipt.id)));
    }).catch(e => {
      if (!controller.signal.aborted) setError(errorText(e));
    });
    return () => controller.abort();
  }, [memories, bot, revision, receipt?.id]);

  function reload() {
    setRows(undefined);
    setRevision(n => n + 1);
  }

  async function control(row: BotMemory, action: BotMemoryAction, text?: string) {
    setWorking(true);
    setError('');
    setResult('');
    try {
      const ack = await client.controlMemory({ bot_id: bot, id: row.id, version: row.version, action, text });
      if (ack.id !== row.id || ack.version !== row.version + 1 ||
        ack.status !== (action === 'delete' ? 'deleted' : 'saved')) throw new Error('Invalid memory receipt');
      setResult(action === 'delete' ? bt('bot.memory.removed') : bt('bot.memory.saved'));
    } catch (e) {
      setError(errorText(e));
    } finally {
      // After a lost response, read back the authoritative revision. No automatic replay.
      reload();
      setWorking(false);
    }
  }

  return <div className="bot-stack">
    <small>{bt('bot.memory.privacyHint')}</small>
    {result && <small role="status">{result}</small>}
    {error && <p role="alert">{error} <button type="button" className="btn sm" onClick={() => {
      setError(''); reload();
    }}>{bt('bot.common.refresh')}</button></p>}
    {!rows && !error && <small role="status">{bt('bot.memory.checking')}</small>}
    {rows?.length === 0 && !result && <small>{bt('bot.memory.empty')}</small>}
    {rows?.map(row => <MemoryRow key={row.id + ':' + row.version} row={row} disabled={working} control={control} />)}
  </div>;
}

function MemoryRow({ row, control, disabled }: {
  row: BotMemory;
  control: (row: BotMemory, action: BotMemoryAction, text?: string) => Promise<void>;
  disabled: boolean;
}) {
  const { bt } = useBotI18n();
  const [mode, setMode] = useState<'view' | 'edit' | 'delete'>('view');
  const [draft, setDraft] = useState(row.text);
  const pending = row.state === 'pending';
  const origin = row.source === 'message' ? bt('bot.memory.originSelected')
    : row.source === 'setting' ? bt('bot.memory.originEdited')
    : pending ? bt('bot.memory.originPending') : bt('bot.memory.originConfirmed');

  return <article>
    <small>{origin} · v{row.version} · {new Date(row.updated_at).toLocaleString()}</small>
    {mode === 'edit' ? <textarea className="text-area" rows={3} aria-label={bt('bot.memory.editAria')}
      value={draft} onChange={e => setDraft(e.target.value)} /> : <div className="bot-text">{row.text}</div>}
    <div className="bot-row bot-wrap">
      {mode === 'view' ? <>
        {pending ? <button type="button" className="btn sm primary" disabled={disabled} onClick={() => void control(row, 'confirm')}>
          {bt('bot.memory.remember')}</button> :
          <button type="button" className="btn sm" disabled={disabled} onClick={() => setMode('edit')}>{bt('bot.common.edit')}</button>}
        <button type="button" className="btn sm ghost" disabled={disabled} onClick={() => setMode('delete')}>
          {pending ? bt('bot.common.dismiss') : bt('bot.common.remove')}</button>
      </> : <>
        <button type="button" className="btn sm" disabled={disabled || (mode === 'edit' && (!draft.trim() || draft === row.text))}
          onClick={() => void control(row, mode, mode === 'edit' ? draft : undefined)}>
          {mode === 'edit' ? bt('bot.memory.saveMemory') : bt('bot.common.confirmRemoval')}</button>
        <button type="button" className="btn sm ghost" disabled={disabled} onClick={() => { setDraft(row.text); setMode('view'); }}>
          {bt('bot.common.cancel')}</button>
      </>}
    </div>
  </article>;
}
