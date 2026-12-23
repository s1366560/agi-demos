import { FailureNotice } from './FailureNotice';
import { useEffect, useId, useRef, useState } from 'react';
import { ArrowLeft, CalendarClock, CalendarPlus, ChevronRight, ListChecks, Pause, PenLine, Play, RotateCw, Trash2 } from 'lucide-react';

import { errorText, isActive } from './client';
import { useBotI18n, type BotMessageKey } from './i18n';
import { Modal, StateLabel } from './shared';
import { useBotPage } from './useBotPage';

import type { BotRoutine } from '@agistack/bot-contracts/generated/BotRoutine';
import type { BotRoutineAction } from '@agistack/bot-contracts/generated/BotRoutineAction';
import type { BotRoutineControl } from '@agistack/bot-contracts/generated/BotRoutineControl';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';
import type { BotSchedule } from '@agistack/bot-contracts/generated/BotSchedule';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import './Routines.css';

interface Props {
  sdk: PluginUiSdk;
  conversation: string;
  tasks: BotTask[];
  inspect: (task: BotTask) => void;
  data: BotSnapshot;
  refresh: () => void;
  controlledOpen?: boolean;
  onControlledClose?: () => void;
  hideTrigger?: boolean;
}

export const scheduleKindKeys: Record<BotSchedule['kind'], BotMessageKey> = {
  once: 'bot.routines.kind.once',
  interval: 'bot.routines.kind.interval',
  daily: 'bot.routines.kind.daily',
  weekly: 'bot.routines.kind.weekly',
  monthly: 'bot.routines.kind.monthly',
  cron: 'bot.routines.kind.cron',
};

const weekdayKeys: readonly BotMessageKey[] = [
  'bot.routines.weekday.1',
  'bot.routines.weekday.2',
  'bot.routines.weekday.3',
  'bot.routines.weekday.4',
  'bot.routines.weekday.5',
  'bot.routines.weekday.6',
  'bot.routines.weekday.7',
];

export function byKind(kind: BotSchedule['kind'], before?: BotSchedule): BotSchedule {
  const time_zone = before && 'time_zone' in before ? before.time_zone : Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  const time = before && 'time' in before ? before.time : '09:00';
  switch (kind) {
    case 'once': return { kind, date: '', time, time_zone };
    case 'interval': return { kind, minutes: 60 };
    case 'daily': return { kind, time, time_zone };
    case 'weekly': return { kind, weekdays: [1], time, time_zone };
    case 'monthly': return { kind, day: 1, time, time_zone };
    case 'cron': return { kind, expression: '0 9 * * 1-5', time_zone };
  }
}

export function draftRoutine(conversation: string, report: boolean): BotRoutine {
  return { id: '', conversation_id: conversation, version: 0, report, name: '', objective: '', enabled: false,
    schedule: byKind('daily'), last_error: '', next_run_at: null, exhausted: false };
}

