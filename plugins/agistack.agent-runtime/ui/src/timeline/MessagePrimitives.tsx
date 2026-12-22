import React, { useEffect, useRef, useState } from 'react';
import {
  Check,
  Copy,
  Download,
  FileText,
  GitFork,
  Pencil,
  RotateCcw,
  Sparkles,
  X,
} from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { useAttachmentUrl } from '@agistack/ui-primitives';
import { useCopyAction } from '../media';

import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { TokenUsageDto } from '@agistack/plugin-contracts/generated/TokenUsageDto';

export function formatMessageClock(timestampMs?: number): string {
  if (!timestampMs || !Number.isFinite(timestampMs) || timestampMs <= 0) return '';
  const d = new Date(timestampMs);
  const hh = String(d.getHours()).padStart(2, '0');
  const mm = String(d.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

export function formatCompactTokens(count: number): string {
  if (count >= 1_000_000) return `${(count / 1_000_000).toFixed(1)}M`;
  if (count >= 1_000) return `${(count / 1_000).toFixed(1)}k`;
  return String(count);
}

/**
 * Dual-layer 105-degree sweep shimmer text aligned with deepseek-harness `TextShimmer`.
 * Automatically degrades to plain text when `active` is false or `prefers-reduced-motion` is set.
 */
export function TextShimmer({
  children,
  active = true,
  className = '',
}: {
  children: React.ReactNode;
  active?: boolean;
  className?: string;
}): React.JSX.Element {
  return (
    <span className={`text-shimmer ${active ? 'active' : ''} ${className}`.trim()}>
      {children}
    </span>
  );
}

/**
 * 28px bottom running status strip matching `TurnTail` height for zero layout jump.
 * Holds an invisible 28px placeholder briefly after completion while TurnTail settles.
 */
export function RunningStatus({
  active,
  startedAtMs,
  phase = 'working',
}: {
  active: boolean;
  startedAtMs?: number;
  phase?: 'working' | 'thinking';
}): React.JSX.Element | null {
  const { t, formatDuration } = useI18n();
  const [holding, setHolding] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const wasActiveRef = useRef(active);

  useEffect(() => {
    if (active) {
      wasActiveRef.current = true;
      setHolding(false);
      setNowMs(Date.now());
      const timer = setInterval(() => setNowMs(Date.now()), 1000);
      return () => clearInterval(timer);
    }
    if (wasActiveRef.current) {
      wasActiveRef.current = false;
      setHolding(true);
      const holdTimer = setTimeout(() => setHolding(false), 180);
      return () => clearTimeout(holdTimer);
    }
    return undefined;
  }, [active]);

  if (!active && !holding) return null;

  const elapsedMs = startedAtMs && startedAtMs > 0 ? Math.max(0, nowMs - startedAtMs) : 0;
  const label = phase === 'thinking' ? t('timeline.runningThinking') : t('timeline.runningWorking');
  const display =
    elapsedMs >= 1000
      ? t('timeline.runningElapsed', { label, elapsed: formatDuration(elapsedMs) })
      : label;

  return (
    <div
      className={`running-status-bar ${holding ? 'holding' : ''}`}
      data-testid="running-status"
      aria-live="polite"
    >
      <span className="running-status-mark" aria-hidden="true">
        <Sparkles size={13} />
      </span>
      <TextShimmer active={active} className="running-status-text">
        {display}
      </TextShimmer>
    </div>
  );
}

/**
 * Renders user image thumbnails and file attachment cards ABOVE the user bubble,
 * matching deepseek-harness user attachment layout (single image <= 240px, multi 64x64 tiles).
 */
export function UserAttachments({
  imageIds,
  attachmentMetaById,
}: {
  imageIds: readonly string[];
  attachmentMetaById?: ReadonlyMap<string, AttachmentMetaDto>;
}): React.JSX.Element | null {
  const [lightbox, setLightbox] = useState<{ id:string; src: string; alt: string } | null>(null);
  const attachmentUrl = useAttachmentUrl();
  if (!attachmentUrl || imageIds.length === 0) return null;

  const Preview=attachmentUrl.Preview;
  const imageEntries: Array<{ id: string; name: string }> = [];
  const fileEntries: Array<{ id: string; name: string; mime: string }> = [];

  for (const id of imageIds) {
    const meta = attachmentMetaById?.get(id);
    const mime = meta?.mime_type ?? 'image/png';
    const name = meta?.filename || id;
    if (mime.startsWith('image/')) {
      imageEntries.push({
        id,
        name,
      });
    } else {
      fileEntries.push({ id, name, mime });
    }
  }

  const singleImage = imageEntries.length === 1 && fileEntries.length === 0;

  return (
    <>
      <div className="user-attachments" data-testid="user-attachments">
        {imageEntries.length > 0 && (
          <div className={`user-image-grid ${singleImage ? 'single' : 'multi'}`}>
            {imageEntries.map((img) => {
              const thumb=(src?:string) => <button
                key={img.id}
                type="button"
                className={`user-image-tile ${singleImage ? 'single' : 'multi'}`}
                disabled={!src}
                onClick={() => src && setLightbox({ id:img.id, src, alt: img.name })}
                title={img.name}
              >
                <img src={src} alt={img.name} />
              </button>;
              return Preview ? <Preview key={img.id} id={img.id}>{thumb}</Preview> : thumb(attachmentUrl(img.id));
            })}
          </div>
        )}
        {fileEntries.length > 0 && (
          <div className="user-file-grid">
            {fileEntries.map((file) => {
              const label=<><FileText size={14} /><span className="user-file-name">{file.name}</span></>;
              return attachmentUrl.download ? <button key={file.id} className="user-file-card" type="button"
                onClick={()=>attachmentUrl.download?.(file.id,file.name)}>{label}</button>
                : <a key={file.id} className="user-file-card" href={attachmentUrl(file.id)}
                  target="_blank" rel="noreferrer">{label}</a>;
            })}
          </div>
        )}
      </div>

      {lightbox && (
        <div
          className="lightbox-backdrop"
          role="dialog"
          aria-label={`Image preview ${lightbox.alt}`}
          onClick={() => setLightbox(null)}
        >
          <div className="lightbox-card" onClick={(e) => e.stopPropagation()}>
            <div className="card-title">
              <span className="mono">{lightbox.alt}</span>
              <div style={{ display: 'flex', gap: 6 }}>
                {attachmentUrl.download ? (
                  <button type="button" className="btn sm" onClick={()=>attachmentUrl.download?.(lightbox.id,lightbox.alt)}>
                    <Download size={12} /> Download
                  </button>
                ) : <a
                  className="btn sm"
                  href={lightbox.src}
                  download={lightbox.alt}
                  style={{ textDecoration: 'none' }}
                >
                  <Download size={12} />
                  Download
                </a>}
                <button
                  type="button"
                  className="btn sm"
                  onClick={() => setLightbox(null)}
                >
                  <X size={12} />
                  Close
                </button>
              </div>
            </div>
            <img src={lightbox.src} alt={lightbox.alt} className="lightbox-img" />
          </div>
        </div>
      )}
    </>
  );
}

/**
 * Clickable token usage summary pill with breakdown popover for completed turns.
 */
export function TurnUsagePopover({ usage }: { usage: TokenUsageDto }): React.JSX.Element {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return undefined;
    const onDocDown = (ev: MouseEvent): void => {
      if (wrapRef.current && !wrapRef.current.contains(ev.target as Node)) {
        setOpen(false);
      }
    };
    const onKey = (ev: KeyboardEvent): void => {
      if (ev.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onDocDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDocDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [open]);

  const total = usage.prompt_tokens + usage.completion_tokens;
  const cacheHitRate =
    usage.cached_tokens > 0 && usage.prompt_tokens > 0
      ? Math.min(100, Math.round((usage.cached_tokens / usage.prompt_tokens) * 100))
      : null;

  return (
    <div ref={wrapRef} className="usage-popover-wrap">
      <button
        type="button"
        className="msg-action-pill mono"
        aria-expanded={open}
        aria-label={t('timeline.usageTitle')}
        title={t('timeline.usageTitle')}
        onClick={() => setOpen((v) => !v)}
        data-testid="turn-usage-pill"
      >
        {formatCompactTokens(total)} tok
      </button>
      {open && (
        <div className="usage-popover-card" role="dialog" aria-label={t('timeline.usageTitle')}>
          <div className="usage-popover-title">{t('timeline.usageTitle')}</div>
          <div className="usage-popover-row">
            <span>{t('timeline.usagePrompt')}</span>
            <span className="mono">{usage.prompt_tokens.toLocaleString()}</span>
          </div>
          <div className="usage-popover-row">
            <span>{t('timeline.usageCompletion')}</span>
            <span className="mono">{usage.completion_tokens.toLocaleString()}</span>
          </div>
          {usage.cached_tokens > 0 && (
            <div className="usage-popover-row">
              <span>{t('timeline.usageCacheRead')}</span>
              <span className="mono">{usage.cached_tokens.toLocaleString()}</span>
            </div>
          )}
          {cacheHitRate !== null && (
            <div className="usage-popover-row">
              <span>{t('timeline.usageCacheHitRate')}</span>
              <span className="mono">{cacheHitRate}%</span>
            </div>
          )}
          {usage.cache_write_tokens > 0 && (
            <div className="usage-popover-row">
              <span>{t('timeline.usageCacheWrite')}</span>
              <span className="mono">{usage.cache_write_tokens.toLocaleString()}</span>
            </div>
          )}
          <div className="usage-popover-row total">
            <span>{t('timeline.usageTotal')}</span>
            <span className="mono">{total.toLocaleString()}</span>
          </div>
        </div>
      )}
    </div>
  );
}

/**
 * Quiet Studio hover action strip aligned with deepseek-harness `MessageIconActions`.
 * Fixed 28px height prevents layout shift when fading in on hover.
 */
export function MessageIconActions({
  variant,
  copyText,
  timestampMs,
  alwaysVisible,
  onFork,
  onRetry,
  onEditPrompt,
  usage,
}: {
  variant: 'user' | 'assistant';
  copyText: string;
  timestampMs?: number;
  alwaysVisible: boolean;
  onFork?: () => void;
  onRetry?: () => void;
  onEditPrompt?: () => void;
  usage?: TokenUsageDto | null;
}): React.JSX.Element {
  const { t } = useI18n();
  const {copied,handleCopy}=useCopyAction(copyText);

  const clock = formatMessageClock(timestampMs);

  if (variant === 'user') {
    return (
      <div className={`msg-icon-actions user ${alwaysVisible ? 'visible' : ''}`}>
        {clock && <span className="msg-action-time mono">{clock}</span>}
        {onEditPrompt && copyText && (
          <button
            type="button"
            className="msg-action-btn"
            title={t('timeline.reusePrompt')}
            aria-label={t('timeline.reusePrompt')}
            onClick={onEditPrompt}
          >
            <Pencil size={13} />
          </button>
        )}
        {copyText && (
          <button
            type="button"
            className="msg-action-btn"
            title={copied ? t('common.copied') : t('common.copy')}
            aria-label={t('common.copy')}
            onClick={handleCopy}
          >
            {copied ? <Check size={13} /> : <Copy size={13} />}
          </button>
        )}
      </div>
    );
  }

  return (
    <div className={`msg-icon-actions assistant ${alwaysVisible ? 'visible' : ''}`}>
      {copyText && (
        <button
          type="button"
          className="msg-action-btn"
          title={copied ? t('common.copied') : t('common.copy')}
          aria-label={t('common.copy')}
          onClick={handleCopy}
        >
          {copied ? <Check size={13} /> : <Copy size={13} />}
        </button>
      )}
      {onRetry && (
        <button
          type="button"
          className="msg-action-btn"
          title={t('timeline.retryTurn')}
          aria-label={t('timeline.retryTurn')}
          onClick={onRetry}
        >
          <RotateCcw size={13} />
        </button>
      )}
      {onFork && (
        <button
          type="button"
          className="msg-action-btn"
          title={t('timeline.forkTurn')}
          aria-label={t('timeline.forkTurn')}
          onClick={onFork}
        >
          <GitFork size={13} />
        </button>
      )}
      {usage && <TurnUsagePopover usage={usage} />}
      {clock && <span className="msg-action-time mono">{clock}</span>}
    </div>
  );
}
