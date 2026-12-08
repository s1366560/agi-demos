import React, { useCallback, useEffect, useState } from 'react';
import { CalendarClock, Plus, Trash2 } from 'lucide-react';

import { apiClient } from '@/services/apiClient';

import type { ScheduleDto } from '@/generated/ScheduleDto';

export function SchedulesPanel(): React.JSX.Element {
  const [schedules, setSchedules] = useState<ScheduleDto[]>([]);
  const [title, setTitle] = useState('');
  const [kind, setKind] = useState<'every' | 'daily' | 'cron'>('every');
  const [specValue, setSpecValue] = useState('300');
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setError(null);
      setSchedules(await apiClient.listSchedules('default'));
    } catch (err) {
      setError(String(err));
    }
  }, []);

  useEffect(() => {
    void load();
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
      } else if (kind === 'daily') {
        payload.time = specValue || '09:00';
      } else {
        payload.expression = specValue || '0 9 * * 1-5';
      }
      await apiClient.createSchedule(payload, 'default');
      setTitle('');
      await load();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleCancel = async (id: string): Promise<void> => {
    try {
      await apiClient.cancelSchedule(id, 'default');
      await load();
    } catch (err) {
      setError(String(err));
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      {error && <div className="pill err">{error}</div>}

      <div className="card">
        <div className="card-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <CalendarClock size={15} />
            New Civil-Time Schedule
          </span>
        </div>
        <form onSubmit={(e) => void handleCreate(e)} style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <input
            className="text-input"
            style={{ flex: 2, minWidth: 180 }}
            placeholder="Schedule title"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
          />
          <select
            className="select-input"
            value={kind}
            onChange={(e) => {
              const next = e.target.value as 'every' | 'daily' | 'cron';
              setKind(next);
              setSpecValue(
                next === 'every' ? '300' : next === 'daily' ? '09:00' : '0 9 * * 1-5',
              );
            }}
          >
            <option value="every">Every (seconds)</option>
            <option value="daily">Daily (HH:MM)</option>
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
      </div>

      <div className="panel-grid">
        {schedules.length === 0 ? (
          <div className="empty-state">No active schedules registered.</div>
        ) : (
          schedules.map((s) => (
            <div key={s.id} className="card">
              <div className="card-title">
                <span>{s.title}</span>
                <span className={s.active ? 'pill ok' : 'pill'}>{s.active ? 'active' : 'paused'}</span>
              </div>
              <div className="mono" style={{ color: 'var(--text-secondary)', fontSize: 12 }}>
                kind: {s.kind}
                {s.next_fire_at_ms !== null
                  ? ` · next: ${new Date(s.next_fire_at_ms).toLocaleString()}`
                  : ''}
              </div>
              <div>
                <button
                  type="button"
                  className="btn danger"
                  onClick={() => void handleCancel(s.id)}
                >
                  <Trash2 size={13} />
                  Cancel
                </button>
              </div>
            </div>
          ))
        )}
      </div>
    </div>
  );
}
