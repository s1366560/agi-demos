import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Ellipsis } from 'lucide-react';

interface ActionPopoverProps {
  label: string;
  trigger?: ReactNode;
  children: (close: () => void) => ReactNode;
}

/** A non-modal action panel usable inside scrolling sidebars and the input dock. */
export function ActionPopover({ label, trigger, children }: ActionPopoverProps) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const close = () => {
    setOpen(false);
    anchor.current?.focus();
  };
  useLayoutEffect(() => {
    const button = anchor.current;
    const popup = panel.current;
    if (!open || !button || !popup) return;
    const fit = () => {
      const bounds = button.getBoundingClientRect();
      const height = popup.offsetHeight;
      const above = bounds.bottom + height + 12 > window.innerHeight;
      popup.style.left = Math.max(6, Math.min(window.innerWidth - popup.offsetWidth - 6,
        bounds.right - popup.offsetWidth)) + 'px';
      popup.style.top = Math.max(6, above ? bounds.top - height - 4 : bounds.bottom + 4) + 'px';
    };
    fit();
    popup.querySelector<HTMLElement>('button, a, select, input, [tabindex]')?.focus({ preventScroll: true });
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(fit);
    observer?.observe(popup);
    window.addEventListener('resize', fit);
    window.addEventListener('scroll', fit, true);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', fit);
      window.removeEventListener('scroll', fit, true);
    };
  }, [open]);
  useEffect(() => {
    if (!open) return;
    const outside = (event: Event) => {
      const element = event.target as Node;
      if (!anchor.current?.contains(element) && !panel.current?.contains(element)) setOpen(false);
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('focusin', outside);
    return () => {
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('focusin', outside);
    };
  }, [open]);
  return <>
    <button ref={anchor} type="button" className="session-action-btn" aria-label={label}
      title={label} aria-expanded={open} aria-controls={open ? id : undefined}
      onClick={() => setOpen(!open)}>
      {trigger ?? <Ellipsis size={16} />}
    </button>
    {open && <div id={id} ref={panel} className="session-action-panel" role="group" aria-label={label}
      onKeyDown={event => {
        if (event.nativeEvent.isComposing) return;
        if (event.key === 'Escape') { event.stopPropagation(); event.preventDefault(); close(); }
        if (event.target instanceof HTMLSelectElement || event.target instanceof HTMLInputElement) return;
        if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
          event.preventDefault();
          const actions = Array.from(event.currentTarget.querySelectorAll<HTMLElement>('button:not(:disabled), a, select'));
          const index = actions.indexOf(event.target as HTMLElement);
          actions[(index + (event.key === 'ArrowDown' ? 1 : -1) + actions.length) % actions.length]?.focus();
        }
      }}>
      {children(close)}
    </div>}
  </>;
}
