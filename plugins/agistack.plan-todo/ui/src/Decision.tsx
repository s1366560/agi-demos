import { Button } from '@agistack/ui-primitives';
import { usePlan } from './provider';
import { en, zhCN } from './locale';

export function PlanDecision() {
  const {sdk, plan, failed, deciding, approve, refreshPlanAndMode} = usePlan();
  if (!sdk || !plan) return null;
  const text = sdk.scope.getSnapshot().locale === 'zh-CN' ? zhCN : en;
  const receipt = plan.receipt;
  if (!receipt) return failed ? <span role="alert">{text['plan.decisionUnconfirmed']}</span> : null;
  const verify = () => void refreshPlanAndMode(plan.session_id);
  const retry = () => void approve(receipt.approve,plan.version,receipt.feedback);
  const pending = receipt.status === 'pending' && receipt.retryable;
  // The original actor can ask the guest to reconcile a delivery with the
  // agent's inbox. Unknown deliveries are never sent again by this operation.
  const check = (receipt.status === 'dispatched' || receipt.status === 'unknown') && receipt.retryable;
  return <div role="status" className="plan-dispatch" data-testid="plan-dispatch" data-status={receipt.status}>
    <strong>{text[receipt.approve ? 'rightbar.plan.approved' : 'rightbar.plan.rejected']}</strong>
    <span>{text[`plan.${receipt.status}`]}</span>
    {receipt.agent_status && <span>{receipt.agent_status}</span>}
    {failed && <span role="alert">{text['plan.checkFailed']}</span>}
    {pending && <Button type="button" className="btn sm" disabled={deciding} onClick={retry}>
      {text['plan.retry']}
    </Button>}
    {(receipt.status === 'unknown' || check) && <Button type="button" className="btn sm"
      data-testid="plan-verify" disabled={deciding} onClick={check ? retry : verify}>
      {text['plan.verify']}
    </Button>}
  </div>;
}

export function ModeIssue({ compact = false }: { compact?: boolean }) {
  const { sdk, modeUnconfirmed, verifyMode } = usePlan();
  if (!modeUnconfirmed || !sdk) return null;
  const text = sdk.scope.getSnapshot().locale.startsWith('zh') ? zhCN : en;
  if (compact) return <Button type="button" className="btn ghost sm"
    title={text['plan.modeUnconfirmed']} onClick={() => void verifyMode()}>
    {text['plan.checkMode']}
  </Button>;
  return <div role="alert" className="plan-dispatch">
    <span>{text['plan.modeUnconfirmed']}</span>
    <Button type="button" className="btn sm" onClick={() => void verifyMode()}>
      {text['plan.checkMode']}
    </Button>
  </div>;
}
