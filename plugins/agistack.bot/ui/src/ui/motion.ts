import { useEffect, useRef, useState, type RefObject } from 'react';

export const MOTION_EASE = {
  shape: 'var(--bt-ease-shape)',
  slide: 'var(--bt-ease-slide)',
  pop: 'var(--bt-ease-pop)',
} as const;

export const MOTION_DURATION_MS = {
  fast: 120,
  shape: 240,
  slide: 200,
  pop: 180,
} as const;

export const ESCAPE_PRIORITY = {
  ISLAND: 10,
  COMPOSER_MENU: 15,
  DIALOG: 20,
  MENU: 30,
  SELECT_MENU: 35,
} as const;

type KeyEventLike = {
  key?: string;
  keyCode?: number;
  isComposing?: boolean;
  nativeEvent?: { isComposing?: boolean; keyCode?: number };
};

export function isImeComposing(event: KeyEventLike): boolean {
  return Boolean(
    event.isComposing ||
      event.nativeEvent?.isComposing ||
      event.keyCode === 229 ||
      event.nativeEvent?.keyCode === 229,
  );
}

export function isTypingTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== 'object') return false;
  const el = target as HTMLElement;
  const tag = el.tagName?.toUpperCase();
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (el.isContentEditable) return true;
  const ce = el.getAttribute?.('contenteditable');
  if (ce === '' || ce === 'true' || ce === 'plaintext-only') return true;
  return Boolean(el.closest?.('[contenteditable="true"], [contenteditable=""]'));
}

export const BLOCKING_MODAL_SELECTOR =
  '[aria-modal="true"], dialog[open]:not(.standalone-view), [role="alertdialog"]';

export function hasBlockingModal(scope?: HTMLElement | null): boolean {
  if (typeof document === 'undefined') return false;
  for (const modal of document.querySelectorAll<HTMLElement>(BLOCKING_MODAL_SELECTOR)) {
    if (scope && modal.contains(scope)) continue;
    return true;
  }
  return false;
}

export function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  return Boolean(window.matchMedia('(prefers-reduced-motion: reduce)').matches);
}

export function usePrefersReducedMotion(): boolean {
  const [reduced, setReduced] = useState<boolean>(() => prefersReducedMotion());

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
      return undefined;
    }
    const query = window.matchMedia('(prefers-reduced-motion: reduce)');
    const sync = () => setReduced(Boolean(query.matches));
    sync();
    if (typeof query.addEventListener === 'function') {
      query.addEventListener('change', sync);
      return () => query.removeEventListener('change', sync);
    }
    if (typeof query.addListener === 'function') {
      query.addListener(sync);
      return () => query.removeListener(sync);
    }
    return undefined;
  }, []);

  return reduced;
}

interface EscapeEntry {
  priority: number;
  handler: { current: () => void };
  shouldHandle: { current: (() => boolean) | undefined };
}

const escapeStack: EscapeEntry[] = [];
let escapeListening = false;

function topEscapeEntry(): EscapeEntry | null {
  let top: EscapeEntry | null = null;
  for (const entry of escapeStack) {
    if (entry.shouldHandle.current && !entry.shouldHandle.current()) continue;
    if (top === null || entry.priority >= top.priority) top = entry;
  }
  return top;
}

function handleGlobalEscape(event: KeyboardEvent) {
  if (event.defaultPrevented || event.key !== 'Escape' || isImeComposing(event)) return;
  const top = topEscapeEntry();
  if (!top) return;
  event.preventDefault();
  event.stopPropagation();
  top.handler.current();
}

function ensureEscapeListener() {
  if (escapeListening || typeof document === 'undefined') return;
  escapeListening = true;
  document.addEventListener('keydown', handleGlobalEscape, false);
}

function releaseEscapeListenerIfEmpty() {
  if (!escapeListening || escapeStack.length > 0 || typeof document === 'undefined') return;
  escapeListening = false;
  document.removeEventListener('keydown', handleGlobalEscape, false);
}

/**
 * Registers an IME-safe Escape handler in the shared priority stack.
 * Only the top-most (highest priority, newest) active layer closes per Escape press.
 */
export function useEscapeLayer(
  onClose: () => void,
  active: boolean,
  priority: number,
  shouldHandle?: () => boolean,
) {
  const handler = useRef(onClose);
  handler.current = onClose;
  const guard = useRef(shouldHandle);
  guard.current = shouldHandle;

  useEffect(() => {
    if (!active) return undefined;
    const entry: EscapeEntry = { priority, handler, shouldHandle: guard };
    escapeStack.push(entry);
    ensureEscapeListener();
    return () => {
      const idx = escapeStack.indexOf(entry);
      if (idx !== -1) escapeStack.splice(idx, 1);
      releaseEscapeListenerIfEmpty();
    };
  }, [active, priority]);
}

export function useOutsidePointerDown(
  ref: RefObject<HTMLElement | null>,
  active: boolean,
  onOutside: (event: PointerEvent) => void,
  ignoreSelector?: string,
) {
  const handler = useRef(onOutside);
  handler.current = onOutside;

  useEffect(() => {
    if (!active || typeof document === 'undefined') return undefined;
    const onDown = (event: PointerEvent) => {
      const target = event.target as Element | null;
      if (!target || ref.current?.contains(target)) return;
      if (ignoreSelector && target.closest?.(ignoreSelector)) return;
      handler.current(event);
    };
    document.addEventListener('pointerdown', onDown, true);
    return () => document.removeEventListener('pointerdown', onDown, true);
  }, [ref, active, ignoreSelector]);
}

const FOCUSABLE_SELECTOR =
  'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

export function getFocusableElements(container: HTMLElement | null): HTMLElement[] {
  if (!container) return [];
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    (el) => !el.hasAttribute('hidden') && el.tabIndex >= 0,
  );
}

export function restoreElementFocus(target: HTMLElement | null | undefined) {
  if (target && target.isConnected && typeof target.focus === 'function') {
    target.focus({ preventScroll: true });
  }
}
