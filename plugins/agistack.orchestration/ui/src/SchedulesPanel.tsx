import React, { useCallback, useEffect, useRef, useState } from 'react';
import { OccurrenceReview } from './OccurrenceReview';
import { CalendarClock, Plus, Trash2 } from 'lucide-react';
import type { ScheduleDto } from '@agistack/orchestration-contracts/generated/ScheduleDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

type ScheduleKind = 'every' | 'daily' | 'weekdays' | 'cron';

export function SchedulesPanel({ sdk, children }: {
  sdk: PluginUiSdk;
  children?: React.ReactNode;
}) {
  const { routes } = sdk;
  const generation = useRef(0);

  const [schedules, setSchedules] = useState<ScheduleDto[]>([]);
  const [title, setTitle] = useState('');
  const [kind, setKind] = useState<ScheduleKind>('every');
  const [specValue, setSpecValue] = useState('300');

  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    const ticket = ++generation.current;
    try {
      setError(null);
      const scheds = await routes.fetch<ScheduleDto[]>('/schedules?scope=default');
      if (ticket !== generation.current) return;
      setSchedules(scheds);
    } catch (err) {
      if (ticket === generation.current) setError(String(err));
    }
  }, [routes]);

  useEffect(() => {
    void load();
    return () => { generation.current++; };
  }, [load]);

  const handleCreate = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!title.trim()) return;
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
        body: JSON.stringify({ scope_id: 'default', ...payload }),
      });
      setTitle('');
      await load();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleCancel = async (id: string): Promise<void> => {
    try {
      await routes.fetch<{ cancelled: boolean }>(`/schedules/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      });
      await load();
    } catch (err) {
      setError(String(err));
    }
  };

  const activeScheduleCount = schedules.filter((s) => s.active).length;

  return (
    <div className="panel-stack">
      {error && (
        <div>
          <span className="pill err">{error}</span>
        </div>
      )}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <CalendarClock size={15} />
            New Civil-Time Schedule
          </span>
          <span className="mono" style={{ color: 'var(--text-muted)', fontSize: 11.5 }}>
            {schedules.length} registered · {activeScheduleCount} active
          </span>
        </div>
        <form
          onSubmit={(e) => void handleCreate(e)}
          style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}
        >
          <input
            className="text-input"
            style={{ flex: 2, minWidth: 180 }}
            placeholder="Schedule title (e.g. Nightly Cargo Benchmark)"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
          />
          <select
            className="select-input"
            value={kind}
            onChange={(e) => {
              const next = e.target.value as ScheduleKind;
              setKind(next);
              setSpecValue(
                next === 'every' ? '300' : next === 'cron' ? '0 9 * * 1-5' : '09:00',
              );
            }}
          >
            <option value="every">Every (seconds)</option>
            <option value="daily">Daily (HH:MM)</option>
            <option value="weekdays">Weekdays (UTC)</option>
            <option value="cron">Cron (5-field)</option>
          </select>
          <input
            className="text-input mono"
            style={{ flex: 1, minWidth: 140 }}
            value={specValue}
            onChange={(e) => setSpecValue(e.target.value)}
          />
          <button type="submit" className="btn primary">
            <Plus size={14} />
            Create
          </button>
        </form>
      </section>

      <OccurrenceReview sdk={sdk} />
      {schedules.length === 0 ? (
        <div className="empty-state">No active schedules registered.</div>
      ) : (
        <div className="panel-grid-3">
          {schedules.map((s) => (
            <article key={s.id} className="card">
              <div className="card-title">
                <span>{s.title}</span>
                <span className={s.active ? 'pill ok' : 'pill'}>
                  {s.active ? 'active' : 'paused'}
                </span>
              </div>
              <div className="schedule-kv">
                <div className="schedule-kv-row">
                  <span style={{ color: 'var(--text-muted)' }}>kind</span>
                  <span style={{ color: 'var(--text-primary)' }}>{s.kind}</span>
                </div>
                <div className="schedule-kv-row">
                  <span style={{ color: 'var(--text-muted)' }}>next fire</span>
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
                  className="btn sm danger"
                  onClick={() => void handleCancel(s.id)}
                >
                  <Trash2 size={12} />
                  Cancel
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
