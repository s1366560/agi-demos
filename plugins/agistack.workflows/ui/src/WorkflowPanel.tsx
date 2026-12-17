import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Play, Plus, Workflow } from 'lucide-react';
import { usePluginScope } from '@agistack/plugin-ui-sdk';
import { useWorkflowSdk } from './WorkflowProvider';
import type { RegisterWorkflowRequest } from '@agistack/workflows-contracts/generated/RegisterWorkflowRequest';
import type { RunWorkflowRequest } from '@agistack/workflows-contracts/generated/RunWorkflowRequest';
import type { WorkflowRunDto } from '@agistack/workflows-contracts/generated/WorkflowRunDto';
import type { WorkflowSummaryDto } from '@agistack/workflows-contracts/generated/WorkflowSummaryDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export function WorkflowPanel() {
  const sdk = useWorkflowSdk();
  return sdk ? <WorkflowEditor sdk={sdk} /> : null;
}

function GateOutput({ step, busy, decide }: {
  step: WorkflowRunDto['steps'][number];
  busy: boolean;
  decide?: (call: string, approve: boolean) => void;
}) {
  if (step.kind !== 'approval_gate') return <>{step.output}</>;
  try {
    const data = JSON.parse(step.output);
    const id = data?.approval_call_id;
    if (typeof id !== 'string' || !id || typeof data.prompt !== 'string') return <>Invalid gate</>;
    return <>
      {data.prompt}
      {decide && step.status === 'awaiting_approval' && <>
        <button className="btn sm primary" type="button" disabled={busy} onClick={() => decide(id, true)}>Approve</button>
        <button className="btn sm" type="button" disabled={busy} onClick={() => decide(id, false)}>Reject</button>
      </>}
    </>;
  } catch {
    return <>Invalid gate</>;
  }
}

function WorkflowEditor({ sdk }: { sdk: PluginUiSdk }) {
  const { sessionId: activeSessionId, workspaceRevision: revision } = usePluginScope(sdk);
  const workflowRoutes = sdk.routes;
  const generation = useRef(0);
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
      const wfs = await workflowRoutes.fetch<WorkflowSummaryDto[]>('/workflows' + query);
      if (ticket !== generation.current) return;
      setWorkflows(wfs);
    } catch (err) {
      if (ticket === generation.current) setError(String(err));
    }
  }, [workflowRoutes, activeSessionId]);

  useEffect(() => {
    setWorkflows([]);
    setLastRun(null);
    setRecentRuns([]);
    setRunningWfId(null);
    void load();
    return () => { generation.current++; };
  }, [load, revision]);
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

  const handleRunWorkflow = async (id: string, request?: RunWorkflowRequest): Promise<void> => {
    if (!workflowRoutes || runningWfId) return;
    const ticket = generation.current;
    const sid = activeSessionId ?? undefined;
    setRunningWfId(id);
    try {
      setError(null);
      const res = await workflowRoutes.fetch<WorkflowRunDto>(
        `/workflows/${encodeURIComponent(id)}/run`,
        {
          method: 'POST',
          body: JSON.stringify(request ?? { session_id: sid } satisfies RunWorkflowRequest),
        },
      );
      if (ticket !== generation.current) return;
      setLastRun(res);
      setRecentRuns((prev) => [res, ...prev.filter((r) => r.run_id !== res.run_id)].slice(0, 20));
    } catch (err) {
      if (ticket === generation.current) setError(String(err));
    } finally {
      if (ticket === generation.current) setRunningWfId(null);
    }
  };

  return (
    <>
      {error && (
        <div>
          <span className="pill err">{error}</span>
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

        <form onSubmit={(e) => void handleRegisterWorkflow(e)} className="plugin-form-grid">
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
          <button type="submit" className="btn primary">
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
                    disabled={runningWfId !== null}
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
                <span style={{ color: 'var(--text-secondary)' }}>
                  <GateOutput step={st} busy={runningWfId !== null}
                    decide={lastRun.status === 'awaiting_approval' ? (call, approve) => {
                      void handleRunWorkflow(lastRun.workflow_id, {
                        session_id: lastRun.session_id,
                        decision: { run_id: lastRun.run_id, approval_call_id: call, approve },
                      });
                    } : undefined}
                  />
                </span>
              </div>
            ))}
          </div>
        )}

        {recentRuns.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div className="form-label">Recent runs ({recentRuns.length})</div>
            {recentRuns.slice(0, 8).map((run) => (
              <div key={run.run_id} className="worktree-row">
                <span className="mono">
                  {run.workflow_id} · {run.session_id} · {run.steps.length} steps
                </span>
                {run.status === 'awaiting_approval' && run.run_id !== lastRun?.run_id && (
                  <button type="button" className="btn sm" disabled={runningWfId !== null} onClick={() => setLastRun(run)}>Review</button>
                )}
                <span className={run.status === 'completed' ? 'pill ok' : 'pill warn'}>
                  {run.status}
                </span>
              </div>
            ))}
          </div>
        )}
      </section>
    </>
  );
}