export function nextLabel(item: BotRoutine, locale: string) {
  if (!item.next_run_at) return '';
  const at = new Date(item.next_run_at);
  const timeZone = 'time_zone' in item.schedule ? item.schedule.time_zone : undefined;
  try {
    return at.toLocaleString(locale, { timeZone, month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', timeZoneName: 'short' });
  } catch { return at.toLocaleString(locale); }
}

export function ScheduleFields({ value, report, change }: {
  value: BotSchedule; report: boolean; change: (schedule: BotSchedule) => void;
}) {
  const { bt } = useBotI18n();
  const listId = useId();
  const kinds = (Object.keys(scheduleKindKeys) as BotSchedule['kind'][]).filter(k => !report || k === 'daily' || k === 'weekly');
  function weekday(day: number) {
    if (value.kind !== 'weekly') return;
    const weekdays = value.weekdays.includes(day)
      ? value.weekdays.filter(d => d !== day)
      : [...value.weekdays, day].sort();
    change({ ...value, weekdays });
  }
  return <>
    <div className="bot-fields">
      <label>{bt('bot.routines.frequency')}
        <select value={value.kind} className="select-input" onChange={e => change(byKind(e.target.value as BotSchedule['kind'], value))}>
          {kinds.map(k => <option value={k} key={k}>{bt(scheduleKindKeys[k])}</option>)}
        </select>
      </label>
      {value.kind === 'once' && <label>{bt('bot.routines.date')}
        <input type="date" className="text-input" required value={value.date}
          onChange={e => change({ ...value, date: e.target.value })} /></label>}
      {value.kind === 'interval' && <label>{bt('bot.routines.minutes')}
        <input type="number" className="text-input" required min={1} max={4294967295} value={value.minutes || ''}
          onChange={e => change({ ...value, minutes: Number(e.target.value) })} /></label>}
      {value.kind === 'monthly' && <label>{bt('bot.routines.dayOfMonth')}
        <input type="number" className="text-input" required min={1} max={31} value={value.day || ''}
          onChange={e => change({ ...value, day: Number(e.target.value) })} /></label>}
      {'time' in value && <label>{bt('bot.routines.time')}
        <input type="time" className="text-input" required value={value.time}
          onChange={e => change({ ...value, time: e.target.value })} /></label>}
      {value.kind === 'cron' && <label>{bt('bot.routines.cronExpression')}
        <input className="text-input" required maxLength={128} value={value.expression}
          onChange={e => change({ ...value, expression: e.target.value })} /></label>}
      {'time_zone' in value && <label>{bt('bot.routines.timeZone')}
        <input className="text-input" required value={value.time_zone} list={listId} placeholder="Asia/Shanghai"
          onChange={e => change({ ...value, time_zone: e.target.value })} /></label>}
    </div>
    {value.kind === 'weekly' && <div className="bot-row bot-wrap">
      {weekdayKeys.map((key, i) =>
        <button type="button" className={'btn sm' + (value.weekdays.includes(i + 1) ? ' primary' : '')} key={key}
          aria-pressed={value.weekdays.includes(i + 1)} onClick={() => weekday(i + 1)}>
          {bt(key)}
        </button>)}
    </div>}
    {value.kind === 'monthly' && value.day > 28 && <p>{bt('bot.routines.monthlySkipHint')}</p>}
    {value.kind === 'cron' && <p>{bt('bot.routines.cronHint')}</p>}
    <datalist id={listId}>
      {['UTC', ...(Intl.supportedValuesOf?.('timeZone') ?? [])].map(zone => <option key={zone} value={zone} />)}
    </datalist>
  </>;
}

function RoutineEditor({ initial, save, back, busy }: {
  initial: BotRoutine; save: (item: BotRoutine) => void; back: () => void; busy: boolean;
}) {
  const { bt } = useBotI18n();
  const [value, setValue] = useState(initial);
  const valid = value.name.trim() && (value.report || value.objective.trim())
    && (value.schedule.kind !== 'weekly' || value.schedule.weekdays.length > 0);
  return <form className="bot-stack bot-form" onSubmit={e => {
    e.preventDefault();
    if (valid && !busy) save(value);
  }}>
    <div className="bot-row">
      <button type="button" className="btn ghost sm" disabled={busy} onClick={back}>
        <ArrowLeft size={15} />{bt('bot.common.back')}
      </button>
      <strong>{value.report ? bt('bot.routines.scheduledReport') : bt('bot.routines.routine')}</strong>
    </div>
    <label>{bt('bot.routines.name')}
      <input className="text-input" required value={value.name} autoFocus maxLength={64}
        placeholder={value.report ? bt('bot.routines.reportPlaceholder') : bt('bot.routines.routinePlaceholder')}
        onChange={e => setValue({ ...value, name: e.target.value })} />
    </label>
    {value.report && <p>{bt('bot.routines.reportHint')}</p>}
    <label>{value.report ? bt('bot.routines.reportFocus') : bt('bot.routines.instructions')}
      <textarea className="text-area" rows={3} required={!value.report} maxLength={4096} value={value.objective}
        onChange={e => setValue({ ...value, objective: e.target.value })} /></label>
    <ScheduleFields value={value.schedule} report={value.report}
      change={schedule => setValue({ ...value, schedule })} />
    <label className="bot-check">
      <input type="checkbox" checked={value.enabled} onChange={e => setValue({ ...value, enabled: e.target.checked })} />
      {bt('bot.routines.enableOnSave')}
    </label>
    <p>{bt('bot.routines.hostHint')}</p>
    <div className="bot-row bot-routine-actions">
      <button type="button" className="btn ghost" disabled={busy} onClick={back}>{bt('bot.common.cancel')}</button>
      <button type="submit" className="btn primary" disabled={!valid || busy}>{bt('bot.common.save')}</button>
    </div>
  </form>;
}

function RunHistory({ item, sdk, history, inspect }: {
  item: BotRoutine; sdk: PluginUiSdk; history: BotTask[]; inspect: Props['inspect'];
}) {
  const { bt, locale } = useBotI18n();
  const [opened, setOpened] = useState(false);
  const [selected, setSelected] = useState('');
  const page = useBotPage<BotRun>(sdk, opened ? '/runs?routine_id=' + encodeURIComponent(item.id) : '');
  const runs = new Map<string, BotTask>();
  for (const { task } of page.entries) {
    if (task.routine_id === item.id && task.conversation_id === item.conversation_id && !runs.has(task.task_id)) {
      runs.set(task.task_id, task);
    }
  }
  const live = new Set(history.map(task => task.task_id));
  for (const task of history) runs.set(task.task_id, task);
  const sorted = [...runs.values()].sort((a, b) => b.created_at - a.created_at);
  return <details onToggle={event => { if (event.currentTarget.open) setOpened(true); }}>
    <summary>{bt('bot.routines.runHistory')}</summary>
    {sorted.map(task => {
      const active = live.has(task.task_id);
      const expanded = !active && selected === task.task_id;
      return <div key={task.task_id}>
        <button className="bot-entry bot-row" aria-expanded={active ? undefined : expanded}
          onClick={() => active ? inspect(task) : setSelected(expanded ? '' : task.task_id)}>
          <time>{new Date(task.created_at).toLocaleString(locale)}</time>
          <StateLabel state={task.state} /><ChevronRight size={14} />
        </button>
        {expanded && <div className="bot-stack bot-run-detail">
          <strong className="bot-text">{task.objective}</strong>
          {task.state === 'failed' ? <FailureNotice compact failure={task.failure} />
            : task.result && <p className="bot-text">{task.result}</p>}
          <small>{bt('bot.routines.archivedRun')} · {task.tokens} tokens</small>
        </div>}
      </div>;
    })}
    {page.busy && <p>{bt('bot.routines.loadingRuns')}</p>}
    {page.error && <p role="alert">{page.error}</p>}
    {page.more && <button className="btn sm ghost" onClick={page.next} disabled={page.busy}>
      {page.error ? bt('bot.common.retry') : bt('bot.routines.olderRuns')}</button>}
    {!sorted.length && !page.busy && !page.error && <p>{bt('bot.routines.noRunsYet')}</p>}
  </details>;
}

function RoutineCard({ item, history, edit, act, inspect, busy, sdk }: {
  item: BotRoutine; history: BotTask[]; edit: () => void; act: (action: BotRoutineAction) => void;
  inspect: Props['inspect']; busy: boolean; sdk: PluginUiSdk;
}) {
  const { bt, locale } = useBotI18n();
  const [confirm, setConfirm] = useState(false);
  const running = history.some(isActive);
  const next = item.next_run_at;
  const done = item.exhausted;
  return <section className="bot-routine-card bot-stack">
    <div className="bot-row">
      {item.report ? <ListChecks size={16} /> : <CalendarClock size={16} />}
      <strong className="bot-cut">{item.name}</strong>
      <span className="pill">{bt(scheduleKindKeys[item.schedule.kind])}</span>
    </div>
    <p>{item.enabled && next
      ? bt('bot.routines.nextRun', { when: nextLabel(item, locale) })
      : done ? bt('bot.routines.ended') : bt('bot.routines.paused')}</p>
    {item.last_error && <div className="bot-banner" role="status">{bt('bot.routines.lastRunIncomplete')}</div>}
    <div className="bot-row bot-wrap">
      <button className="btn sm" disabled={busy || running} onClick={() => act('run')}>
        <Play size={13} />{running ? bt('bot.routines.inProgress') : bt('bot.routines.runNow')}
      </button>
      {!done && <button className="btn ghost sm" disabled={busy} onClick={() => act(item.enabled ? 'pause' : 'resume')}>
        {item.enabled ? <Pause size={13} /> : <RotateCw size={13} />}{item.enabled ? bt('bot.routines.pause') : bt('bot.routines.resume')}
      </button>}
      <button className="btn ghost sm" disabled={busy} onClick={edit}><PenLine size={13} />{bt('bot.common.edit')}</button>
      <button className="btn ghost sm" disabled={busy} onClick={() => setConfirm(true)}><Trash2 size={13} />{bt('bot.common.remove')}</button>
    </div>
    {confirm && <div className="bot-row bot-wrap">
      <p>{bt('bot.routines.removeConfirm')}</p>
      <button className="btn sm ghost" onClick={() => setConfirm(false)}>{bt('bot.common.cancel')}</button>
      <button className="btn sm" disabled={busy} onClick={() => act('remove')}>{bt('bot.common.confirmRemoval')}</button>
    </div>}
    <RunHistory item={item} history={history} sdk={sdk} inspect={inspect} />
  </section>;
}

export function Routines({
  sdk, conversation, data, tasks, inspect, refresh,
  controlledOpen, onControlledClose, hideTrigger = false,
}: Props) {
  const { bt, locale } = useBotI18n();
  const [innerOpen, setInnerOpen] = useState(false);
  const open = controlledOpen ?? innerOpen;
  const [editing, setEditing] = useState<BotRoutine | null>(null);
  const [records, setRecords] = useState<BotRoutine[]>([]);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const http = useRef(sdk.routes);
  http.current = sdk.routes;
  const request = useRef(0);
  useEffect(() => {
    if (busy || (hideTrigger && !open)) return;
    const generation = ++request.current;
    const controller = new AbortController();
    void http.current.fetch<BotRoutine[]>('/routines', { signal: controller.signal, cache: 'no-store' }).then(items => {
      if (generation === request.current && !controller.signal.aborted) setRecords(items);
    }).catch(e => {
      if (generation === request.current && !controller.signal.aborted) setError(errorText(e));
    });
    return () => controller.abort();
  }, [busy, open, hideTrigger, data.revision]);
  const items = records.filter(r => r.conversation_id === conversation)
    .sort((a, b) => (a.next_run_at ?? Infinity) - (b.next_run_at ?? Infinity) || a.name.localeCompare(b.name));
  const enabled = items.filter(r => r.enabled);
  const next = enabled[0]?.next_run_at;
  const title = bt('bot.routines.title');
  async function post(payload: BotRoutine | BotRoutineControl) {
    setBusy(true);
    setError('');
    ++request.current;
    try {
      const path = 'action' in payload ? '/routines/control' : '/routines/save';
      const item = await http.current.fetch<BotRoutine>(path, { method: 'POST', body: JSON.stringify(payload) });
      setRecords(raw => [...raw.filter(r => r.id !== item.id), ...('action' in payload && payload.action === 'remove' ? [] : [item])]);
      setEditing(null);
      refresh();
    } catch (e) { setError(errorText(e)); }
    finally { setBusy(false); }
  }
  function close() {
    if (busy) return;
    if (controlledOpen === undefined) setInnerOpen(false);
    onControlledClose?.();
    setEditing(null);
    setError('');
  }
  return <>
    {!hideTrigger && <button className="bot-entry bot-routine-preview" onClick={() => setInnerOpen(true)}>
      <span className="bot-row"><CalendarClock size={15} /><strong>{title}</strong>
        {enabled.length > 0 && <span className="count-badge">{enabled.length}</span>}<ChevronRight size={14} />
      </span>
      <span className="bot-cut">{next ? enabled[0].name + ' · ' + nextLabel(enabled[0], locale)
        : items.length ? bt('bot.routines.schedulesAndHistory') + ' · ' + items.length : bt('bot.routines.scheduleTaskOrReport')}</span>
    </button>}
    {open && <Modal title={title} close={close}>
      {error && <div className="bot-banner" role="alert">{error}</div>}
      {editing ? <RoutineEditor initial={editing} busy={busy} back={() => { setEditing(null); setError(''); }}
        save={item => void post(item)} /> : <div className="bot-stack bot-form">
        <div className="bot-row bot-wrap">
          <button className="btn primary sm" disabled={busy} onClick={() => setEditing(draftRoutine(conversation, false))}>
            <CalendarPlus size={15} />{bt('bot.routines.newRoutine')}</button>
          <button className="btn sm" disabled={busy} onClick={() => setEditing(draftRoutine(conversation, true))}>
            <ListChecks size={15} />{bt('bot.routines.newReport')}</button>
        </div>
        {!items.length && <div className="bot-empty"><CalendarClock size={25} />
          {bt('bot.routines.emptyHint')}</div>}
        {items.map(item => <RoutineCard key={item.id} item={item} busy={busy} edit={() => setEditing(item)}
          sdk={sdk} history={tasks.filter(t => t.routine_id === item.id && t.conversation_id === conversation)}
          act={action => void post({ id: item.id, version: item.version, action })}
          inspect={task => { close(); inspect(task); }} />)}
      </div>}
    </Modal>}
  </>;
}
