import { createContext, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { createSessionContext, usePluginScope, type ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';
import type { JobIssueDto } from '@agistack/orchestration-contracts/generated/JobIssueDto';
import type { ScheduleDeliveryNoticeDto } from '@agistack/orchestration-contracts/generated/ScheduleDeliveryNoticeDto';

const viewId = 'agistack.orchestration:schedules';
type Source = 'job-failed' | 'schedule-unconfirmed';
type Row = { key: string; time: number; failed?: boolean };
type Snapshot = { path: string; rows: Row[]; unavailable: boolean };
type Report = { rows: Row[]; unavailable: boolean; refresh: () => void; focused: number; clearFocus: () => void };
type Context = { jobs: Report; deliveries: Report };
const Local = createContext<Context | null>(null);
const session = createSessionContext<Context>();

function description(id: Source, count: number, zh: boolean, failed: number) {
  if (id === 'job-failed') return zh ? `${count} 项后台任务失败`
    : `${count} background ${count === 1 ? 'job' : 'jobs'} failed`;
  if (failed === count) return zh ? `${count} 次调度失败` :
    `${count} schedule ${count === 1 ? 'delivery' : 'deliveries'} failed`;
  if (failed) return zh ? `${failed} 次调度失败，${count - failed} 次待核实` :
    `Schedule deliveries · ${failed} failed, ${count - failed} unconfirmed`;
  return zh ? `${count} 次调度结果待核实` :
    `${count} unconfirmed schedule ${count === 1 ? 'delivery' : 'deliveries'}`;
}

function useReport({ sdk, hostRuntime }: ClientPluginProviderProps, id: Source, zh: boolean, sid?: string | null): Report {
  const path = id === 'schedule-unconfirmed' ? '/schedules?unconfirmed=1&view=attention' :
    sid ? '/jobs?' + new URLSearchParams({ session_id: sid, view: 'attention' }) : '';
  const [data, setData] = useState<Snapshot>();
  const [focused, focus] = useState(0);
  const onReconnect = hostRuntime.onReconnect;
  const check = useMemo(() => {
    let pending: AbortController | undefined;
    let denied = false;
    async function refresh() {
      if (!path || !sdk.ui.publishNotice) return;
      const principal = sdk.auth.getPrincipal();
      if (principal && !principal.permissions.some(p => p === '*' || p === 'agistack.orchestration:*' || p === 'agistack.orchestration:read')) {
        denied = true;
        pending?.abort();
        setData(undefined);
        return;
      }
      const current = () => !sid || sdk.scope.getSnapshot().sessionId === sid;
      if (!current()) return;
      pending?.abort();
      pending = new AbortController();
      const { signal } = pending;
      try {
        const rows: Row[] = sid
          ? (await sdk.routes.fetch<JobIssueDto[]>(path, { signal }))
            .filter(j => j.session_id === sid && j.status === 'failed')
            .map(j => ({ key: j.job_id, time: j.created_at_ms }))
          : (await sdk.routes.fetch<ScheduleDeliveryNoticeDto[]>(path, { signal }))
            .map(d => ({ key: JSON.stringify([d.schedule_id, d.session_id, d.due_ms]), time: d.due_ms, failed: d.failed }));
        if (!current() || signal.aborted) return;
        denied = false;
        setData({ path, rows, unavailable: false });
        return rows.length;
      } catch (error) {
        if (!current() || signal.aborted) return;
        if ([401, 403, 404, 409].includes((error as { status?: number })?.status ?? 0)) {
          // Legacy schedules are visible to administrators only.
          denied = true;
          setData(undefined);
        } else {
          setData(prev => ({ path, rows: prev?.path === path ? prev.rows : [], unavailable: true }));
        }
      } finally {
        if (!signal.aborted) pending = undefined;
      }
    }
    return { refresh, poll: () => { if (!denied && !pending) void refresh(); }, cancel: () => pending?.abort() };
  }, [sdk, path, sid]);

  useEffect(() => {
    setData(undefined);
    focus(0);
    void check.refresh();
    const off = onReconnect?.(check.refresh);
    const timer = path ? setInterval(check.poll, 30000) : undefined;
    return () => {
      check.cancel();
      clearInterval(timer);
      off?.();
      sdk.ui.withdrawNotice?.(id, 'removed');
    };
  }, [sdk, check, id, path, onReconnect]);

  const snapshot = data?.path === path ? data : undefined;
  const count = snapshot?.rows.length;
  const failed = snapshot?.rows.filter(r => r.failed).length ?? 0;
  const unavailable = !!snapshot?.unavailable;
  useEffect(() => {
    if (!count) {
      sdk.ui.withdrawNotice?.(id, count === 0 && !unavailable ? 'resolved' : 'removed');
      return;
    }
    let active = true;
    const jobs = id === 'job-failed';
    const detail = jobs ? zh ? '检查当前会话中的执行记录。' : 'Check the execution record in this session.'
      : failed === count ? zh ? '检查调度执行记录。' : 'Check the schedule execution record.'
        : zh ? '请先核实执行结果，避免重复执行。' : 'Verify the outcome before starting another run.';
    sdk.ui.publishNotice?.({
      id, viewId, sessionId: sid ?? undefined, suppressWhenVisible: true,
      title: description(id, count, zh, failed),
      detail,
      action: { id: 'open_record',
        label: jobs ? zh ? '查看任务' : 'View jobs' : zh ? '查看调度' : 'View schedules',
        run: async () => {
          if (!active || !await check.refresh() || !active) return;
          focus(n => n + 1);
          sdk.ui.navigate(viewId);
        },
      },
    });
    return () => { active = false; };
  }, [sdk, check, id, sid, count, unavailable, zh, failed]);
  return useMemo(() => ({ rows: snapshot?.rows ?? [], unavailable, focused, refresh: check.refresh, clearFocus: () => focus(0) }), [snapshot, unavailable, focused, check]);
}

export function SchedulesProvider(props: ClientPluginProviderProps) {
  const { locale, sessionId } = usePluginScope(props.sdk);
  const zh = locale.startsWith('zh');
  const jobs = useReport(props, 'job-failed', zh, sessionId);
  const deliveries = useReport(props, 'schedule-unconfirmed', zh);
  const value = useMemo(() => ({ jobs, deliveries }), [jobs, deliveries]);
  return <Local.Provider value={value}><session.Publish value={value} />{props.children}</Local.Provider>;
}

function ReportSection({ id, report, zh }: { id: Source; report: Report; zh: boolean }) {
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (report.focused) {
      ref.current?.focus();
      report.clearFocus();
    }
  }, [report.focused]);
  if (!report.rows.length && !report.unavailable) return null;
  const jobs = id === 'job-failed';
  return <section className="card" tabIndex={-1} ref={ref}>
    <div className="card-title">
      <span role="status">{report.unavailable
        ? jobs ? zh ? '暂时无法检查后台任务。' : 'Could not check background jobs.'
          : zh ? '暂时无法检查调度状态。' : 'Could not check schedule deliveries.'
        : description(id, report.rows.length, zh, report.rows.filter(r => r.failed).length)}</span>
      <button type="button" className="btn sm" onClick={report.refresh}>{zh ? '重新检查' : 'Check again'}</button>
    </div>
    {report.rows.length > 0 && <>
      <span className="card-subtitle">{jobs
        ? zh ? '请对照当前会话的执行记录检查任务。' : 'Check these jobs in the current session’s execution record.'
        : zh ? '请先核实执行记录和实际变更，避免重复执行。' : 'Verify the execution record and its effects before running again.'}</span>
      <div className="schedule-kv schedule-issues">
        {report.rows.map(({ key, time, failed }, index) => <div key={key} className="schedule-kv-row">
          <span>{jobs ? zh ? '任务' : 'Job' : zh ? '调度' : 'Delivery'} {index + 1}</span>
          {!jobs && <span>{failed ? zh ? '失败' : 'Failed' : zh ? '待核实' : 'Unconfirmed'}</span>}
          <span>{new Date(time).toLocaleString(zh ? 'zh-CN' : 'en')}</span>
        </div>)}
      </div>
    </>}
  </section>;
}

export function ScheduleIssues({ zh }: { zh: boolean }) {
  const local = useContext(Local);
  const published = session.useValue();
  const reports = local ?? published;
  return reports ? <>
    <ReportSection id="job-failed" report={reports.jobs} zh={zh} />
    <ReportSection id="schedule-unconfirmed" report={reports.deliveries} zh={zh} />
  </> : null;
}
