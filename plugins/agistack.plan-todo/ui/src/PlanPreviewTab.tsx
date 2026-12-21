import React, { useState } from 'react';
import { CheckCircle2, ClipboardList, RefreshCw } from 'lucide-react';
import { usePluginScope, type HostViewContext, type PluginUiSdk, type PluginSlotProps, type RightbarTabProps } from '@agistack/plugin-ui-sdk';
import { Button } from '@agistack/ui-primitives';
import { ModeIssue, PlanDecision } from './Decision';
import { en, zhCN } from './locale';
import { usePlan } from './provider';

function PlanHeading({ sdk }: { sdk: PluginUiSdk }) {
  const { plan, approve, deciding } = usePlan();
  const [submitting, setBusy] = useState(false);
  const busy = submitting || !!deciding;
  if (!plan) return null;
  const t = sdk.ui.translate;
  const title = t('hitl.planReview', { version: plan.version, title: plan.title });
  const pending = plan.status === 'pending_approval';
  const status = pending ? t('hitl.planPending')
    : plan.status === 'approved' ? t('rightbar.plan.approved')
    : plan.status === 'rejected' ? t('rightbar.plan.rejected')
    : t('rightbar.plan.draft');
  const submit = (accept: boolean) => {
    if (busy) return;
    setBusy(true);
    void approve(accept, plan.version, accept ? undefined : t('rightbar.plan.revisionNote'))
      .finally(() => setBusy(false));
  };
  return (
    <div className="rightbar-toolbar">
      <div className="rightbar-toolbar-left">
        <ClipboardList size={13} />
        <strong title={title}>{title}</strong>
        <span className={`pill ${pending ? 'warn' : plan.status === 'approved' ? 'ok' : 'neutral'}`}>
          {status}
        </span>
      </div>
      {pending && (
        <div className="rightbar-toolbar-actions">
          <Button className="btn primary sm" disabled={busy} onClick={() => submit(true)}>
            <CheckCircle2 size={12} />
            {busy ? t('hitl.planResolving') : t('hitl.planApprove')}
          </Button>
          <Button className="btn ghost sm" disabled={busy} onClick={() => submit(false)}>
            <RefreshCw size={12} />
            {t('hitl.planRevise')}
          </Button>
        </div>
      )}
    </div>
  );
}

export function PlanPreviewTab({ host, sdk }: { host?: Pick<HostViewContext, 'onOpenFile'>; sdk: PluginUiSdk }): React.JSX.Element {
  const { translate: t, Markdown } = sdk.ui;
  const { sessionId, locale } = usePluginScope(sdk);
  const { plan, todos, mode, modeUnconfirmed, changeMode, sdk: provider } = usePlan();
  const canPlan = !!sessionId && !!provider;
  const [switching, setSwitching] = useState(false);
  const [fileFailure, setFileFailure] = useState<typeof plan>();
  const text = locale.startsWith('zh') ? zhCN : en;
  async function openFile(path: string, line?: number) {
    setFileFailure(undefined);
    try {
      if (host) await host.onOpenFile(path, line);
      else await sdk.commands.execute('workspace.openFile', { path, line });
    } catch {
      if (sdk.scope.getSnapshot().sessionId === sessionId) setFileFailure(plan);
    }
  }

  return (
    <div className="plan-preview-tab" data-testid="rightbar-plan-tab">
      {plan && <PlanHeading sdk={sdk} key={JSON.stringify([sessionId, plan.version])} />}
      <PlanDecision />
      <ModeIssue />
      {plan && fileFailure === plan && <div role="alert" className="plan-dispatch">{text['plan.openFileFailed']}</div>}
      <div className="plan-preview-scroll">
        {plan ? (
          <Markdown text={plan.content_markdown}
            onOpenFile={sdk.commands.available('workspace.openFile') ? openFile : undefined} />
        ) : !modeUnconfirmed && (
          <div className="rightbar-empty">
            <ClipboardList size={20} />
            <p role="status">{!canPlan ? t('rightbar.plan.sessionRequired')
              : mode === 'plan' ? t('rightbar.plan.waiting') : t('composer.cmd.planDesc')}</p>
            {canPlan && mode !== 'plan' && (
              <Button className="btn ghost sm" disabled={switching} onClick={() => {
                setSwitching(true);
                void changeMode('plan').finally(() => setSwitching(false));
              }}>
                {t('composer.cmd.plan')}
              </Button>
            )}
          </div>
        )}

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
  return <PlanPreviewTab sdk={sdk} />;
}
