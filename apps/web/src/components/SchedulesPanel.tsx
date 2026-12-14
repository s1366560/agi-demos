import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { CalendarClock, Play, Plus, Trash2, Workflow } from 'lucide-react';

import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { useWorkflowRoutes } from '@/plugins/workflows/WorkflowProvider';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { PLUGIN_IDS } from '@/services/httpBase';

import type { RegisterWorkflowRequest } from '@/generated/RegisterWorkflowRequest';
import type { RunWorkflowRequest } from '@/generated/RunWorkflowRequest';
import type { ScheduleDto } from '@/generated/ScheduleDto';
import type { WorkflowRunDto } from '@/generated/WorkflowRunDto';
import type { WorkflowSummaryDto } from '@/generated/WorkflowSummaryDto';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

export function SchedulesPanel({ sdk }: { sdk?: PluginUiSdk } = {}): React.JSX.Element {
  const routes = useMemo(() => resolvePluginRoutes(PLUGIN_IDS.ORCHESTRATION, sdk), [sdk]);
  const workflowRoutes = useWorkflowRoutes(!sdk);
  const revision = useWorkspaceStore((s) => s.workspaceInfo?.revision);
  const generation = useRef(0);
  const activeSessionId = useSessionStore((s) => s.activeSessionId);

  const [schedules, setSchedules] = useState<ScheduleDto[]>([]);
  const [title, setTitle] = useState('');
  const [kind, setKind] = useState<'every' | 'daily' | 'cron'>('every');
  const [specValue, setSpecValue] = useState('300');

  const [workflows, setWorkflows] = useState<WorkflowSummaryDto[]>([]);
  const [wfId, setWfId] = useState('');
  const [wfName, setWfName] = useState('');
  const [wfPrompt, setWfPrompt] = useState('');
  const [wfGate, setWfGate] = useState(false);
  const [lastRun, setLastRun] = useState<WorkflowRunDto | null>(null);
  const [recentRuns, setRecentRuns] = useState<WorkflowRunDto[]>([]);
  const [runningWfId, setRunningWfId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    const ticket = ++generation.current;
    const query = activeSessionId ? '?' + new URLSearchParams({ session_id: activeSessionId }) : '';
    try {
      setError(null);
      const [scheds, wfs] = await Promise.all([
        routes.fetch<ScheduleDto[]>('/schedules?scope=default'),
        workflowRoutes?.fetch<WorkflowSummaryDto[]>('/workflows' + query).catch(() => []) ?? [],
      ]);
      if (ticket !== generation.current) return;
      setSchedules(scheds);
      setWorkflows(wfs);
    } catch (err) {
      if (ticket === generation.current) setError(String(err));
    }
  }, [routes, workflowRoutes, activeSessionId]);

  useEffect(() => {
    setWorkflows([]);
    void load();
    return () => { generation.current++; };
  }, [load, revision]);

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

  const handleRegisterWorkflow = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!workflowRoutes || !wfId.trim() || !wfName.trim() || !wfPrompt.trim()) return;
    try {
      setError(null);
      const steps: Array<Record<string, unknown>> = [
        {
          kind: 'agent_prompt',
          id: 'step-1',
          prompt: wfPrompt.trim(),
        },
      ];
      if (wfGate) {
        steps.push({
          kind: 'approval_gate',
          id: 'gate-1',
          prompt: `Approve workflow "${wfName.trim()}" continuation?`,
        });
      }
      const req: RegisterWorkflowRequest = {
        id: wfId.trim(),
        name: wfName.trim(),
        description: wfPrompt.trim().slice(0, 120),
        steps,
      };
      await workflowRoutes.fetch<WorkflowSummaryDto>('/workflows', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      setWfId('');
      setWfName('');
      setWfPrompt('');
      setWfGate(false);
      await load();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleRunWorkflow = async (id: string): Promise<void> => {
    if (!workflowRoutes) return;
    const sid = activeSessionId ?? undefined;
    setRunningWfId(id);
    try {
      setError(null);
      const res = await workflowRoutes.fetch<WorkflowRunDto>(
        `/workflows/${encodeURIComponent(id)}/run`,
        {
          method: 'POST',
          body: JSON.stringify({ session_id: sid } satisfies RunWorkflowRequest),
        },
      );
      setLastRun(res);
      setRecentRuns((prev) => [res, ...prev.filter((r) => r.run_id !== res.run_id)].slice(0, 20));
    } catch (err) {
      setError(String(err));
    } finally {
      setRunningWfId(null);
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
      </section>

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

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Workflow size={15} />
            Declarative Workflows (.agents/workflows/*.yaml)
          </span>
          <span className="count-badge">{workflows.length}</span>
        </div>

        <form onSubmit={(e) => void handleRegisterWorkflow(e)} className="mcp-form-grid">
          <input
            aria-label="Workflow id"
            className="text-input mono"
            placeholder="Workflow ID (e.g. code-review)"
            value={wfId}
            onChange={(e) => setWfId(e.target.value)}
            required
          />
          <input
            aria-label="Workflow name"
            className="text-input"
            placeholder="Display name"
            value={wfName}
            onChange={(e) => setWfName(e.target.value)}
            required
          />
          <input
            aria-label="Workflow prompt"
            className="text-input"
            placeholder="Primary agent step prompt"
            value={wfPrompt}
            onChange={(e) => setWfPrompt(e.target.value)}
            required
          />
          <label
            className="toggle-switch toggle-switch-labeled"
            style={{ height: 32, justifyContent: 'flex-start' }}
          >
            <input
              type="checkbox"
              checked={wfGate}
              onChange={(e) => setWfGate(e.target.checked)}
            />
            <span className="toggle-track" aria-hidden="true">
              <span className="toggle-thumb" />
            </span>
            <span>Add HITL Approval Gate</span>
          </label>
          <button type="submit" className="btn primary" disabled={!workflowRoutes}>
            <Plus size={14} />
            Register Workflow
          </button>
        </form>

        {workflows.length === 0 ? (
          <div className="empty-state">
            No declarative workflows registered yet. Add YAML definitions under `.agents/workflows/`
            or register one above.
          </div>
        ) : (
          <div className="panel-grid-3">
            {workflows.map((wf) => (
              <article key={wf.id} className="sub-card">
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <strong>{wf.name}</strong>
                  <span className="pill">{wf.step_count} steps</span>
                </div>
                <div className="card-subtitle">{wf.description}</div>
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                    marginTop: 'auto',
                    paddingTop: 6,
                    borderTop: '1px solid var(--border-hairline)',
                  }}
                >
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {wf.id}
                  </span>
                  <button
                    type="button"
                    className="btn sm primary"
                    disabled={runningWfId === wf.id}
                    onClick={() => void handleRunWorkflow(wf.id)}
                  >
                    <Play size={11} />
                    {runningWfId === wf.id ? 'Running...' : 'Run'}
                  </button>
                </div>
              </article>
            ))}
          </div>
        )}

        {lastRun && (
          <div className="workflow-trace">
            <div
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 8,
                paddingBottom: 6,
                borderBottom: '1px solid var(--border-hairline)',
              }}
            >
              <span className="mono" style={{ color: 'var(--text-primary)' }}>
                Last run: {lastRun.run_id} ({lastRun.workflow_id})
              </span>
              <span className={lastRun.status === 'completed' ? 'pill ok' : 'pill warn'}>
                {lastRun.status}
              </span>
            </div>
            {lastRun.steps.map((st, idx) => (
              <div key={`${st.step_id}-${idx}`} className="mono" style={{ fontSize: 12 }}>
                <span
                  style={{
                    color:
                      st.status === 'completed' || st.status === 'approved'
                        ? 'var(--success-text)'
                        : 'var(--warning-text)',
                  }}
                >
                  [{st.status}]
                </span>{' '}
                <span style={{ color: 'var(--text-primary)' }}>{st.step_id}</span>{' '}
                <span style={{ color: 'var(--text-muted)' }}>({st.kind}):</span>{' '}
                <span style={{ color: 'var(--text-secondary)' }}>{st.output}</span>
              </div>
            ))}
          </div>
        )}

        {recentRuns.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div className="form-label">Persisted Run History ({recentRuns.length})</div>
            {recentRuns.slice(0, 8).map((run) => (
              <div key={run.run_id} className="worktree-row">
                <span className="mono">
                  {run.workflow_id} · {run.session_id} · {run.steps.length} steps
                </span>
                <span className={run.status === 'completed' ? 'pill ok' : 'pill warn'}>
                  {run.status}
                </span>
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
