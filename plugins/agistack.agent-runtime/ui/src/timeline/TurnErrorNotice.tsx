import { useState } from 'react';
import { AlertCircle, AlertTriangle, Info, RotateCcw, Settings2 } from 'lucide-react';

import { ConfirmDialog } from '@agistack/ui-primitives';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { attemptReason } from './attemptFailure';
import { ToolCopyButton } from './ToolBlockBodies';
import { translateLocal, type I18nKey } from '../locale';
import { useReviewFocus } from './reviewFocus';

import type { TimelineBodyItem } from './timelineAssembler';
import type { TimelineTurnViewProps } from './TimelineTurnView';

interface Props extends Pick<TimelineTurnViewProps,
  'onOpenModelsSettings' | 'onRetry' | 'toolReview' | 'reviewPending' | 'progress'> {
  item?: Extract<TimelineBodyItem, { kind: 'turn_error' | 'turn_max_tokens' }>;
  prompt: string;
  images: string[];
  hasToolCalls: boolean;
  latest: boolean;
  uncertain?: boolean;
  duration: string | null;
  lastReply: string;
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
  uncertain, duration, lastReply, reviewPending, toolReview, progress,
}: Props): React.JSX.Element {
  const { t, locale } = useI18n();
  const zh = locale === 'zh-CN';
  const tr = (key: I18nKey) => translateLocal(key, locale, t);
  const focus = useReviewFocus();
  const failed = item?.kind === 'turn_error' ? item : undefined;
  const model = failed?.failure;
  const network = failed?.networkError;
  const diagnostic = network?.diagnostic_id ?? model?.diagnostic_id;
  const partial = failed?.partial;
  const showSettings = network || (model?.domain === 'model' &&
    (model.actions.includes('open_settings') || model.code === 'AUTH_ERROR'));
  const [continuation, setContinuation] = useState<string>();
  const [pendingRetryConfirm, setPendingRetryConfirm] = useState<'tools' | 'charges' | null>(null);
  const canContinue = latest && !hasToolCalls && partial && model &&
    ['STREAM_INTERRUPTED', 'STREAM_IDLE_TIMEOUT', 'OUTPUT_LIMIT'].includes(model.code);
  const canRetry = !uncertain && failed && onRetry && (prompt || images.length > 0);
  const prevented = !!focus?.tools.length && focus.tools.every(tool => tool.replayPrevented);
  const pending = uncertain && !prevented && reviewPending !== false;
  const tone = pending ? 'warning' : failed ? 'error' : uncertain ? 'neutral' : 'warning';
  const Icon = tone === 'warning' ? AlertTriangle : tone === 'neutral' ? Info : AlertCircle;

  const failureTitle = network ? tr('timeline.network.title')
    : model ? attemptReason(model, tr)
    : failed?.reason === 'refusal' ? tr('timeline.refusalTitle')
    : failed ? tr('timeline.errorTitle')
    : item?.reason === 'max_steps' ? tr('timeline.maxStepsTitle')
    : item ? tr('timeline.maxTokensTitle') : undefined;
  const reviewTitle = prevented ? (zh ? '已阻止重复执行，请核对原操作' : 'Repeat blocked. Check the original action.')
    : pending ? (zh ? '工具执行结果待核实' : 'Tool outcome unconfirmed')
    : uncertain && !item ? (zh ? '工具执行记录' : 'Tool execution record') : undefined;

  function executeRetry() {
    if (images.length) onRetry?.(prompt, images);
    else onRetry?.(prompt);
  }

  function prepareContinuation() {
    const excerpt = JSON.stringify(Array.from(partial ?? '').slice(-600).join(''));
    setContinuation(tr('timeline.continuePromptPrefix') + excerpt);
  }

  function retry() {
    if (hasToolCalls) {
      setPendingRetryConfirm('tools');
      return;
    }
    if (model && !network) {
      setPendingRetryConfirm('charges');
      return;
    }
    executeRetry();
  }

  const id = failed ? 'turn-error-' + failed.seq : item ? 'turn-max-tokens-' + item.seq : undefined;
  return <>
    {partial && partial !== lastReply && (
      <article className="assistant-prose turn-result-partial">{partial}</article>
    )}
    <div className="turn-result" data-tone={tone} data-testid={id}>
      <div className="turn-result-heading" role="status">
        <Icon size={15} aria-hidden="true" />
        <span>{[failureTitle, reviewTitle].filter(Boolean).join(' · ')}</span>
        {duration && <span className="turn-result-duration mono">{duration}</span>}
      </div>
      {uncertain && toolReview}
      {focus?.tools.filter(tool => !tool.reviewOperationId || !toolReview).map(tool =>
        <button key={tool.resultSeq} className="btn ghost sm" type="button" onClick={() => focus.reveal(tool)}>
          {zh ? '查看执行记录' : 'View execution'} · {tool.name} #{tool.resultSeq}
        </button>
      )}
      {!uncertain && progress}
      {showSettings && onOpenModelsSettings && (
        <button
          type="button" className="btn ghost sm"
          data-testid={network ? 'open-network-settings' : undefined}
          onClick={() => network ? onOpenModelsSettings(network) : onOpenModelsSettings()}
        >
          <Settings2 size={13} />
          {network ? tr('timeline.network.check') : tr('timeline.network.models')}
        </button>
      )}
      {canRetry && <>
        {canContinue && continuation === undefined && (
          <button type="button" className="btn sm" onClick={prepareContinuation}>
            {tr('timeline.continueAnswer')}</button>
        )}
        <button type="button" className="btn ghost sm" onClick={retry}>
          <RotateCcw size={12} />
          {network ? tr('timeline.network.retry') : tr('timeline.retryTurn')}
        </button>
      </>}
      {network && <div className="turn-result-detail" data-testid={'turn-network-error-' + failed?.seq}>
        {tr(networkReason(network.code))}
      </div>}
      {pending && !toolReview && <div className="turn-result-detail">
        {zh ? '请核对执行记录及实际文件或服务状态，避免重复操作。'
          : 'Check the execution record and affected files or service before acting again.'}
      </div>}
      {diagnostic && (
        <details className="turn-result-detail">
          <summary>{tr('timeline.network.details')}</summary>
          {tr('timeline.network.diagnostic')} <code>{diagnostic}</code> <ToolCopyButton text={diagnostic} />
        </details>
      )}
      {canRetry && canContinue && continuation !== undefined && (
        <div className="turn-result-detail">
          <label>{tr('timeline.continueReviewNote')}
            <textarea className="text-input" rows={4} value={continuation}
              onChange={e => setContinuation(e.target.value)} />
          </label>
          <div className="turn-error-actions">
            <button type="button" className="btn sm" onClick={() => setContinuation(undefined)}>
              {tr('timeline.continueKeepCurrent')}</button>
            <button type="button" className="btn primary sm" disabled={!continuation.trim()}
              onClick={() => { onRetry?.(continuation.trim()); setContinuation(undefined); }}>
              {tr('timeline.continueSendNew')}</button>
          </div>
        </div>
      )}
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
  </>;
}
