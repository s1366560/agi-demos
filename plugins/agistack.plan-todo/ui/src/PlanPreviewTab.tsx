import React from 'react';
import { CheckCircle2, ClipboardList, RefreshCw } from 'lucide-react';
import type { HostViewContext, PluginUiSdk, PluginSlotProps, RightbarTabProps } from '@agistack/plugin-ui-sdk';
import { Button } from '@agistack/ui-primitives';
import { usePlan } from './provider';

export function PlanPreviewTab({ host, sdk }: { host: Pick<HostViewContext, 'onOpenFile'>; sdk: PluginUiSdk }): React.JSX.Element {
  const { translate: t, Markdown } = sdk.ui;
  const { plan, todos, changeMode, approve } = usePlan();

  if (!plan) {
    return (
      <div className="rightbar-empty" data-testid="rightbar-plan-tab">
        <ClipboardList size={20} />
        <p>{t('composer.cmd.planDesc')}</p>
        <Button
          type="button"
          className="btn ghost sm"
          onClick={() => void changeMode('plan')}
        >
          {t('composer.cmd.plan')}
        </Button>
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
            <Button
              type="button"
              className="btn primary sm"
              onClick={() => void approve(true, plan.version)}
            >
              <CheckCircle2 size={12} />
              {t('hitl.planApprove')}
            </Button>
            <Button
              type="button"
              className="btn ghost sm"
              onClick={() =>
                void approve(false, plan.version, 'Please refine this plan.')
              }
            >
              <RefreshCw size={12} />
              {t('hitl.planRevise')}
            </Button>
          </div>
        )}
      </div>

      <div className="plan-preview-scroll">
        <Markdown text={plan.content_markdown} onOpenFile={host.onOpenFile} />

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

export function PlanTabSlot({ sdk }: PluginSlotProps<RightbarTabProps>) {
  return <PlanPreviewTab sdk={sdk} host={{
    onOpenFile: (path, line) => void sdk.commands.execute('workspace.openFile', { path, line })
      .catch(error => sdk.ui.notify(String(error))),
  }} />;
}
