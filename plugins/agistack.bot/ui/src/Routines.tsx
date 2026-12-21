import { FailureNotice } from './FailureNotice';
import { useEffect, useId, useRef, useState } from 'react';
import { ArrowLeft, CalendarClock, CalendarPlus, ChevronRight, ListChecks, Pause, PenLine, Play, RotateCw, Trash2 } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { errorText, isActive } from './client';
import { Modal, StateLabel, useCopy } from './shared';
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
}

const labels: Record<BotSchedule['kind'], readonly [string, string]> = {
  once: ['一次', 'Once'], interval: ['固定间隔', 'Interval'], daily: ['每日', 'Daily'],
  weekly: ['每周', 'Weekly'], monthly: ['每月', 'Monthly'], cron: ['高级规则', 'Cron'],
};

function byKind(kind: BotSchedule['kind'], before?: BotSchedule): BotSchedule {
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

function draft(conversation: string, report: boolean): BotRoutine {
  return { id: '', conversation_id: conversation, version: 0, report, name: '', objective: '', enabled: false,
    schedule: byKind('daily'), last_error: '', next_run_at: null, exhausted: false };
}

function nextLabel(item: BotRoutine, locale: string) {
  if (!item.next_run_at) return '';
  const at = new Date(item.next_run_at);
  const timeZone = 'time_zone' in item.schedule ? item.schedule.time_zone : undefined;
  try {
    return at.toLocaleString(locale, {timeZone, month:'short', day:'numeric', hour:'2-digit', minute:'2-digit', timeZoneName:'short'});
  } catch { return at.toLocaleString(locale); }
}

function ScheduleFields({ value, report, change }: {
  value: BotSchedule; report: boolean; change: (schedule: BotSchedule) => void;
}) {
  const copy = useCopy();
  const listId = useId();
  const kinds = (Object.keys(labels) as BotSchedule['kind'][]).filter(k => !report || k === 'daily' || k === 'weekly');
  function weekday(day: number) {
    if (value.kind !== 'weekly') return;
    const weekdays = value.weekdays.includes(day)
      ? value.weekdays.filter(d => d !== day)
      : [...value.weekdays, day].sort();
    change({ ...value, weekdays });
  }
  return <>
    <div className="bot-fields">
      <label>{copy('频率', 'Frequency')}
        <select value={value.kind} className="select-input" onChange={e => change(byKind(e.target.value as BotSchedule['kind'], value))}>
          {kinds.map(k => <option value={k} key={k}>{copy(...labels[k])}</option>)}
        </select>
      </label>
      {value.kind === 'once' && <label>{copy('日期', 'Date')}
        <input type="date" className="text-input" required value={value.date}
          onChange={e => change({ ...value, date: e.target.value })} /></label>}
      {value.kind === 'interval' && <label>{copy('间隔分钟数', 'Minutes')}
        <input type="number" className="text-input" required min={1} max={4294967295} value={value.minutes || ''}
          onChange={e => change({ ...value, minutes: Number(e.target.value) })} /></label>}
      {value.kind === 'monthly' && <label>{copy('每月几号', 'Day of month')}
        <input type="number" className="text-input" required min={1} max={31} value={value.day || ''}
          onChange={e => change({ ...value, day: Number(e.target.value) })} /></label>}
      {'time' in value && <label>{copy('时间', 'Time')}
        <input type="time" className="text-input" required value={value.time}
          onChange={e => change({ ...value, time: e.target.value })} /></label>}
      {value.kind === 'cron' && <label>{copy('五段 Cron 表达式', 'Five-field cron expression')}
        <input className="text-input" required maxLength={128} value={value.expression}
          onChange={e => change({ ...value, expression: e.target.value })} /></label>}
      {'time_zone' in value && <label>{copy('时区', 'Time zone')}
        <input className="text-input" required value={value.time_zone} list={listId} placeholder="Asia/Shanghai"
          onChange={e => change({ ...value, time_zone: e.target.value })} /></label>}
    </div>
    {value.kind === 'weekly' && <div className="bot-row bot-wrap">
      {['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'].map((day, i) =>
        <button type="button" className={'btn sm' + (value.weekdays.includes(i + 1) ? ' primary' : '')} key={day}
          aria-pressed={value.weekdays.includes(i + 1)} onClick={() => weekday(i + 1)}>
          {copy('周' + '一二三四五六日'[i], day)}
        </button>)}
    </div>}
    {value.kind === 'monthly' && value.day > 28 &&
      <p>{copy('当月没有对应日期时将跳过。', 'Months without this date are skipped.')}</p>}
    {value.kind === 'cron' && <p>{copy('依次填写分钟、小时、日、月和星期。', 'Enter minute, hour, day of month, month and weekday.')}</p>}
    <datalist id={listId}>
      {['UTC', ...(Intl.supportedValuesOf?.('timeZone') ?? [])].map(zone => <option key={zone} value={zone} />)}
    </datalist>
  </>;
}

function RoutineEditor({ initial, save, back, busy }: {
  initial: BotRoutine; save: (item: BotRoutine) => void; back: () => void; busy: boolean;
}) {
  const copy = useCopy();
  const [value, setValue] = useState(initial);
  const valid = value.name.trim() && (value.report || value.objective.trim())
    && (value.schedule.kind !== 'weekly' || value.schedule.weekdays.length > 0);
  return <form className="bot-stack bot-form" onSubmit={e => {
    e.preventDefault();
    if (valid && !busy) save(value);
  }}>
    <div className="bot-row">
      <button type="button" className="btn ghost sm" disabled={busy} onClick={back}>
        <ArrowLeft size={15}/>{copy('返回', 'Back')}
      </button>
      <strong>{value.report ? copy('主动汇报', 'Scheduled report') : copy('例行任务', 'Routine')}</strong>
    </div>
    <label>{copy('名称', 'Name')}
      <input className="text-input" required value={value.name} autoFocus maxLength={64}
        placeholder={value.report ? copy('例如，每周项目简报', 'Weekly project brief') : copy('例如，每日检查待办', 'Daily review')}
        onChange={e => setValue({ ...value, name: e.target.value })} />
    </label>
    {value.report && <p>{copy('报告只根据本对话的任务记录汇总成果、未完成事项、阻塞和待办决定。不会调用工具。',
      'Reports summarize completed work, open tasks, blockers and decisions in this conversation. Tools stay off.')}</p>}
    <label>{value.report ? copy('汇报重点（可选）', 'Report focus (optional)') : copy('执行指令', 'Instructions')}
      <textarea className="text-area" rows={3} required={!value.report} maxLength={4096} value={value.objective}
        onChange={e => setValue({ ...value, objective: e.target.value })} /></label>
    <ScheduleFields value={value.schedule} report={value.report}
      change={schedule => setValue({ ...value, schedule })} />
    <label className="bot-check">
      <input type="checkbox" checked={value.enabled} onChange={e => setValue({ ...value, enabled: e.target.checked })} />
      {copy('保存后启用', 'Enable on save')}
    </label>
    <p>{copy('由当前 Host 执行，结果发到本对话。停机期间错过的任务将在重启后合并补跑一次。',
      'The current Host runs this and replies here. Missed occurrences run once when the Host restarts.')}</p>
    <div className="bot-row bot-routine-actions">
      <button type="button" className="btn ghost" disabled={busy} onClick={back}>{copy('取消', 'Cancel')}</button>
      <button type="submit" className="btn primary" disabled={!valid || busy}>{copy('保存', 'Save')}</button>
    </div>
  </form>;
}

function RunHistory({ item, sdk, history, inspect }: {
  item: BotRoutine; sdk: PluginUiSdk; history: BotTask[]; inspect: Props['inspect'];
}) {
  const copy = useCopy();
  const { locale } = useI18n();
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
    <summary>{copy('运行历史', 'Run history')}</summary>
    {sorted.map(task => {
      const active = live.has(task.task_id);
      const expanded = !active && selected === task.task_id;
      return <div key={task.task_id}>
        <button className="bot-entry bot-row" aria-expanded={active ? undefined : expanded}
          onClick={() => active ? inspect(task) : setSelected(expanded ? '' : task.task_id)}>
          <time>{new Date(task.created_at).toLocaleString(locale)}</time>
          <StateLabel state={task.state}/><ChevronRight size={14}/>
        </button>
        {expanded && <div className="bot-stack bot-run-detail">
          <strong className="bot-text">{task.objective}</strong>
          {task.state === 'failed' ? <FailureNotice compact failure={task.failure} />
            : task.result && <p className="bot-text">{task.result}</p>}
          <small>{copy('归档记录', 'Archived run')} · {task.tokens} tokens</small>
        </div>}
      </div>;
    })}
    {page.busy && <p>{copy('正在读取历史…', 'Loading runs…')}</p>}
    {page.error && <p role="alert">{page.error}</p>}
    {page.more && <button className="btn sm ghost" onClick={page.next} disabled={page.busy}>
      {page.error ? copy('重试', 'Retry') : copy('更早的记录', 'Older runs')}</button>}
    {!sorted.length && !page.busy && !page.error && <p>{copy('暂无运行记录', 'No runs yet')}</p>}
  </details>;
}

function RoutineCard({ item, history, edit, act, inspect, busy, sdk }: {
  item: BotRoutine; history: BotTask[]; edit: () => void; act: (action: BotRoutineAction) => void;
  inspect: Props['inspect']; busy: boolean; sdk: PluginUiSdk;
}) {
  const copy = useCopy();
  const { locale } = useI18n();
  const [confirm, setConfirm] = useState(false);
  const running = history.some(isActive);
  const next = item.next_run_at;
  const done = item.exhausted;
  return <section className="bot-routine-card bot-stack">
    <div className="bot-row">
      {item.report ? <ListChecks size={16}/> : <CalendarClock size={16}/>}
      <strong className="bot-cut">{item.name}</strong>
      <span className="pill">{copy(...labels[item.schedule.kind])}</span>
    </div>
    <p>{item.enabled && next
      ? copy('下次运行 ', 'Next run ') + nextLabel(item, locale)
      : done ? copy('已结束', 'Ended') : copy('已暂停', 'Paused')}</p>
    {item.last_error && <div className="bot-banner" role="status">{copy(
      '上次运行未完成。请查看运行历史和日程设置。', 'Last run incomplete. Check run history and schedule settings.')}</div>}
    <div className="bot-row bot-wrap">
      <button className="btn sm" disabled={busy || running} onClick={() => act('run')}>
        <Play size={13}/>{running ? copy('任务进行中', 'In progress') : copy('立即运行', 'Run now')}
      </button>
      {!done && <button className="btn ghost sm" disabled={busy} onClick={() => act(item.enabled ? 'pause' : 'resume')}>
        {item.enabled ? <Pause size={13}/> : <RotateCw size={13}/>}{item.enabled ? copy('暂停', 'Pause') : copy('恢复', 'Resume')}
      </button>}
      <button className="btn ghost sm" disabled={busy} onClick={edit}><PenLine size={13}/>{copy('编辑', 'Edit')}</button>
      <button className="btn ghost sm" disabled={busy} onClick={() => setConfirm(true)}><Trash2 size={13}/>{copy('移除', 'Remove')}</button>
    </div>
    {confirm && <div className="bot-row bot-wrap">
      <p>{copy('移除计划并保留已创建的任务？', 'Remove this schedule and keep existing tasks?')}</p>
      <button className="btn sm ghost" onClick={() => setConfirm(false)}>{copy('取消', 'Cancel')}</button>
      <button className="btn sm" disabled={busy} onClick={() => act('remove')}>{copy('确认移除', 'Confirm removal')}</button>
    </div>}
    <RunHistory item={item} history={history} sdk={sdk} inspect={inspect} />
  </section>;
}

export function Routines({ sdk, conversation, data, tasks, inspect, refresh }: Props) {
  const copy = useCopy();
  const { locale } = useI18n();
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<BotRoutine | null>(null);
  const [records, setRecords] = useState<BotRoutine[]>([]);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const http = useRef(sdk.routes);
  http.current = sdk.routes;
  const request = useRef(0);
  useEffect(() => {
    if (busy) return;
    const generation = ++request.current;
    const controller = new AbortController();
    void http.current.fetch<BotRoutine[]>('/routines', {signal: controller.signal, cache:'no-store'}).then(items => {
      if (generation === request.current && !controller.signal.aborted) setRecords(items);
    }).catch(e => {
      if (generation === request.current && !controller.signal.aborted) setError(errorText(e));
    });
    return () => controller.abort();
  }, [busy, open, data.revision]);
  const items = records.filter(r => r.conversation_id === conversation)
    .sort((a,b) => (a.next_run_at ?? Infinity) - (b.next_run_at ?? Infinity) || a.name.localeCompare(b.name));
  const enabled = items.filter(r => r.enabled);
  const next = enabled[0]?.next_run_at;
  const title = copy('例行任务', 'Routines');
  async function post(payload: BotRoutine | BotRoutineControl) {
    setBusy(true);
    setError('');
    ++request.current;
    try {
      const path = 'action' in payload ? '/routines/control' : '/routines/save';
      const item = await http.current.fetch<BotRoutine>(path, {method:'POST', body:JSON.stringify(payload)});
      setRecords(raw => [...raw.filter(r => r.id !== item.id), ...('action' in payload && payload.action === 'remove' ? [] : [item])]);
      setEditing(null);
      refresh();
    } catch (e) { setError(errorText(e)); }
    finally { setBusy(false); }
  }
  function close() { if (!busy) { setOpen(false); setEditing(null); setError(''); } }
  return <>
    <button className="bot-entry bot-routine-preview" onClick={() => setOpen(true)}>
      <span className="bot-row"><CalendarClock size={15}/><strong>{title}</strong>
        {enabled.length > 0 && <span className="count-badge">{enabled.length}</span>}<ChevronRight size={14}/>
      </span>
      <span className="bot-cut">{next ? enabled[0].name + ' · ' + nextLabel(enabled[0], locale)
        : items.length ? copy('查看计划和历史', 'Schedules and history') + ' · ' + items.length : copy('创建任务或主动汇报', 'Schedule a task or report')}</span>
    </button>
    {open && <Modal title={title} close={close}>
      {error && <div className="bot-banner" role="alert">{error}</div>}
      {editing ? <RoutineEditor initial={editing} busy={busy} back={() => {setEditing(null); setError('');}}
        save={item => void post(item)} /> : <div className="bot-stack bot-form">
        <div className="bot-row bot-wrap">
          <button className="btn primary sm" disabled={busy} onClick={() => setEditing(draft(conversation, false))}>
            <CalendarPlus size={15}/>{copy('新建例行任务', 'New routine')}</button>
          <button className="btn sm" disabled={busy} onClick={() => setEditing(draft(conversation, true))}>
            <ListChecks size={15}/>{copy('新建主动汇报', 'New report')}</button>
        </div>
        {!items.length && <div className="bot-empty"><CalendarClock size={25}/>
          {copy('安排定期工作，或让 Bot 每天、每周主动汇报。', 'Schedule work or ask this Bot for a daily or weekly report.')}</div>}
        {items.map(item => <RoutineCard key={item.id} item={item} busy={busy} edit={() => setEditing(item)}
          sdk={sdk} history={tasks.filter(t => t.routine_id === item.id && t.conversation_id === conversation)}
          act={action => void post({ id: item.id, version: item.version, action })}
          inspect={task => { close(); inspect(task); }} />)}
      </div>}
    </Modal>}
  </>;
}
