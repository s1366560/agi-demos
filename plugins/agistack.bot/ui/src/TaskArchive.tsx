import { FailureNotice } from './FailureNotice';
import { useEffect, useRef, useState } from 'react';

import { MathText } from '@agistack/ui-primitives';
import { errorText, nameFor } from './client';
import { useBotI18n } from './i18n';
import { formatWorkspace, StateLabel } from './shared';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

interface Props {
  sdk: PluginUiSdk;
  conversation: string;
  bots: BotDefinition[];
  live?: BotRun['task'][];
  search?: string;
  jump?: (task: BotRun['task']) => void;
}

// Historical summaries can predate a retry. Expose no controls on these rows.
export function TaskArchive({ sdk, conversation, bots, live, search, jump }: Props) {
  const { bt, locale } = useBotI18n();
  const [open, setOpen] = useState(false);
  const [rows, setRows] = useState<BotRun[]>([]);
  const [before, setBefore] = useState(0);
  const [next, setNext] = useState(0);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const request = useRef<AbortController | null>(null);
  const seen = useRef(new Set<string>());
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
      const path = '/history?kind=tasks&' + (conversation ? 'conversation_id=' + encodeURIComponent(conversation) : 'scope=all');
      const ids = new Set(cursor ? seen.current : []);
      const current = new Set(live?.map(t => t.task_id));
      // The current snapshot can already include 256 completed tasks.
      // Skip overlapping pages in a bounded batch, retaining a resumable cursor.
      for (let batch = 0; batch < 14; batch++) {
        const page = await sdk.routes.fetch<BotRun[]>(path + (cursor ? '&before=' + cursor : ''),
          { signal: abort.signal, cache: 'no-store' });
        if (abort.signal.aborted) return;
        // Older Hosts may ignore kind and return the message page.
        if (page.some(r => !r.task || (cursor && r.seq >= cursor))) {
          setError(bt('bot.archive.unavailable'));
          return;
        }
        const older = page.filter(({ task }) => {
          if (task.control || task.parent_task_id || (conversation && task.conversation_id !== conversation)) return false;
          if (ids.has(task.task_id)) return false;
          ids.add(task.task_id);
          return !current.has(task.task_id);
        });
        cursor = page.length === 20 ? page[19].seq : 0;
        if (older.length || !cursor || batch === 13) {
          seen.current = ids;
          setRows(older);
          setNext(cursor);
          return;
        }
      }
    } catch (e) {
      if (!abort.signal.aborted) setError(errorText(e));
    } finally {
      if (!abort.signal.aborted) setBusy(false);
    }
  }
  const visible = rows.filter(({ task }) => !live?.some(item => item.task_id === task.task_id) &&
    (!search || [task.objective, task.result, task.workspace, nameFor(task.target, bots)].join(' ').toLocaleLowerCase().includes(search)));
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
        {task.state === 'failed' ? <FailureNotice compact failure={task.failure} />
          : <div className="bot-text"><MathText text={task.result || task.progress} /></div>}
        {task.workspace && <small className="bot-text">{formatWorkspace(task.workspace, bt)}</small>}
        {jump && <button className="btn sm" onClick={() => jump(task)}>{bt('bot.inspector.viewInChat')}</button>}
      </details>)}
      {!busy && !error && !!next && <button className="btn ghost sm" onClick={() => void load(next)}>
        {bt('bot.archive.olderTasks')}</button>}
      {!!before && <button className="btn ghost sm" disabled={busy} onClick={() => void load(0)}>
        {bt('bot.archive.latestTasks')}</button>}
    </>}
  </section>;
}
