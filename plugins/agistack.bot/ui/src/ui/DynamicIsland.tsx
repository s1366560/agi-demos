import {
  Fragment, useEffect, useLayoutEffect, useRef, useState,
  type CSSProperties, type JSX, type ReactNode,
} from 'react';
import {
  ESCAPE_PRIORITY, hasBlockingModal, isImeComposing, isTypingTarget,
  restoreElementFocus, useEscapeLayer, useOutsidePointerDown,
} from './motion';
import './tokens.css';
import './DynamicIsland.css';

const ChevronDownSvg = () => (
  <svg width="14" height="14" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M5.5 7.5L10 12l4.5-4.5" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
  </svg>
);
const ChevronLeftSvg = () => (
  <svg width="14" height="14" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M12.5 5.5L8 10l4.5 4.5" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" />
  </svg>
);
const ChevronRightSvg = () => (
  <svg width="14" height="14" viewBox="0 0 20 20" fill="none" aria-hidden="true">
    <path d="M7.5 5.5L12 10l-4.5 4.5" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" />
  </svg>
);

export interface IslandNoticeProps { shown: boolean; icon?: ReactNode; label: ReactNode; className?: string; }

export function IslandNotice({ shown, icon, label, className = '' }: IslandNoticeProps): JSX.Element {
  const innerRef = useRef<HTMLSpanElement>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => { if (shown) setWidth(innerRef.current?.scrollWidth ?? 0); }, [shown, label]);
  const noticeStyle = width > 0 ? ({ '--bt-mem-w': `${width}px` } as CSSProperties) : undefined;
  return (
    <span
      className={className ? `bt-island-notice ${className}` : 'bt-island-notice'}
      data-shown={shown ? 'true' : undefined} style={noticeStyle} role="status" aria-live="polite"
    >
      <span ref={innerRef} className="bt-island-notice-in">
        {icon ? <span className="bt-island-notice-ico" aria-hidden="true">{icon}</span> : null}
        <span>{label}</span>
      </span>
    </span>
  );
}

export interface IslandPodProps {
  dotTone?: 'accent' | 'star' | 'warn' | 'danger' | 'green';
  icon?: ReactNode; label: ReactNode; meta?: ReactNode; count?: ReactNode;
  faces?: ReactNode; action?: ReactNode; open?: boolean; expandable?: boolean;
  onClick?: () => void; panel?: ReactNode; className?: string;
}

export function IslandPod({
  dotTone, icon, label, meta, count, faces, action,
  open = false, expandable = true, onClick, panel, className = '',
}: IslandPodProps): JSX.Element {
  const interactive = typeof onClick === 'function';
  const barClass = className ? `bt-island-pod-bar ${className}` : 'bt-island-pod-bar';
  const content = (
    <>
      {dotTone ? <span className="bt-island-pod-dot" data-tone={dotTone} aria-hidden="true" /> : null}
      {icon ? <span className="bt-island-pod-ico" aria-hidden="true">{icon}</span> : null}
      <span className="bt-island-pod-label">{label}</span>
      {meta ? <span className="bt-island-pod-meta">{meta}</span> : null}
      {count !== null && count !== undefined ? <span className="bt-island-pod-count">{count}</span> : null}
      {faces}
      {expandable && interactive ? <span className="bt-island-pod-chev" aria-hidden="true"><ChevronDownSvg /></span> : null}
    </>
  );
  const bar = interactive
    ? <button type="button" className={barClass} aria-expanded={expandable ? open : undefined} onClick={onClick}>{content}</button>
    : <div className={barClass}>{content}</div>;
  return (
    <div className="bt-island-pod" data-open={open ? 'true' : undefined}>
      <div className="bt-island-pod-row">
        {bar}
        {action ? <span className="bt-island-pod-action">{action}</span> : null}
      </div>
      {open && panel ? <div className="bt-island-slot">{panel}</div> : null}
    </div>
  );
}

export interface IslandPanelProps { label: string; footer?: ReactNode; className?: string; children: ReactNode; }

export function IslandPanel({ label, footer, className = '', children }: IslandPanelProps): JSX.Element {
  return (
    <div role="region" aria-label={label} className={className ? `bt-island-panel ${className}` : 'bt-island-panel'}>
      <div className="bt-island-panel-body">{children}</div>
      {footer ? <div className="bt-island-panel-foot">{footer}</div> : null}
    </div>
  );
}

export interface IslandPagerProps {
  count: number; index: number; onStep: (delta: -1 | 1) => void;
  onSelect?: (index: number) => void; label?: string; keyboard?: boolean; className?: string;
}

