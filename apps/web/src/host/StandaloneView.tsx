import { useLayoutEffect, useRef, type DragEvent, type ReactNode } from 'react';

import { HostCanvasRenderer, type HostCanvasRendererProps } from '@/host/HostCanvasRenderer';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

export function isStandalone(view: UiAssemblyViewDto): boolean {
  return view.view.nav_group === 'standalone' && view.view.renderer === 'client_module';
}

// The mounted canvas may have window-level file handlers. Only the active view receives drops.
function isolateDrag(event: DragEvent<HTMLDialogElement>): void {
  event.stopPropagation();
  if (event.dataTransfer?.files?.length || event.dataTransfer?.types?.includes('Files')) {
    event.preventDefault();
  }
}

/** Keep the original canvas mounted so its editor, attachments and scroll position survive. */
export function StandaloneView(props: HostCanvasRendererProps & {
  activePluginView: UiAssemblyViewDto; identity?: ReactNode; feedback?: ReactNode; blocked?: ReactNode;
}) {
  const { activePluginView: view, hostContext: host } = props;
  const container = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = container.current;
    const previous = document.activeElement;
    if (!dialog) return;
    if (dialog.showModal) dialog.showModal();
    else dialog.open = true;
    return () => {
      dialog.close?.();
      if (previous instanceof HTMLElement) queueMicrotask(() => previous.focus({ preventScroll: true }));
    };
  }, []);
  return (
    <dialog
      ref={container}
      aria-label={view.view.title}
      className="standalone-view"
      onDragEnter={isolateDrag}
      onDragLeave={isolateDrag}
      onDragOver={isolateDrag}
      onDrop={isolateDrag}
      onCancel={(event) => {
        event.preventDefault();
        host.onCloseView?.();
      }}
    >
      {props.identity}
      {props.blocked ?? <HostCanvasRenderer {...props} />}
      {props.feedback}
    </dialog>
  );
}
