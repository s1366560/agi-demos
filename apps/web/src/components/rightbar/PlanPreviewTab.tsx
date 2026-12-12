import React from 'react';
import { CheckCircle2, ClipboardList, RefreshCw } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { MarkdownBody } from '@/components/MarkdownBody';
import type { TodoItemDto } from '@/generated/TodoItemDto';
import type { HostViewContext } from '@/host/PluginUiSdk';
import { useI18n } from '@/i18n/localeRuntime';
import { useAgentRuntime } from '@/plugins/agent-runtime/AgentRuntimeContext';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';

const EMPTY_TODOS: TodoItemDto[] = [];

export interface PlanPreviewTabProps {
  host: HostViewContext;
}

export function PlanPreviewTab({ host }: PlanPreviewTabProps): React.JSX.Element {
  const { t } = useI18n();
  const agentRuntime = useAgentRuntime();
  const { plan, todos } = useSessionStore(
    useShallow((s) => {
      const sid = s.activeSessionId;
      return {
        plan: sid ? (s.planBySession[sid] ?? null) : null,
        todos: sid ? (s.todosBySession[sid] ?? EMPTY_TODOS) : EMPTY_TODOS,
      };
    }),
  );

  if (!plan) {
    return (
      <div className="rightbar-empty" data-testid="rightbar-plan-tab">
        <ClipboardList size={20} />
        <p>{t('composer.cmd.planDesc')}</p>
        <button
          type="button"
          className="btn ghost sm"
          onClick={() => void agentRuntime.handleChangeExecutionMode('plan')}
        >
          {t('composer.cmd.plan')}
        </button>
      </div>
    );
  }

  return (
    <div className="plan-preview-tab" data-testid="rightbar-plan-tab">
      <div className="rightbar-toolbar">
        <div className="rightbar-toolbar-left">
          <ClipboardList size={13} />
          <strong>
            {t('hitl.planReview', { version: plan.version, title: plan.title })}
          </strong>
          <span className={`pill ${plan.status === 'pending_approval' ? 'warn' : 'ok'}`}>
            {plan.status}
          </span>
        </div>
        {plan.status === 'pending_approval' && (
          <div className="rightbar-toolbar-actions">
            <button
              type="button"
              className="btn primary sm"
              onClick={() => void agentRuntime.handleApprovePlan(true)}
            >
              <CheckCircle2 size={12} />
              {t('hitl.planApprove')}
            </button>
            <button
              type="button"
              className="btn ghost sm"
              onClick={() =>
                void agentRuntime.handleApprovePlan(false, 'Please refine this plan.')
              }
            >
              <RefreshCw size={12} />
              {t('hitl.planRevise')}
            </button>
          </div>
        )}
      </div>

      <div className="plan-preview-scroll">
        <MarkdownBody text={plan.content_markdown} onOpenFile={host.onOpenFile} />

        {todos.length > 0 && (
          <div className="plan-preview-todos">
            <h4>
              {t('composer.todoDock', {
                done: todos.filter((item) => item.status === 'completed').length,
                total: todos.length,
              })}
            </h4>
            <ul>
              {todos.map((item) => (
                <li key={item.id} className={`todo-status-${item.status}`}>
                  <span>{item.content}</span>
                </li>
              ))}
            </ul>
          </div>
        )}
      </div>
    </div>
  );
}