export function IslandPager({
  count, index, onStep, onSelect, label = 'Items', keyboard = true, className = '',
}: IslandPagerProps): JSX.Element | null {
  const stepRef = useRef(onStep);
  stepRef.current = onStep;

  useEffect(() => {
    if (!keyboard || count <= 1 || typeof window === 'undefined') return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || isImeComposing(event)) return;
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
      if (isTypingTarget(event.target)) return;
      const targetEl = event.target instanceof Element ? event.target : null;
      if (targetEl?.closest('[role="dialog"],[role="alertdialog"],dialog[open]:not(.standalone-view),[role="slider"],[role="listbox"],[role="menu"]')) return;
      if (hasBlockingModal()) return;
      event.preventDefault();
      stepRef.current(event.key === 'ArrowLeft' ? -1 : 1);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [keyboard, count]);

  if (count <= 1) return null;
  return (
    <div role="group" aria-label={label} className={className ? `bt-island-pager ${className}` : 'bt-island-pager'}>
      <button type="button" className="bt-island-page-btn" aria-label="Previous" onClick={() => onStep(-1)}>
        <ChevronLeftSvg />
      </button>
      {onSelect ? (
        <span className="bt-island-page-dots" aria-hidden="true">
          {Array.from({ length: count }, (_, i) => (
            <button
              key={i} type="button" tabIndex={-1} className="bt-island-page-dot"
              data-active={i === index ? 'true' : undefined} onClick={() => onSelect(i)}
            />
          ))}
        </span>
      ) : null}
      <span className="bt-island-page-num">{index + 1}/{count}</span>
      <button type="button" className="bt-island-page-btn" aria-label="Next" onClick={() => onStep(1)}>
        <ChevronRightSvg />
      </button>
    </div>
  );
}

export interface IslandPodEntry { id: string; node: ReactNode; open?: boolean; }
export interface DynamicIslandProps {
  pill?: ReactNode; pods?: ReadonlyArray<IslandPodEntry | null | false | undefined>;
  compactBadge?: ReactNode; hoverReveal?: boolean; expanded?: boolean;
  dismissible?: boolean; onClose?: () => void; label?: string; className?: string;
}

function isVisiblePod(entry: IslandPodEntry | null | false | undefined): entry is IslandPodEntry {
  return typeof entry === 'object' && entry !== null && entry.node !== null && entry.node !== undefined;
}

export function DynamicIsland({
  pill, pods = [], compactBadge, hoverReveal = false,
  expanded = false, dismissible = false, onClose, label = 'Conversation status', className = '',
}: DynamicIslandProps): JSX.Element {
  const islandRef = useRef<HTMLDivElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);
  const [hovered, setHovered] = useState(false);

  const visiblePods = pods.filter(isVisiblePod);
  const hasPods = visiblePods.length > 0;
  const anyOpen = expanded || visiblePods.some((entry) => entry.open === true);
  const compact = hoverReveal && hasPods && !anyOpen && !hovered;
  const hasVisiblePods = !compact && hasPods;
  const canDismiss = (anyOpen || dismissible) && typeof onClose === 'function';

  useEffect(() => {
    if (anyOpen && !wasOpenRef.current && typeof document !== 'undefined') {
      previousFocusRef.current = document.activeElement as HTMLElement | null;
    } else if (!anyOpen && wasOpenRef.current) {
      const active = typeof document !== 'undefined' ? document.activeElement : null;
      const shouldRestore = !active || active === document.body || active === document.documentElement || Boolean(islandRef.current?.contains(active));
      if (shouldRestore) restoreElementFocus(previousFocusRef.current);
      previousFocusRef.current = null;
    }
    wasOpenRef.current = anyOpen;
  }, [anyOpen]);

  useEffect(() => () => { if (wasOpenRef.current) restoreElementFocus(previousFocusRef.current); }, []);
  useEscapeLayer(() => { onClose?.(); }, canDismiss, ESCAPE_PRIORITY.ISLAND, () => !hasBlockingModal());
  useOutsidePointerDown(
    islandRef,
    canDismiss,
    () => { if (!hasBlockingModal()) onClose?.(); },
    '.bt-dialog-mask,[aria-modal="true"],dialog[open]:not(.standalone-view),[role="alertdialog"]',
  );

  const hasTop = (pill !== null && pill !== undefined) || Boolean(compact && compactBadge);
  return (
    <div
      ref={islandRef} role="region" aria-label={label}
      className={className ? `bt-island ${className}` : 'bt-island'}
      data-open={anyOpen ? 'true' : undefined}
      data-compact={compact ? 'true' : undefined}
      data-has-pods={hasVisiblePods ? 'true' : 'false'}
      onMouseEnter={hoverReveal ? () => setHovered(true) : undefined}
      onMouseLeave={hoverReveal ? () => setHovered(false) : undefined}
    >
      {hasTop ? <div className="bt-island-top">{pill}{compact ? compactBadge : null}</div> : null}
      {hasVisiblePods ? (
        <div className="bt-island-pods">
          {visiblePods.map((entry, idx) => (
            <Fragment key={entry.id}>
              {idx > 0 ? <span className="bt-island-sep" aria-hidden="true" /> : null}
              {entry.node}
            </Fragment>
          ))}
        </div>
      ) : null}
    </div>
  );
}
