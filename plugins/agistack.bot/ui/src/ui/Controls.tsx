import {
  useEffect, useId, useRef, useState,
  type JSX, type KeyboardEventHandler, type ReactNode, type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import {
  ESCAPE_PRIORITY, getFocusableElements, hasBlockingModal, isImeComposing,
  restoreElementFocus, useEscapeLayer, useOutsidePointerDown,
} from './motion';
import './tokens.css';

const svgProps = { width: 14, height: 14, viewBox: '0 0 20 20', fill: 'none', 'aria-hidden': true as const };
const ChevronDownSvg = () => <svg {...svgProps}><path d="M5.5 7.5L10 12l4.5-4.5" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" /></svg>;
const CheckSvg = () => <svg {...svgProps}><path d="M4.5 10.5l3.5 3.5 7.5-8" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" /></svg>;
const CloseSvg = () => <svg {...svgProps}><path d="M5.5 5.5l9 9M14.5 5.5l-9 9" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" /></svg>;
const SearchSvg = () => <svg {...svgProps}><circle cx="9" cy="9" r="5.5" stroke="currentColor" strokeWidth="1.6" /><path d="M13.2 13.2L16.5 16.5" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" /></svg>;

function createMenuKeyHandler(ref: RefObject<HTMLDivElement | null>): KeyboardEventHandler<HTMLDivElement> {
  return (event) => {
    if (isImeComposing(event) || (event.key !== 'ArrowDown' && event.key !== 'ArrowUp')) return;
    const items = getFocusableElements(ref.current);
    if (items.length === 0) return;
    event.preventDefault();
    const idx = items.indexOf(document.activeElement as HTMLElement);
    const nextIdx = idx === -1
      ? (event.key === 'ArrowDown' ? 0 : items.length - 1)
      : (idx + (event.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
    items[nextIdx]?.focus();
  };
}

function useMenuAutoFocus(ref: RefObject<HTMLDivElement | null>, open: boolean, preferSelected = false) {
  useEffect(() => {
    if (!open) return;
    const items = getFocusableElements(ref.current);
    const target = (preferSelected ? items.find((el) => el.getAttribute('aria-selected') === 'true') : null) ?? items[0];
    target?.focus({ preventScroll: true });
  }, [open, ref, preferSelected]);
}

export interface SwitchProps {
  checked: boolean; onChange: (next: boolean) => void; label: string;
  disabled?: boolean; className?: string; id?: string;
}

export function Switch({ checked, onChange, label, disabled = false, className = '', id }: SwitchProps): JSX.Element {
  return (
    <button
      id={id} type="button" role="switch" aria-checked={checked} aria-label={label}
      disabled={disabled} className={className ? `bt-switch ${className}` : 'bt-switch'}
      onClick={() => onChange(!checked)}
    >
      <span className="bt-switch-knob" aria-hidden="true" />
    </button>
  );
}

export interface SegmentedOption<T extends string> { value: T; label: ReactNode; disabled?: boolean; }
export interface SegmentedProps<T extends string> {
  value: T; options: ReadonlyArray<SegmentedOption<T>>; onChange: (next: T) => void;
  label: string; disabled?: boolean; className?: string;
}

export function Segmented<T extends string>({
  value, options, onChange, label, disabled = false, className = '',
}: SegmentedProps<T>): JSX.Element {
  const onKeyDown: KeyboardEventHandler<HTMLDivElement> = (event) => {
    if (isImeComposing(event) || disabled) return;
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    const enabled = options.filter((o) => !o.disabled);
    if (enabled.length <= 1) return;
    const idx = enabled.findIndex((o) => o.value === value);
    const next = enabled[(idx + (event.key === 'ArrowRight' ? 1 : -1) + enabled.length) % enabled.length];
    if (next) { event.preventDefault(); onChange(next.value); }
  };
  return (
    <div role="group" aria-label={label} className={className ? `bt-segmented ${className}` : 'bt-segmented'} onKeyDown={onKeyDown}>
      {options.map((opt) => (
        <button
          key={opt.value} type="button" className="bt-segmented-btn"
          aria-pressed={opt.value === value} disabled={disabled || opt.disabled}
          onClick={() => { if (!disabled && !opt.disabled && opt.value !== value) onChange(opt.value); }}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );
}

export interface SelectMenuOption<T extends string> { value: T; label: string; disabled?: boolean; }
export interface SelectMenuProps<T extends string> {
  value: T; options: ReadonlyArray<SelectMenuOption<T>>; onChange: (next: T) => void;
  label: string; placeholder?: string; disabled?: boolean; align?: 'start' | 'end'; className?: string;
}

export function SelectMenu<T extends string>({
  value, options, onChange, label, placeholder = 'Select', disabled = false, align = 'start', className = '',
}: SelectMenuProps<T>): JSX.Element {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const listId = useId();
  const selected = options.find((o) => o.value === value);

  const closeAndFocus = () => { setOpen(false); restoreElementFocus(triggerRef.current); };
  useEscapeLayer(closeAndFocus, open, ESCAPE_PRIORITY.SELECT_MENU, () => !hasBlockingModal(wrapRef.current));
  useOutsidePointerDown(wrapRef, open, () => setOpen(false));
  useMenuAutoFocus(listRef, open, true);

  return (
    <div ref={wrapRef} className={className ? `bt-menu-wrap ${className}` : 'bt-menu-wrap'}>
      <button
        ref={triggerRef} type="button" className="bt-select-trigger" aria-label={label}
        aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? listId : undefined}
        disabled={disabled} onClick={() => setOpen((v) => !v)}
        onKeyDown={(e) => {
          if (!open && !disabled && !isImeComposing(e) && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) {
            e.preventDefault(); setOpen(true);
          }
        }}
      >
        <span>{selected?.label ?? placeholder}</span>
        <ChevronDownSvg />
      </button>
      {open ? (
        <div ref={listRef} id={listId} role="listbox" aria-label={label} className="bt-menu" data-align={align} onKeyDown={createMenuKeyHandler(listRef)}>
          {options.map((opt) => (
            <button
              key={opt.value} type="button" role="option" aria-selected={opt.value === value}
              disabled={opt.disabled} className="bt-menu-item"
              onClick={() => { if (!opt.disabled) { closeAndFocus(); onChange(opt.value); } }}
            >
              <span>{opt.label}</span>
              {opt.value === value ? <CheckSvg /> : null}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

export interface PopoverMenuItem {
  id: string; label: string; icon?: ReactNode; danger?: boolean;
  disabled?: boolean; separatorBefore?: boolean; onSelect: () => void;
}
export interface PopoverMenuProps {
  trigger: (props: { open: boolean; toggle: () => void; ref: RefObject<HTMLButtonElement | null> }) => ReactNode;
  items: ReadonlyArray<PopoverMenuItem>; label: string; align?: 'start' | 'end';
  open?: boolean; onOpenChange?: (open: boolean) => void; className?: string;
}

export function PopoverMenu({
  trigger, items, label, align = 'start', open: controlledOpen, onOpenChange, className = '',
}: PopoverMenuProps): JSX.Element {
  const [innerOpen, setInnerOpen] = useState(false);
  const open = controlledOpen ?? innerOpen;
  const setOpen = (next: boolean) => { if (controlledOpen === undefined) setInnerOpen(next); onOpenChange?.(next); };
  const wrapRef = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);

  const closeAndFocus = () => { setOpen(false); restoreElementFocus(triggerRef.current); };
  useEscapeLayer(closeAndFocus, open, ESCAPE_PRIORITY.MENU, () => !hasBlockingModal(wrapRef.current));
  useOutsidePointerDown(wrapRef, open, () => setOpen(false));
  useMenuAutoFocus(menuRef, open);

  return (
    <div ref={wrapRef} className={className ? `bt-menu-wrap ${className}` : 'bt-menu-wrap'}>
      {trigger({ open, toggle: () => setOpen(!open), ref: triggerRef })}
      {open ? (
        <div ref={menuRef} role="menu" aria-label={label} className="bt-menu" data-align={align} onKeyDown={createMenuKeyHandler(menuRef)}>
          {items.map((item) => (
            <div key={item.id}>
              {item.separatorBefore ? <div className="bt-menu-sep" role="separator" /> : null}
              <button
                type="button" role="menuitem" disabled={item.disabled}
                data-danger={item.danger ? 'true' : undefined} className="bt-menu-item"
                onClick={() => { if (!item.disabled) { closeAndFocus(); item.onSelect(); } }}
              >
                <span>{item.label}</span>
                {item.icon}
              </button>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  );
}

function isTopmostModal(dialogEl: HTMLElement | null): boolean {
  if (typeof document === 'undefined' || !dialogEl) return true;
  if (document.querySelector('dialog[open]:not(.standalone-view)')) return false;
  for (const modal of document.querySelectorAll<HTMLElement>('[aria-modal="true"]')) {
    if (modal === dialogEl) continue;
    if (dialogEl.contains(modal)) return false;
    if (dialogEl.compareDocumentPosition(modal) & Node.DOCUMENT_POSITION_FOLLOWING) return false;
  }
  return true;
}

function resolveDialogPortalTarget(): HTMLElement | null {
  if (typeof document === 'undefined') return null;
  return (
    document.querySelector<HTMLElement>('dialog.standalone-view[open] [data-plugin="agistack.bot"]:not(.bt-dialog-mask)') ??
    document.querySelector<HTMLElement>('dialog.standalone-view[open]') ??
    document.body
  );
}

export interface DialogProps {
  open: boolean; onClose: () => void; title?: ReactNode; label?: string;
  size?: 'sm' | 'md' | 'lg' | 'console'; closeOnBackdrop?: boolean;
  restoreFocus?: boolean | RefObject<boolean>;
  initialFocusRef?: RefObject<HTMLElement | null>; footer?: ReactNode; className?: string; children: ReactNode;
}

export function Dialog({
  open, onClose, title, label, size = 'md', closeOnBackdrop = true,
  restoreFocus = true, initialFocusRef, footer, className = '', children,
}: DialogProps): JSX.Element | null {
  const dialogRef = useRef<HTMLDivElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const restoreFocusPropRef = useRef(restoreFocus);
  restoreFocusPropRef.current = restoreFocus;
  const titleId = useId();

  useEscapeLayer(onClose, open, ESCAPE_PRIORITY.DIALOG, () => isTopmostModal(dialogRef.current));

  useEffect(() => {
    if (!open || typeof document === 'undefined') return undefined;
    previousFocusRef.current = document.activeElement as HTMLElement | null;
    document.dispatchEvent(new Event('bot-modal-change'));
    const target = initialFocusRef?.current ?? getFocusableElements(dialogRef.current)[0] ?? dialogRef.current;
    target?.focus?.({ preventScroll: true });
    return () => {
      const cfg = restoreFocusPropRef.current;
      const shouldRestore = typeof cfg === 'boolean' ? cfg : cfg.current;
      if (shouldRestore) restoreElementFocus(previousFocusRef.current);
      previousFocusRef.current = null;
      queueMicrotask(() => document.dispatchEvent(new Event('bot-modal-change')));
    };
  }, [open, initialFocusRef]);

  const onKeyDown: KeyboardEventHandler<HTMLDivElement> = (event) => {
    if (event.key !== 'Tab' || isImeComposing(event)) return;
    event.stopPropagation();
    const focusables = getFocusableElements(dialogRef.current);
    if (focusables.length === 0) { event.preventDefault(); dialogRef.current?.focus({ preventScroll: true }); return; }
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const active = document.activeElement;
    if (active === dialogRef.current || !dialogRef.current?.contains(active)) {
      event.preventDefault(); (event.shiftKey ? last : first).focus(); return;
    }
    if (event.shiftKey && active === first) { event.preventDefault(); last.focus(); }
    else if (!event.shiftKey && active === last) { event.preventDefault(); first.focus(); }
  };

  if (!open) return null;
  const modal = (
    <div className="bt-dialog-mask" data-plugin="agistack.bot" onMouseDown={(e) => { e.stopPropagation(); if (closeOnBackdrop && e.target === e.currentTarget) onClose(); }}>
      <div
        ref={dialogRef} role="dialog" aria-modal="true"
        aria-label={title ? undefined : label} aria-labelledby={title ? titleId : undefined}
        tabIndex={-1} data-size={size} className={className ? `bt-dialog ${className}` : 'bt-dialog'}
        onKeyDown={onKeyDown}
      >
        {title ? (
          <div className="bt-dialog-head">
            <span id={titleId} className="bt-dialog-title">{title}</span>
            <button type="button" className="bt-dialog-close" aria-label="Close" onClick={onClose}><CloseSvg /></button>
          </div>
        ) : null}
        <div className="bt-dialog-body">{children}</div>
        {footer ? <div className="bt-dialog-foot">{footer}</div> : null}
      </div>
    </div>
  );
  const portalTarget = resolveDialogPortalTarget();
  return portalTarget ? createPortal(modal, portalTarget) : modal;
}

export interface HoverTipProps { content: ReactNode; delayMs?: number; placement?: 'top' | 'bottom'; className?: string; children: ReactNode; }
export function HoverTip({ content, delayMs = 380, placement = 'top', className = '', children }: HoverTipProps): JSX.Element {
  const [shown, setShown] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const tipId = useId();
  const clearTimer = () => { if (timerRef.current !== null) { clearTimeout(timerRef.current); timerRef.current = null; } };
  useEffect(() => clearTimer, []);
  const show = () => {
    clearTimer();
    if (delayMs <= 0) { setShown(true); return; }
    timerRef.current = setTimeout(() => { timerRef.current = null; setShown(true); }, delayMs);
  };
  const hide = () => { clearTimer(); setShown(false); };
  return (
    <span className={className ? `bt-tip-wrap ${className}` : 'bt-tip-wrap'} onMouseEnter={show} onMouseLeave={hide} onFocus={show} onBlur={hide} aria-describedby={shown ? tipId : undefined}>
      {children}
      {shown && content ? <span id={tipId} role="tooltip" className="bt-tip" data-placement={placement}>{content}</span> : null}
    </span>
  );
}

export function splitMiddleEllipsis(
  raw: string,
  { kind = 'auto', minLength = 12 }: { kind?: 'auto' | 'path' | 'id' | 'text'; minLength?: number } = {},
): { head: string; tail: string } {
  const text = String(raw ?? '');
  if (text.length <= minLength) return { head: text, tail: '' };
  if (kind === 'path' || (kind === 'auto' && /[\\/]/.test(text))) {
    const trimmed = text.replace(/[\\/]+$/, '');
    const sep = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
    if (sep > 0 && sep < text.length - 1 && text.length - sep <= 24) return { head: text.slice(0, sep), tail: text.slice(sep) };
  }
  const keep = Math.min(12, Math.max(4, Math.floor(text.length * 0.35)));
  return { head: text.slice(0, text.length - keep), tail: text.slice(text.length - keep) };
}

export interface MiddleEllipsisProps { text: string; kind?: 'auto' | 'path' | 'id' | 'text'; minLength?: number; className?: string; title?: string | null; }
export function MiddleEllipsis({ text, kind = 'auto', minLength = 12, className = '', title }: MiddleEllipsisProps): JSX.Element {
  const { head, tail } = splitMiddleEllipsis(text, { kind, minLength });
  const resolvedTitle = title === null ? undefined : (title ?? text);
  const classes = className ? `bt-mid-ellipsis ${className}` : 'bt-mid-ellipsis';
  if (!tail) return <span className={classes} title={resolvedTitle}>{text}</span>;
  return <span className={classes} title={resolvedTitle}><span className="bt-mid-head">{head}</span><span className="bt-mid-tail">{tail}</span></span>;
}

export interface EmptyStateProps { icon?: ReactNode; title: ReactNode; description?: ReactNode; action?: ReactNode; className?: string; }
export function EmptyState({ icon, title, description, action, className = '' }: EmptyStateProps): JSX.Element {
  return (
    <div className={className ? `bt-empty ${className}` : 'bt-empty'}>
      {icon}<div className="bt-empty-title">{title}</div>
      {description ? <div className="bt-empty-desc">{description}</div> : null}{action}
    </div>
  );
}

export interface SearchInputProps {
  value: string; onChange: (next: string) => void; placeholder?: string; label?: string;
  autoFocus?: boolean; disabled?: boolean; className?: string;
  inputRef?: RefObject<HTMLInputElement | null>; onKeyDown?: KeyboardEventHandler<HTMLInputElement>;
}
export function SearchInput({
  value, onChange, placeholder = 'Search', label, autoFocus = false, disabled = false, className = '', inputRef, onKeyDown,
}: SearchInputProps): JSX.Element {
  const innerRef = useRef<HTMLInputElement>(null);
  const resolvedRef = inputRef ?? innerRef;
  return (
    <div className={className ? `bt-search ${className}` : 'bt-search'}>
      <span className="bt-search-ico" aria-hidden="true"><SearchSvg /></span>
      <input
        ref={resolvedRef} type="search" className="bt-search-input" value={value} placeholder={placeholder}
        aria-label={label ?? placeholder} autoFocus={autoFocus} disabled={disabled} spellCheck={false}
        onChange={(e) => onChange(e.target.value)} onKeyDown={onKeyDown}
      />
      {value && !disabled ? (
        <button type="button" className="bt-search-clear" aria-label="Clear search" onClick={() => { onChange(''); resolvedRef.current?.focus(); }}><CloseSvg /></button>
      ) : null}
    </div>
  );
}
