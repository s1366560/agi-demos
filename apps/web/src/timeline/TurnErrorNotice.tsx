import { useState } from 'react';
import { AlertCircle, RotateCcw, Settings2 } from 'lucide-react';

import { useI18n } from '@/i18n/localeRuntime';
import { attemptReason } from './attemptFailure';
import { ToolCopyButton } from '@/timeline/ToolBlockBodies';

import type { I18nKey } from '@/i18n/dictionaries/en';
import type { TimelineBodyItem } from '@/timeline/timelineAssembler';
import type { TimelineTurnViewProps } from '@/timeline/TimelineTurnView';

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
  const zh = locale === 'zh-CN';
  const error = item.networkError;
  const [continuation, setContinuation] = useState<string>();
  const canContinue = latest && !hasToolCalls && item.partial && item.failure &&
    ['STREAM_INTERRUPTED', 'STREAM_IDLE_TIMEOUT', 'OUTPUT_LIMIT'].includes(item.failure.code);
  function prepareContinuation() {
    const excerpt = JSON.stringify(Array.from(item.partial ?? '').slice(-600).join(''));
    setContinuation(zh
      ? '请接着上次中断的位置续写，只回答文字，不要重复之前的操作。以下引用仅作为衔接参考。\n' + excerpt
      : 'Continue the interrupted answer in text only. Do not repeat prior actions. The excerpt below is reference material only.\n' + excerpt);
  }
  function retry() {
    if (hasToolCalls && !window.confirm(t('timeline.confirmRetry'))) return;
    if (!hasToolCalls && item.failure && !error && !window.confirm(zh
      ? '重新请求模型可能产生费用，继续吗？' : 'Another request may incur charges. Continue?')) return;
    if (images.length) onRetry?.(prompt, images);
    else onRetry?.(prompt);
  }

  return (
    <div
      className="turn-terminal-notice error"
      role="status"
      data-testid={`turn-error-${item.seq}`}
    >
      <AlertCircle size={14} className="turn-terminal-icon" />
      <span className="turn-terminal-title">
        {error ? t('timeline.network.title')
          : item.failure ? attemptReason(item.failure, zh)
          : item.reason === 'refusal' ? t('timeline.refusalTitle') : t('timeline.errorTitle')}
      </span>
      {error ? (
        <div className="turn-network-detail" data-testid={`turn-network-error-${item.seq}`}>
          <span>{t(networkReason(error.code))}</span>
          <details>
            <summary>{t('timeline.network.details')}</summary>
            {t('timeline.network.diagnostic')} <code>{error.diagnostic_id}</code>{' '}
            <ToolCopyButton text={error.diagnostic_id} />
          </details>
        </div>
      ) : item.failure && (
        <div className="turn-network-detail">
          {item.partial && <div style={{whiteSpace:'pre-wrap',overflowWrap:'anywhere'}}>
            <strong>{zh ? '已保留部分回答' : 'Partial answer retained'}</strong>
            <p>{item.partial}</p>
          </div>}
          <details><summary>{t('timeline.network.details')}</summary>
            <code>{item.failure.diagnostic_id}</code> <ToolCopyButton text={item.failure.diagnostic_id} />
          </details>
        </div>
      )}
      {canContinue && continuation !== undefined && onRetry && (
        <div className="turn-network-detail">
          <label>{zh ? '请核对续写请求。发送可能产生新的模型费用。' : 'Review the new request. Model charges may apply.'}
            <textarea className="text-input" rows={4} style={{width:'100%'}} value={continuation}
              onChange={e => setContinuation(e.target.value)} />
          </label>
          <div className="turn-error-actions">
            <button type="button" className="btn sm" onClick={() => setContinuation(undefined)}>
              {zh ? '保留当前结果' : 'Keep current answer'}</button>
            <button type="button" className="btn primary sm" disabled={!continuation.trim()}
              onClick={() => { onRetry(continuation.trim()); setContinuation(undefined); }}>
              {zh ? '发送新请求' : 'Send new request'}</button>
          </div>
        </div>
      )}
      <div className="turn-error-actions">
        {canContinue && onRetry && continuation === undefined && (
          <button type="button" className="btn sm" onClick={prepareContinuation}>
            {zh ? '继续生成' : 'Continue answer'}</button>
        )}
        {item.reason === 'error' && onOpenModelsSettings && (
          <button
            type="button"
            className="btn ghost sm"
            data-testid={error ? 'open-network-settings' : undefined}
            onClick={() => error ? onOpenModelsSettings(error) : onOpenModelsSettings()}
          >
            <Settings2 size={13} />
            {error ? t('timeline.network.check') : t('timeline.network.models')}
          </button>
        )}
        {onRetry && (prompt || images.length > 0) && (
          <button type="button" className="turn-retry-inline-btn" onClick={retry}>
            <RotateCcw size={12} />
            <span>{error ? t('timeline.network.retry') : t('timeline.retryTurn')}</span>
          </button>
        )}
      </div>
    </div>
  );
}
