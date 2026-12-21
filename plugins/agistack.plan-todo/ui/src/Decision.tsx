import { useCallback } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { Button } from '@agistack/ui-primitives';
import { usePlan } from './provider';
import { lookupPlanMessage, type PlanMessageKey } from './locale';

export function PlanDecision() {
  const { sdk, plan, failed, deciding, approve, refreshPlanAndMode } = usePlan();
  const i18n = useI18n();
  const tr = useCallback(
    (key: PlanMessageKey): string => {
      const hostVal = i18n.t(key);
      if (hostVal !== key) return hostVal;
      const sdkVal = sdk?.ui.translate(key);
      if (sdkVal && sdkVal !== key) return sdkVal;
      return lookupPlanMessage(i18n.locale, key);
    },
    [i18n, sdk],
  );
  if (!sdk || !plan) return null;
  const receipt = plan.receipt;
  if (!receipt) return failed ? <span role="alert">{tr('plan.decisionUnconfirmed')}</span> : null;
  const verify = () => void refreshPlanAndMode(plan.session_id);
  const retry = () => void approve(receipt.approve, plan.version, receipt.feedback);
  const pending = receipt.status === 'pending' && receipt.retryable;
  // The original actor can ask the guest to reconcile a delivery with the
  // agent's inbox. Unknown deliveries are never sent again by this operation.
  const check = (receipt.status === 'dispatched' || receipt.status === 'unknown') && receipt.retryable;
  return (
    <div role="status" className="plan-dispatch" data-testid="plan-dispatch" data-status={receipt.status}>
      <strong>{tr(receipt.approve ? 'rightbar.plan.approved' : 'rightbar.plan.rejected')}</strong>
      <span>{tr(`plan.${receipt.status}`)}</span>
      {receipt.agent_status && <span>{receipt.agent_status}</span>}
      {failed && <span role="alert">{tr('plan.checkFailed')}</span>}
      {pending && (
        <Button type="button" className="btn sm" disabled={deciding} onClick={retry}>
          {tr('plan.retry')}
        </Button>
      )}
      {(receipt.status === 'unknown' || check) && (
        <Button
          type="button"
          className="btn sm"
          data-testid="plan-verify"
          disabled={deciding}
          onClick={check ? retry : verify}
        >
          {tr('plan.verify')}
        </Button>
      )}
    </div>
  );
}

export function ModeIssue({ compact = false }: { compact?: boolean }) {
  const { sdk, modeUnconfirmed, verifyMode } = usePlan();
  const i18n = useI18n();
  if (!modeUnconfirmed || !sdk) return null;
  const tr = (key: PlanMessageKey): string => {
    const hostVal = i18n.t(key);
    if (hostVal !== key) return hostVal;
    const sdkVal = sdk.ui.translate(key);
    if (sdkVal && sdkVal !== key) return sdkVal;
    return lookupPlanMessage(i18n.locale, key);
  };
  if (compact) {
    return (
      <Button
        type="button"
        className="btn ghost sm"
        title={tr('plan.modeUnconfirmed')}
        onClick={() => void verifyMode()}
      >
        {tr('plan.checkMode')}
      </Button>
    );
  }
  return (
    <div role="alert" className="plan-dispatch">
      <span>{tr('plan.modeUnconfirmed')}</span>
      <Button type="button" className="btn sm" onClick={() => void verifyMode()}>
        {tr('plan.checkMode')}
      </Button>
    </div>
  );
}
