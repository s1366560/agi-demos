import { useEffect, useRef, useState } from 'react';

import { MathText } from '@agistack/ui-primitives';
import { errorText, nameFor } from './client';
import { useBotI18n } from './i18n';
import { StateLabel } from './shared';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

interface Props {
  sdk: PluginUiSdk;
  conversation: string;
  bots: BotDefinition[];
}

// Historical summaries can predate a retry. Expose no controls on these rows.
export function TaskArchive({ sdk, conversation, bots }: Props) {
  const { bt, locale } = useBotI18n();
  const [open, setOpen] = useState(false);
  const [rows, setRows] = useState<BotRun[]>([]);
  const [before, setBefore] = useState(0);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const request = useRef<AbortController | null>(null);
  useEffect(() => () => request.current?.abort(), []);
  async function load(cursor: number) {
    request.current?.abort();
    const abort = new AbortController();
    request.current = abort;
    setBusy(true);
    setError('');
    setOpen(true);
    setBefore(cursor);
    setRows([]);
    try {
      const path = '/history?kind=tasks&conversation_id=' + encodeURIComponent(conversation)
        + (cursor ? '&before=' + cursor : '');
      const page = await sdk.routes.fetch<BotRun[]>(path, { signal: abort.signal, cache: 'no-store' });
      if (abort.signal.aborted) return;
      // Older Hosts may ignore kind and return the message page.
      if (page.some(r => !r.task || (cursor && r.seq >= cursor))) {
        setError(bt('bot.archive.unavailable'));
      } else setRows(page);
    } catch (e) {
      if (!abort.signal.aborted) setError(errorText(e));
    } finally {
      if (!abort.signal.aborted) setBusy(false);
    }
  }
  const visible = rows.filter(({ task }) => !task.control && task.conversation_id === conversation);
  return <section className="bot-section">
    <button className="btn ghost sm" aria-expanded={open} onClick={() => {
      if (!open) return void load(0);
      request.current?.abort();
      setOpen(false);
      setRows([]);
    }}>{bt('bot.archive.title')}</button>
    {open && <>
      {busy && <small role="status">{bt('bot.common.loading')}</small>}
      {error && <div role="alert">{error}
        <button className="btn sm" onClick={() => void load(before)}>{bt('bot.common.retry')}</button>
      </div>}
      {!busy && !error && !visible.length && <small>{bt('bot.archive.empty')}</small>}
      {visible.map(({ task, seq }) => <details key={seq}>
        <summary>
          <span className="bot-text">{task.objective}</span>
          <span className="bot-row">
            <StateLabel state={task.state} />
            <small>{nameFor(task.target, bots)} · {new Date(task.updated_at).toLocaleString(locale)}</small>
          </span>
        </summary>
        <div className="bot-text"><MathText text={task.result || task.progress} /></div>
      </details>)}
      {rows.length === 20 && <button className="btn ghost sm" onClick={() => void load(rows[19].seq)}>
        {bt('bot.archive.olderTasks')}</button>}
      {!!before && <button className="btn ghost sm" disabled={busy} onClick={() => void load(0)}>
        {bt('bot.archive.latestTasks')}</button>}
    </>}
  </section>;
}
