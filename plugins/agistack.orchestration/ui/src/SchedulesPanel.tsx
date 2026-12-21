import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Briefcase, CalendarClock, Plus, RefreshCw, Target, Trash2 } from 'lucide-react';
import { SlotHost, useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { ScheduleDto } from '@agistack/orchestration-contracts/generated/ScheduleDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { translateOrchestration, type OrchestrationI18nKey } from './locale';

type ScheduleKind = 'after' | 'at' | 'every' | 'daily' | 'weekly' | 'cron' | 'rrule';
type OrchestrationTab = 'schedules' | 'jobs' | 'goals';

interface BackgroundJobItem {
  id?: string;
  job_id?: string;
  name?: string;
  title?: string;
  status?: string;
  updated_at_ms?: number;
}

interface SessionGoalItem {
  summary?: string;
  goal?: string;
  status?: string;
  updated_at_ms?: number;
}

const DEFAULT_SPEC_BY_KIND: Readonly<Record<ScheduleKind, string>> = {
  after: '60',
  at: '2027-01-01T09:00:00Z',
  every: '300',
  daily: '09:00',
  weekly: '1,3,5@09:00',
  cron: '0 9 * * 1-5',
  rrule: 'WEEKLY@09:00',
};

const SCHEDULE_KINDS: readonly ScheduleKind[] = [
  'after',
  'at',
  'every',
  'daily',
  'weekly',
  'cron',
  'rrule',
];

function buildSchedulePayload(
  title: string,
  kind: ScheduleKind,
  specValue: string,
  timeZone: string,
): Record<string, unknown> {
  const tz = timeZone.trim() || 'UTC';
  if (kind === 'every') {
    return {
      scope_id: 'default',
      title,
      kind,
      interval_secs: Math.max(60, Number(specValue) || 300),
    };
  }
  if (kind === 'after') {
    return {
      scope_id: 'default',
      title,
      kind,
      after_seconds: Math.max(1, Number(specValue) || 60),
    };
  }
  if (kind === 'daily') {
    return {
      scope_id: 'default',
      title,
      kind,
      timezone: tz,
      time: specValue.trim() || '09:00',
    };
  }
  if (kind === 'cron') {
    return {
      scope_id: 'default',
      title,
      kind,
      timezone: tz,
      expression: specValue.trim() || '0 9 * * 1-5',
    };
  }
  if (kind === 'at') {
    return {
      scope_id: 'default',
      title,
      prompt: title,
      spec: {
        kind: 'at',
        timestamp_utc: specValue.trim() || DEFAULT_SPEC_BY_KIND.at,
      },
    };
  }
  if (kind === 'weekly') {
    const [daysRaw, timeRaw] = specValue.split('@');
    const weekdays = (daysRaw || '1,3,5')
      .split(',')
      .map((s) => Number(s.trim()))
      .filter((n) => Number.isInteger(n) && n >= 1 && n <= 7);
    return {
      scope_id: 'default',
      title,
      prompt: title,
      spec: {
        kind: 'weekly',
        time: (timeRaw || '09:00').trim(),
        time_zone: tz,
        weekdays: weekdays.length > 0 ? weekdays : [1],
      },
    };
  }
  const [freqRaw, timeRaw] = specValue.split('@');
  const freqLower = (freqRaw || 'weekly').trim().toLowerCase();
  const freq = freqLower === 'daily' || freqLower === 'monthly' ? freqLower : 'weekly';
  return {
    scope_id: 'default',
    title,
    prompt: title,
    spec: {
      kind: 'rrule',
      freq,
      interval: 1,
      time: (timeRaw || '09:00').trim(),
      time_zone: tz,
    },
  };
}

export function SchedulesPanel({ sdk, children }: {
  sdk: PluginUiSdk;
  children?: React.ReactNode;
}) {
  const { routes } = sdk;
  const { t, locale } = useI18n();
  const { sessionId } = usePluginScope(sdk);
  const tr = (key: OrchestrationI18nKey, params?: Record<string, string | number>) =>
    translateOrchestration(key, locale, t, params);
  const generation = useRef(0);

  const [tab, setTab] = useState<OrchestrationTab>('schedules');
  const [schedules, setSchedules] = useState<ScheduleDto[]>([]);
  const [jobs, setJobs] = useState<BackgroundJobItem[]>([]);
  const [goal, setGoal] = useState<SessionGoalItem | null>(null);
  const [loadingAux, setLoadingAux] = useState(false);
  const [title, setTitle] = useState('');
  const [kind, setKind] = useState<ScheduleKind>('every');
  const [specValue, setSpecValue] = useState(DEFAULT_SPEC_BY_KIND.every);
  const [timeZone, setTimeZone] = useState('UTC');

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

  const loadJobs = useCallback(async () => {
    setLoadingAux(true);
    setError(null);
    try {
      const qs = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : '';
      const rows = await routes.fetch<BackgroundJobItem[]>(`/jobs${qs}`);
      setJobs(Array.isArray(rows) ? rows : []);
    } catch (err) {
      setError(String(err));
    } finally {
      setLoadingAux(false);
    }
  }, [routes, sessionId]);

  const loadGoal = useCallback(async () => {
    if (!sessionId) {
      setGoal(null);
      return;
    }
    setLoadingAux(true);
    setError(null);
    try {
      const data = await routes.fetch<SessionGoalItem | null>(
        `/goals/${encodeURIComponent(sessionId)}`,
      );
      setGoal(data ?? null);
    } catch (err) {
      setGoal(null);
      setError(String(err));
    } finally {
      setLoadingAux(false);
    }
  }, [routes, sessionId]);

  useEffect(() => {
    void load();
    return () => { generation.current++; };
  }, [load]);

  const selectTab = (next: OrchestrationTab): void => {
    setTab(next);
    if (next === 'jobs') void loadJobs();
    if (next === 'goals') void loadGoal();
  };

  const handleCreate = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!title.trim()) return;
    try {
      const payload = buildSchedulePayload(title.trim(), kind, specValue, timeZone);
      await routes.fetch<ScheduleDto>('/schedules', {
        method: 'POST',
        body: JSON.stringify(payload),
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
        <div role="alert">
          <span className="pill err">{error}</span>
        </div>
      )}

      <div className="segmented-control" role="tablist">
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'schedules'}
          className={tab === 'schedules' ? 'active' : ''}
          onClick={() => selectTab('schedules')}
        >
          <CalendarClock size={13} />
          {tr('orchestration.tab.schedules')}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'jobs'}
          className={tab === 'jobs' ? 'active' : ''}
          onClick={() => selectTab('jobs')}
        >
          <Briefcase size={13} />
          {tr('orchestration.tab.jobs')}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === 'goals'}
          className={tab === 'goals' ? 'active' : ''}
          onClick={() => selectTab('goals')}
        >
          <Target size={13} />
          {tr('orchestration.tab.goals')}
        </button>
      </div>

      {tab === 'schedules' && (
        <>
          <section className="card">
            <div className="card-title">
              <span className="card-title-left">
                <CalendarClock size={15} />
                {tr('orchestration.newSchedule')}
              </span>
              <span className="mono" style={{ color: 'var(--text-muted)', fontSize: 11.5 }}>
                {tr('orchestration.summary', {
                  total: schedules.length,
                  active: activeScheduleCount,
                })}
              </span>
            </div>
            <form
              onSubmit={(e) => void handleCreate(e)}
              style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}
            >
              <input
                className="text-input"
                style={{ flex: 2, minWidth: 180 }}
                placeholder={tr('orchestration.titlePlaceholder')}
                value={title}
                onChange={(e) => setTitle(e.target.value)}
              />
              <select
                className="select-input"
                aria-label={tr('orchestration.kindLabel')}
                value={kind}
                onChange={(e) => {
                  const next = e.target.value as ScheduleKind;
                  setKind(next);
                  setSpecValue(DEFAULT_SPEC_BY_KIND[next]);
                }}
              >
                {SCHEDULE_KINDS.map((k) => (
                  <option key={k} value={k}>
                    {tr(`orchestration.kind.${k}` as OrchestrationI18nKey)}
                  </option>
                ))}
              </select>
              <input
                className="text-input mono"
                style={{ flex: 1, minWidth: 140 }}
                value={specValue}
                onChange={(e) => setSpecValue(e.target.value)}
              />
              {(kind === 'daily' || kind === 'weekly' || kind === 'cron' || kind === 'rrule') && (
                <input
                  className="text-input mono"
                  style={{ width: 130 }}
                  placeholder={tr('orchestration.timezonePlaceholder')}
                  value={timeZone}
                  onChange={(e) => setTimeZone(e.target.value)}
                />
              )}
              <button type="submit" className="btn primary">
                <Plus size={14} />
                {tr('orchestration.create')}
              </button>
            </form>
          </section>

          {schedules.length === 0 ? (
            <div className="empty-state">{tr('orchestration.emptySchedules')}</div>
          ) : (
            <div className="panel-grid-3">
              {schedules.map((s) => (
                <article key={s.id} className="card">
                  <div className="card-title">
                    <span>{s.title}</span>
                    <span className={s.active ? 'pill ok' : 'pill'}>
                      {s.active ? tr('orchestration.active') : tr('orchestration.paused')}
                    </span>
                  </div>
                  <div className="schedule-kv">
                    <div className="schedule-kv-row">
                      <span style={{ color: 'var(--text-muted)' }}>
                        {tr('orchestration.kindLabel')}
                      </span>
                      <span style={{ color: 'var(--text-primary)' }}>{s.kind}</span>
                    </div>
                    <div className="schedule-kv-row">
                      <span style={{ color: 'var(--text-muted)' }}>
                        {tr('orchestration.nextFireLabel')}
                      </span>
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
                      {tr('orchestration.cancel')}
                    </button>
                  </div>
                </article>
              ))}
            </div>
          )}
        </>
      )}

      {tab === 'jobs' && (
        <section className="card">
          <div className="card-title">
            <span className="card-title-left">
              <Briefcase size={15} />
              {tr('orchestration.jobsTitle')}
            </span>
            <button
              type="button"
              className="btn sm"
              disabled={loadingAux}
              onClick={() => void loadJobs()}
            >
              <RefreshCw size={12} />
              {loadingAux ? tr('orchestration.loading') : tr('orchestration.jobsRefresh')}
            </button>
          </div>
          {jobs.length === 0 ? (
            <div className="empty-state">{tr('orchestration.jobsEmpty')}</div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              {jobs.map((job, idx) => (
                <div key={job.id ?? job.job_id ?? idx} className="schedule-kv-row">
                  <span className="mono">{job.title ?? job.name ?? job.id ?? job.job_id}</span>
                  <span className="pill">{job.status ?? 'running'}</span>
                </div>
              ))}
            </div>
          )}
        </section>
      )}

      {tab === 'goals' && (
        <section className="card">
          <div className="card-title">
            <span className="card-title-left">
              <Target size={15} />
              {tr('orchestration.goalsTitle')}
            </span>
            {sessionId && (
              <button
                type="button"
                className="btn sm"
                disabled={loadingAux}
                onClick={() => void loadGoal()}
              >
                <RefreshCw size={12} />
                {loadingAux ? tr('orchestration.loading') : tr('orchestration.goalsRefresh')}
              </button>
            )}
          </div>
          {!sessionId ? (
            <div className="empty-state">{tr('orchestration.goalsNoSession')}</div>
          ) : !goal || (!goal.summary && !goal.goal) ? (
            <div className="empty-state">{tr('orchestration.goalsEmpty')}</div>
          ) : (
            <div className="schedule-kv">
              <p style={{ margin: 0, color: 'var(--text-primary)' }}>
                {goal.summary ?? goal.goal}
              </p>
              {goal.status && <span className="pill ok">{goal.status}</span>}
            </div>
          )}
        </section>
      )}

      <SlotHost name="orchestration.workflows" props={{ sessionId }} />
      {children}
    </div>
  );
}
