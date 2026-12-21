import { useMemo, useState } from 'react';
import { CheckCircle2, ChevronDown, ChevronRight, ClipboardList, FileText, RefreshCw } from 'lucide-react';
import { Button } from '@agistack/ui-primitives';
import { ModeIssue, PlanDecision } from './Decision';
import { en, zhCN } from './locale';
import { usePlan } from './provider';

function checklistProgress(markdown: string) {
  let fence = '';
  let done = 0;
  let total = 0;
  for (const line of markdown.split(/\r\n?|\n/)) {
    const marker = /^\s*(`{3,}|~{3,})(.*)$/.exec(line);
    if (fence) {
      if (marker?.[1].startsWith(fence) && !marker[2].trim()) fence = '';
      continue;
    }
    if (marker) {
      fence = marker[1];
      continue;
    }
    const item = /^\s*(?:[-*+]|\d+[.)])\s+\[([ xX])\](?:\s|$)/.exec(line);
    if (!item) continue;
    total++;
    if (item[1] !== ' ') done++;
  }
  return { done, total };
}

export function PlanReviewCard({ onApprovePlan }: {
  onApprovePlan?: (approved: boolean, feedback?: string) => void | Promise<void>;
}) {
  const { plan, sdk, approve, deciding } = usePlan();
  const markdown = plan?.status === 'pending_approval' ? plan.content_markdown : '';
  const checklist = useMemo(() => checklistProgress(markdown), [markdown]);
  const [feedbackDraft, setFeedback] = useState<{key:string; text:string}>();
  const key = JSON.stringify([plan?.session_id, plan?.version]);
  const planFeedback = feedbackDraft?.key === key ? feedbackDraft.text : '';
  const [submitting, setPlanBusy] = useState(false);
  const planBusy = submitting || !!deciding;
  const [openFailure, setOpenFailure] = useState<string>();
  if (!sdk) return null;
  const t = sdk.ui.translate;
  const submit = (accepted: boolean) => {
    if (planBusy || !plan) return;
    const feedback = planFeedback.trim() || undefined;
    const result = onApprovePlan
      ? onApprovePlan(accepted, feedback)
      : approve(accepted, plan.version, feedback);
    if (result) {
      setPlanBusy(true);
      void result.finally(() => setPlanBusy(false));
    }
  };
  return <div data-plugin={sdk.pluginId} style={{display:'contents'}}>
    <PlanDecision />
    {plan && plan.status === 'pending_approval' && (
      <section className="plan-card" data-testid="plan-review-card">
        <div className="hitl-header">
          <span className="hitl-title-group">
            <span className="pill warn caps">{t('hitl.planPending')}</span>
            <FileText size={14} style={{ color: 'var(--warning-text)' }} />
            <strong>
              {t('hitl.planReview', { version: plan.version, title: plan.title })}
            </strong>
          </span>
          {checklist.total > 0 && <output className="pill">
            {t('plan.checklistProgress')} {checklist.done}/{checklist.total}
          </output>}
          <span className="hitl-status">
            <span className="status-dot warn" />
            {planBusy ? t('hitl.planResolving') : 'plan_gate'}
          </span>
        </div>
        <pre className="code-well" style={{ maxHeight: 240, overflowY: 'auto' }}>
          {plan.content_markdown}
        </pre>
        <div className="hitl-actions">
          <input
            aria-label="Plan feedback"
            className="text-input"
            style={{ flex: 1, minWidth: 180 }}
            placeholder={t('hitl.planFeedbackPlaceholder')}
            value={planFeedback}
            disabled={planBusy}
            onChange={(e) => setFeedback({key,text:e.target.value})}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === 'Enter' && !planBusy) {
                e.preventDefault();
                submit(true);
              }
            }}
          />
          <Button
            type="button"
            data-testid="plan-approve"
            className="btn primary"
            disabled={planBusy}
            onClick={() => {
              submit(true);
            }}
          >
            <CheckCircle2 size={14} />
            {planBusy ? t('hitl.planResolving') : t('hitl.planApprove')}
          </Button>
          <Button
            type="button"
            className="btn danger"
            disabled={planBusy}
            onClick={() => {
              submit(false);
            }}
          >
            {t('hitl.planRevise')}
          </Button>
          {sdk.commands.available('plan.open') && (
            <Button type="button" className="btn ghost" onClick={() => {
              setOpenFailure(undefined);
              void sdk.commands.execute('plan.open').catch(() => setOpenFailure(key));
            }}>
              {t('hitl.openPlanSidebar')}
            </Button>
          )}
        </div>
        {openFailure === key && <span role="alert">
          {(sdk.scope.getSnapshot().locale.startsWith('zh') ? zhCN : en)['plan.openFailed']}
        </span>}
      </section>
    )}
  </div>;
}

export function TodoDock() {
  const { todos, sdk, plan } = usePlan();
  const [todoExpanded, setTodoExpanded] = useState(false);
  if (!sdk) return null;
  const t = sdk.ui.translate;
  const completedTodos = todos.filter(item => item.status === 'completed').length;
  const todoPct = todos.length > 0 ? Math.round((completedTodos / todos.length) * 100) : 0;
  return <div data-plugin={sdk.pluginId} style={{display:'contents'}}>
    {plan?.receipt && <PlanDecision />}
    {todos.length > 0 && (
      <div className="todo-dock-strip" data-testid="todo-checklist">
        <Button
          type="button"
          className="todo-dock-header"
          aria-expanded={todoExpanded}
          onClick={() => setTodoExpanded((v) => !v)}
        >
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
            <ClipboardList size={13} />
            <span>{t('composer.todoDock', { done: completedTodos, total: todos.length })}</span>
          </span>
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill ok">
              {completedTodos}/{todos.length} done
            </span>
            {todoExpanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          </span>
        </Button>
        <div className="checklist-track" style={{ borderRadius: 0 }} aria-hidden="true">
          <div className="checklist-fill" style={{ width: `${todoPct}%` }} />
        </div>
        {todoExpanded && (
          <div className="checklist-items" style={{ padding: 8 }}>
            {todos.map((item) => (
              <div
                key={item.id}
                className={`checklist-row ${item.status === 'completed' ? 'done' : ''}`}
              >
                <span>{item.content}</span>
                <span
                  className={
                    item.status === 'completed'
                      ? 'pill ok'
                      : item.status === 'in_progress'
                        ? 'pill warn'
                        : 'pill'
                  }
                >
                  {item.status}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>
    )}
  </div>;
}

type ModeProps = {
  draftMode?: 'execute' | 'plan';
  onChangeExecutionMode?: (mode: 'execute' | 'plan') => void;
};

export function ModeToggle({ draftMode, onChangeExecutionMode }: ModeProps) {
  const { mode, sdk, modeUnconfirmed, refreshPlanAndMode } = usePlan();
  if (!sdk) return null;
  const t = sdk.ui.translate;
  const sessionId = sdk.scope.getSnapshot().sessionId;
  if (modeUnconfirmed && !draftMode) return <ModeIssue compact />;
  const executionMode = draftMode ?? (sessionId ? mode : undefined);
  if (executionMode !== 'plan' && executionMode !== 'execute') {
    if (!sessionId) return null;
    return <Button type="button" className="btn ghost sm"
      title={t('composer.mode.retry')} onClick={() => void refreshPlanAndMode(sessionId)}>
      <RefreshCw size={12} />{t('composer.mode.unknown')}
    </Button>;
  }
  return (
    <div data-plugin={sdk.pluginId} style={{display:'contents'}}>
    <div className="mode-toggle" role="group" aria-label={t('composer.mode.title')}>
      <Button
        type="button"
        className={executionMode === 'execute' ? 'active' : ''}
        aria-pressed={executionMode === 'execute'}
        disabled={executionMode === 'execute'}
        onClick={() => onChangeExecutionMode?.('execute')}
      >
        {t('composer.mode.execute')}
      </Button>
      <Button
        type="button"
        className={executionMode === 'plan' ? 'active' : ''}
        aria-pressed={executionMode === 'plan'}
        disabled={executionMode === 'plan'}
        onClick={() => onChangeExecutionMode?.('plan')}
      >
        {t('composer.mode.plan')}
      </Button>
    </div>
    </div>
  );
}
