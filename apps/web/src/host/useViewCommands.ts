import { useCallback, useEffect, useLayoutEffect, useRef } from 'react';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

type Handler = (command: string) => void;

/** A mounted provider can keep its draft while its view is covered. */
export function useViewCommands(
  canvas: UiAssemblyViewDto | undefined,
  overlay: UiAssemblyViewDto | undefined,
  palette: () => void,
  settings: () => void,
  settingsOpen = false,
) {
  const listeners = useRef(new Map<string, Handler>());
  const active = useRef({ canvas, overlay, settingsOpen });
  useLayoutEffect(() => {
    active.current = { canvas, overlay, settingsOpen };
  }, [canvas, overlay, settingsOpen]);
  const isViewActive = useCallback(() => !active.current.overlay && !active.current.settingsOpen, []);
  const register = useCallback((id: string, handler: Handler) => {
    listeners.current.set(id, handler);
    return () => {
      if (listeners.current.get(id) === handler) listeners.current.delete(id);
    };
  }, []);
  const dispatch = useCallback((command: string) => {
    if (command === 'open-update-settings') return settings();
    if (active.current.settingsOpen) return;
    const { canvas, overlay } = active.current;
    if (!overlay && command === 'command-palette') return palette();
    if (command === 'open-settings') return settings();
    const view = overlay ?? canvas;
    if (view) listeners.current.get(view.plugin_id)?.(command);
  }, [palette, settings]);
  useEffect(() => window.agistackDesktop?.onMenuCommand?.(dispatch), [dispatch]);
  useEffect(() => {
    // Electron has a native accelerator. Only the browser needs a key listener.
    if (window.agistackDesktop?.onMenuCommand) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing || e.shiftKey || e.altKey || !(e.metaKey || e.ctrlKey)) return;
      if (e.key.toLowerCase() !== 'n') return;
      const view = active.current.overlay ?? active.current.canvas;
      if (view && listeners.current.has(view.plugin_id)) {
        e.preventDefault();
        dispatch('new-session');
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [dispatch]);
  return { register, isViewActive };
}
