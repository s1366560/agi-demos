import { useState } from 'react';
import { AlertCircle, RotateCcw, Settings2 } from 'lucide-react';

import { ConfirmDialog } from '@agistack/ui-primitives';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { attemptReason } from './attemptFailure';
import { ToolCopyButton } from './ToolBlockBodies';
import { translateLocal, type I18nKey } from '../locale';

import type { TimelineBodyItem } from './timelineAssembler';
import type { TimelineTurnViewProps } from './TimelineTurnView';

interface Props extends Pick<TimelineTurnViewProps, 'onOpenModelsSettings' | 'onRetry'> {
  item: Extract<TimelineBodyItem, { kind: 'turn_error' }>;
  prompt: string;
  images: string[];
  hasToolCalls: boolean;
  latest: boolean;
}

function networkReason(code: string): I18nKey {
  switch (code) {
    case 'synthetic': return 'timeline.network.synthetic';
    case 'mixed': return 'timeline.network.mixed';
    case 'dns_error': return 'timeline.network.dns';
    case 'revoked': return 'timeline.network.revoked';
    default: return 'timeline.network.denied';
  }
}

export function TurnErrorNotice({
  item, prompt, images, hasToolCalls, latest, onOpenModelsSettings, onRetry,
}: Props): React.JSX.Element {
  const { t, locale } = useI18n();
  const tr = (key: I18nKey) => translateLocal(key, locale, t);
  const error = item.networkError;
  const [continuation, setContinuation] = useState<string>();
  const [pendingRetryConfirm, setPendingRetryConfirm] = useState<'tools' | 'charges' | null>(null);
  const canContinue = latest && !hasToolCalls && item.partial && item.failure &&
    ['STREAM_INTERRUPTED', 'STREAM_IDLE_TIMEOUT', 'OUTPUT_LIMIT'].includes(item.failure.code);

  function executeRetry() {
    if (images.length) onRetry?.(prompt, images);
    else onRetry?.(prompt);
  }

  function prepareContinuation() {
    const excerpt = JSON.stringify(Array.from(item.partial ?? '').slice(-600).join(''));
    setContinuation(tr('timeline.continuePromptPrefix') + excerpt);
  }

  function retry() {
    if (hasToolCalls) {
      setPendingRetryConfirm('tools');
      return;
    }
    if (item.failure && !error) {
      setPendingRetryConfirm('charges');
      return;
    }
    executeRetry();
  }

  return (
    <div
      className="turn-terminal-notice error"
      role="status"
      data-testid={`turn-error-${item.seq}`}
    >
      <AlertCircle size={14} className="turn-terminal-icon" />
      <span className="turn-terminal-title">
        {error ? tr('timeline.network.title')
          : item.failure ? attemptReason(item.failure, tr)
          : item.reason === 'refusal' ? tr('timeline.refusalTitle') : tr('timeline.errorTitle')}
      </span>
      {error ? (
        <div className="turn-network-detail" data-testid={`turn-network-error-${item.seq}`}>
          <span>{tr(networkReason(error.code))}</span>
          <details>
            <summary>{tr('timeline.network.details')}</summary>
            {tr('timeline.network.diagnostic')} <code>{error.diagnostic_id}</code>{' '}
            <ToolCopyButton text={error.diagnostic_id} />
          </details>
        </div>
      ) : item.failure && (
        <div className="turn-network-detail">
          {item.partial && <div style={{whiteSpace:'pre-wrap',overflowWrap:'anywhere'}}>
            <strong>{tr('timeline.partialAnswerRetained')}</strong>
            <p>{item.partial}</p>
          </div>}
          <details><summary>{tr('timeline.network.details')}</summary>
            <code>{item.failure.diagnostic_id}</code> <ToolCopyButton text={item.failure.diagnostic_id} />
          </details>
        </div>
      )}
      {canContinue && continuation !== undefined && onRetry && (
        <div className="turn-network-detail">
          <label>{tr('timeline.continueReviewNote')}
            <textarea className="text-input" rows={4} style={{width:'100%'}} value={continuation}
              onChange={e => setContinuation(e.target.value)} />
          </label>
          <div className="turn-error-actions">
            <button type="button" className="btn sm" onClick={() => setContinuation(undefined)}>
              {tr('timeline.continueKeepCurrent')}</button>
            <button type="button" className="btn primary sm" disabled={!continuation.trim()}
              onClick={() => { onRetry(continuation.trim()); setContinuation(undefined); }}>
              {tr('timeline.continueSendNew')}</button>
          </div>
        </div>
      )}
      <div className="turn-error-actions">
        {canContinue && onRetry && continuation === undefined && (
          <button type="button" className="btn sm" onClick={prepareContinuation}>
            {tr('timeline.continueAnswer')}</button>
        )}
        {item.reason === 'error' && onOpenModelsSettings && (
          <button
            type="button"
            className="btn ghost sm"
            data-testid={error ? 'open-network-settings' : undefined}
            onClick={() => error ? onOpenModelsSettings(error) : onOpenModelsSettings()}
          >
            <Settings2 size={13} />
            {error ? tr('timeline.network.check') : tr('timeline.network.models')}
          </button>
        )}
        {onRetry && (prompt || images.length > 0) && (
          <button type="button" className="turn-retry-inline-btn" onClick={retry}>
            <RotateCcw size={12} />
            <span>{error ? tr('timeline.network.retry') : tr('timeline.retryTurn')}</span>
          </button>
        )}
      </div>
      <ConfirmDialog
        open={pendingRetryConfirm !== null}
        title={tr('timeline.confirmRetryTitle')}
        description={
          pendingRetryConfirm === 'tools'
            ? tr('timeline.confirmRetry')
            : tr('timeline.confirmRetryCharges')
        }
        confirmLabel={tr('common.confirm')}
        cancelLabel={tr('common.cancel')}
        onCancel={() => setPendingRetryConfirm(null)}
        onConfirm={() => {
          setPendingRetryConfirm(null);
          executeRetry();
        }}
      />
    </div>
  );
}
