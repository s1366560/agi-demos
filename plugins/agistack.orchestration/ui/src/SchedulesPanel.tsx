import React, { useCallback, useEffect, useRef, useState } from 'react';
import { OccurrenceReview } from './OccurrenceReview';
import { CalendarClock, Plus, Trash2 } from 'lucide-react';
import type { ScheduleDto } from '@agistack/orchestration-contracts/generated/ScheduleDto';
import { ScheduleIssues } from './SchedulesProvider';
import { usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';

type ScheduleKind = 'every' | 'daily' | 'weekdays' | 'cron';

export function SchedulesPanel({ sdk, children }: {
  sdk: PluginUiSdk;
  children?: React.ReactNode;
}) {
  const { routes } = sdk;
  const { locale } = usePluginScope(sdk);
  const zh = locale.startsWith('zh');
  const scope = sdk.auth.getPrincipal()?.tenant_id || 'default';
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<'load' | 'unknown' | 'created' | 'cancelled' | 'unchanged' | null>(null);
  const locked = busy || feedback === 'unknown' || feedback === 'load';
  const generation = useRef(0);

  const [schedules, setSchedules] = useState<ScheduleDto[]>([]);
  const [title, setTitle] = useState('');
  const [kind, setKind] = useState<ScheduleKind>('every');
  const [specValue, setSpecValue] = useState('300');

  const load = useCallback(async (result: 'created' | 'cancelled' | 'unchanged' | null = null) => {
    const ticket = ++generation.current;
    try {
      const scheds = await routes.fetch<ScheduleDto[]>('/schedules?scope=' + encodeURIComponent(scope));
      if (ticket !== generation.current) return;
      setSchedules(scheds);
      setFeedback(result);
    } catch (error) {
      if (ticket !== generation.current) return;
      if ([401, 403, 404].includes((error as { status?: number })?.status ?? 0)) setSchedules([]);
      setFeedback('load');
    } finally {
      if (ticket === generation.current) setBusy(false);
    }
  }, [routes, scope]);

  useEffect(() => {
    setSchedules([]);
    setTitle('');
    setFeedback(null);
    setBusy(false);
    void load();
    return () => { generation.current++; };
  }, [load]);

  const handleCreate = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (locked || !title.trim()) return;
    const ticket = ++generation.current;
    setBusy(true);
    setFeedback(null);
    try {
      const payload: Record<string, unknown> = {
        title: title.trim(),
        kind,
      };
      if (kind === 'every') {
        payload.interval_secs = Math.max(60, Number(specValue) || 300);
      } else if (kind === 'daily' || kind === 'weekdays') {
        payload.time = specValue || '09:00';
      } else {
        payload.expression = specValue || '0 9 * * 1-5';
      }
      await routes.fetch<ScheduleDto>('/schedules', {
        method: 'POST',
        body: JSON.stringify({ scope_id: scope, ...payload }),
      });
      if (ticket !== generation.current) return;
      setTitle('');
      await load('created');
    } catch {
      if (ticket !== generation.current) return;
      setFeedback('unknown');
      setBusy(false);
    }
  };

  const handleCancel = async (id: string): Promise<void> => {
    if (locked) return;
    const ticket = ++generation.current;
    setBusy(true);
    setFeedback(null);
    try {
      const result = await routes.fetch<{ cancelled: boolean }>(`/schedules/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      });
      if (ticket !== generation.current) return;
      await load(result.cancelled ? 'cancelled' : 'unchanged');
    } catch {
      if (ticket !== generation.current) return;
      setFeedback('unknown');
      setBusy(false);
    }
  };

  const activeScheduleCount = schedules.filter((s) => s.active).length;

  return (
    <div className="panel-stack">
      <ScheduleIssues zh={zh} />
      {feedback && <div className="card-title">
        <span role="status">{{
          load: zh ? '无法读取调度列表。' : 'Could not load schedules.',
          unknown: zh ? '操作结果待核实，请先检查调度列表。' : 'The change was not confirmed. Check schedules before trying again.',
          created: zh ? '已创建调度。' : 'Schedule created.',
          cancelled: zh ? '已取消调度。' : 'Schedule cancelled.',
          unchanged: zh ? '该调度已不再生效。' : 'This schedule is no longer active.',
        }[feedback]}</span>
        {locked && <button type="button" className="btn sm" disabled={busy}
          onClick={() => { setBusy(true); void load(); }}>{zh ? '检查调度列表' : 'Check schedules'}</button>}
      </div>}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <CalendarClock size={15} />
            {zh ? '新建定时调度' : 'New Civil-Time Schedule'}
          </span>
          <span className="mono" style={{ color: 'var(--text-muted)', fontSize: 11.5 }}>
            {schedules.length} {zh ? '项调度' : 'registered'} · {activeScheduleCount} {zh ? '项启用' : 'active'}
          </span>
        </div>
        <form
          onSubmit={(e) => void handleCreate(e)}
          style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}
        >
          <input
            className="text-input"
            style={{ flex: 2, minWidth: 180 }}
            disabled={busy}
            aria-label={zh ? '调度名称' : 'Schedule title'}
            placeholder={zh ? '调度名称（例如每晚性能测试）' : 'Schedule title (e.g. Nightly Cargo Benchmark)'}
            value={title}
            onChange={(e) => setTitle(e.target.value)}
          />
          <select
            className="select-input"
            aria-label={zh ? '调度类型' : 'Schedule type'} disabled={busy}
            value={kind}
            onChange={(e) => {
              const next = e.target.value as ScheduleKind;
              setKind(next);
              setSpecValue(
                next === 'every' ? '300' : next === 'cron' ? '0 9 * * 1-5' : '09:00',
              );
            }}
          >
            <option value="every">{zh ? '每隔（秒）' : 'Every (seconds)'}</option>
            <option value="daily">{zh ? '每天（时:分）' : 'Daily (HH:MM)'}</option>
            <option value="weekdays">{zh ? '工作日（UTC）' : 'Weekdays (UTC)'}</option>
            <option value="cron">{zh ? 'Cron（5 个字段）' : 'Cron (5-field)'}</option>
          </select>
          <input
            className="text-input mono"
            style={{ flex: 1, minWidth: 140 }}
            value={specValue} disabled={busy} aria-label={zh ? '调度时间或间隔' : 'Schedule time or interval'}
            onChange={(e) => setSpecValue(e.target.value)}
          />
          <button type="submit" className="btn primary" disabled={locked}>
            <Plus size={14} />
            {zh ? '创建' : 'Create'}
          </button>
        </form>
      </section>

      <OccurrenceReview sdk={sdk} />
      {schedules.length === 0 ? (
        <div className="empty-state">{zh ? '暂无调度。' : 'No active schedules registered.'}</div>
      ) : (
        <div className="panel-grid-3">
          {schedules.map((s) => (
            <article key={s.id} className="card">
              <div className="card-title">
                <span>{s.title}</span>
                <span className={s.active ? 'pill ok' : 'pill'}>
                  {s.active ? zh ? '启用' : 'active' : zh ? '暂停' : 'paused'}
                </span>
              </div>
              <div className="schedule-kv">
                <div className="schedule-kv-row">
                  <span style={{ color: 'var(--text-muted)' }}>{zh ? '类型' : 'kind'}</span>
                  <span style={{ color: 'var(--text-primary)' }}>{s.kind}</span>
                </div>
                <div className="schedule-kv-row">
                  <span style={{ color: 'var(--text-muted)' }}>{zh ? '下次执行' : 'next fire'}</span>
                  <span style={{ color: 'var(--text-primary)' }}>
                    {s.next_fire_at_ms !== null
                      ? new Date(s.next_fire_at_ms).toLocaleString()
                      : '-'}
                  </span>
                </div>
              </div>
              <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                <button
                  type="button"
                  className="btn sm danger" disabled={locked}
                  onClick={() => void handleCancel(s.id)}
                >
                  <Trash2 size={12} />
                  {zh ? '取消' : 'Cancel'}
                </button>
              </div>
            </article>
          ))}
        </div>
      )}

      {children}
    </div>
  );
}
