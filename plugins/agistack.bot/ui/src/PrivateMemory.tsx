import { useEffect, useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';

import { errorText, type BotClient } from './client';
import { useCopy } from './shared';

import type { BotMemory } from '@agistack/bot-contracts/generated/BotMemory';
import type { BotMemoryAction } from '@agistack/bot-contracts/generated/BotMemoryAction';
import type { BotMemoryReceipt } from '@agistack/bot-contracts/generated/BotMemoryReceipt';

type Props = {
  bot: string;
  client: Pick<BotClient, 'memories' | 'controlMemory'>;
  receipt?: BotMemoryReceipt;
};

export function PrivateMemory({ bot, client, receipt }: Props) {
  const copy = useCopy();
  const [open, setOpen] = useState(false);
  const label = receipt?.status === 'pending' ? copy('本轮记忆建议', 'Memory suggested this turn')
    : receipt?.status === 'saved' ? copy('本轮已保存记忆', 'Memory saved this turn')
    : receipt?.status === 'full' ? copy('记忆已满，本轮未写入', 'Memory full. Note not saved.')
    : receipt?.status === 'invalid' ? copy('未找到对应原文，本轮未写入', 'No matching source text. Note not saved.')
    : copy('管理对话记忆', 'Manage chat memories');

  return <section className="bot-private-memory">
    <button type="button" className="btn ghost sm" aria-expanded={open} onClick={() => setOpen(!open)}>
      {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}{label}
    </button>
    {open && <MemoryList key={bot} bot={bot} client={client} receipt={receipt} />}
  </section>;
}

function MemoryList({ bot, client, receipt }: Props) {
  const copy = useCopy();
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
      setResult(action === 'delete' ? copy('已移除', 'Removed') : copy('已保存', 'Saved'));
    } catch (e) {
      setError(errorText(e));
    } finally {
      // After a lost response, read back the authoritative revision. No automatic replay.
      reload();
      setWorking(false);
    }
  }

  return <div className="bot-stack">
    <small>{copy('仅用于这位 Bot 的私聊。建议需确认，变更立即生效。编辑或移除已使用的记忆可能中止相关任务。',
      'Private to this Bot’s chats. Suggestions require confirmation. Changes apply immediately. Editing or removing a note in use may stop related tasks.')}</small>
    {result && <small role="status">{result}</small>}
    {error && <p role="alert">{error} <button type="button" className="btn sm" onClick={() => {
      setError(''); reload();
    }}>{copy('刷新', 'Refresh')}</button></p>}
    {!rows && !error && <small role="status">{copy('正在核对记忆…', 'Checking memories…')}</small>}
    {rows?.length === 0 && !result && <small>{copy('没有对应的对话记忆。', 'No matching chat memories.')}</small>}
    {rows?.map(row => <MemoryRow key={row.id + ':' + row.version} row={row} disabled={working} control={control} />)}
  </div>;
}

function MemoryRow({ row, control, disabled }: {
  row: BotMemory;
  control: (row: BotMemory, action: BotMemoryAction, text?: string) => Promise<void>;
  disabled: boolean;
}) {
  const copy = useCopy();
  const [mode, setMode] = useState<'view'|'edit'|'delete'>('view');
  const [draft, setDraft] = useState(row.text);
  const pending = row.state === 'pending';
  const origin = row.source === 'message' ? copy('本人选中', 'Selected by you')
    : row.source === 'setting' ? copy('本人编辑', 'Edited by you')
    : pending ? copy('待确认', 'Pending confirmation') : copy('已确认的建议', 'Confirmed suggestion');

  return <article>
    <small>{origin} · v{row.version} · {new Date(row.updated_at).toLocaleString()}</small>
    {mode === 'edit' ? <textarea className="text-area" rows={3} aria-label={copy('编辑私人记忆', 'Edit private memory')}
      value={draft} onChange={e => setDraft(e.target.value)} /> : <div className="bot-text">{row.text}</div>}
    <div className="bot-row bot-wrap">
      {mode === 'view' ? <>
        {pending ? <button type="button" className="btn sm primary" disabled={disabled} onClick={() => void control(row, 'confirm')}>
          {copy('确认记住', 'Remember')}</button> :
          <button type="button" className="btn sm" disabled={disabled} onClick={() => setMode('edit')}>{copy('编辑', 'Edit')}</button>}
        <button type="button" className="btn sm ghost" disabled={disabled} onClick={() => setMode('delete')}>
          {pending ? copy('忽略', 'Dismiss') : copy('移除', 'Remove')}</button>
      </> : <>
        <button type="button" className="btn sm" disabled={disabled || (mode === 'edit' && (!draft.trim() || draft === row.text))}
          onClick={() => void control(row, mode, mode === 'edit' ? draft : undefined)}>
          {mode === 'edit' ? copy('保存记忆', 'Save memory') : copy('确认移除', 'Confirm removal')}</button>
        <button type="button" className="btn sm ghost" disabled={disabled} onClick={() => { setDraft(row.text); setMode('view'); }}>
          {copy('取消', 'Cancel')}</button>
      </>}
    </div>
  </article>;
}
