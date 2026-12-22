import { useLayoutEffect, type RefObject } from 'react';

/** Fit the menu beside its trigger in both centered and bottom-docked composers. */
export function usePlusMenuPosition(
  open: boolean,
  trigger: RefObject<HTMLButtonElement | null>,
  panel: RefObject<HTMLDivElement | null>,
) {
  useLayoutEffect(() => {
    const button = trigger.current;
    const menu = panel.current;
    if (!open || !button || !menu) return;
    const fit = () => {
      const box = button.getBoundingClientRect();
      const above = box.top >= window.innerHeight - box.bottom;
      const space = above ? box.top : window.innerHeight - box.bottom;
      menu.style.maxHeight = Math.max(0, space - 16) + 'px';
      menu.style.left = Math.max(8, Math.min(box.left, window.innerWidth - menu.offsetWidth - 8)) + 'px';
      menu.style.top = above ? 'auto' : box.bottom + 6 + 'px';
      menu.style.bottom = above ? window.innerHeight - box.top + 6 + 'px' : 'auto';
    };
    fit();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(fit);
    const dock = button.closest('footer');
    if (dock) observer?.observe(dock);
    window.addEventListener('resize', fit);
    window.addEventListener('scroll', fit, true);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', fit);
      window.removeEventListener('scroll', fit, true);
    };
  }, [open, trigger, panel]);
}
