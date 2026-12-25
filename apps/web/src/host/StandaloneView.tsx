import { focusSurface } from '@/host/frame/focus';
import { useLayoutEffect, useMemo, useRef, useState, type DragEvent, type ReactNode } from 'react';

import { HostCanvasRenderer, type HostCanvasRendererProps } from '@/host/HostCanvasRenderer';
import { usePackageBindings } from '@/plugins/packages/composition';
import type { RetainedView } from '@/plugins/packages/retainedViews';
import { pageServices } from './frame/hostPage';
import { NotificationButton, StorageWarning } from './notifications/NotificationCenter';
import { useI18n } from '@/i18n/localeRuntime';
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

type SurfaceProps = Omit<HostCanvasRendererProps,'activePluginView'|'activeViewId'> & {
  identity?:ReactNode; feedback?:ReactNode; blocked?:ReactNode; retained?:RetainedView; settingsOpen?:boolean;
};

export function StandaloneSurfaces({overlay,retained,...props}:SurfaceProps & {overlay?:UiAssemblyViewDto}) {
  const { pages, viewPages } = usePackageBindings();
  const page = retained && props.assembly.views.find(v=>v.full_view_id === retained.view && isStandalone(v));
  const overlayLease = overlay ? viewPages?.get(overlay.full_view_id) ?? pages?.get(overlay.plugin_id) : undefined;
  return <>
    {page && <StandaloneView key={retained.key} {...props} retained={retained} active={overlay === page}
      blocked={overlay === page ? props.blocked : undefined} activePluginView={page} activeViewId={page.full_view_id} />}
    {overlay && overlay !== page && <StandaloneView {...props} key={overlay.full_view_id + ':' +
      (overlayLease?.generation ?? props.assembly.plugin_generations?.[overlay.plugin_id])} activePluginView={overlay} activeViewId={overlay.full_view_id} />}
  </>;
}

/** Keep the original canvas mounted so its editor, attachments and scroll position survive. */
export function StandaloneView(props: SurfaceProps & {
  activePluginView: UiAssemblyViewDto; activeViewId:string; active?:boolean;
}) {
  const { activePluginView: view, hostContext: host, active = true, retained } = props;
  const foreground = active && !props.settingsOpen;
  const current = useRef(foreground);
  current.current = foreground;
  const [modal,setModal] = useState(false);
  const [mounted,setMounted] = useState(false);
  const [dirty,setDirty] = useState(false);
  useLayoutEffect(()=>{
    if (!active || !dirty) return;
    const warn = (event:BeforeUnloadEvent)=>event.preventDefault();
    window.addEventListener('beforeunload',warn);
    return ()=>window.removeEventListener('beforeunload',warn);
  },[active,dirty]);
  const sdk = retained && props.makeSdk(retained.id);
  const services = useMemo(()=>sdk && pageServices(sdk,()=>current.current,setModal,setDirty),[sdk]);
  const {t} = useI18n();
  const container = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = container.current;
    const previous = document.activeElement;
    if (!active || !dialog) return;
    if (dialog.showModal) dialog.showModal();
    else dialog.open = true;
    // A retained frame has a zero-width viewport while the dialog is closed.
    // Mount after the browser sizes it so the initial responsive view is correct.
    const frame = requestAnimationFrame(()=>setMounted(true));
    return () => {
      cancelAnimationFrame(frame);
      setMounted(false);
      dialog.close?.();
      if (previous instanceof HTMLElement) queueMicrotask(() => focusSurface(previous));
    };
  }, [active]);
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
        if (!modal && foreground) host.onCloseView?.();
      }}
    >
      {active && <div className="host-panel-tools" inert={modal}>
        <NotificationButton />
        <button className="btn ghost sm" onClick={host.onCloseView}>{t('common.close')}</button>
      </div>}
      {active && props.identity}
      {active && retained && <StorageWarning />}
      {props.blocked ?? (retained && sdk ? <retained.Component sdk={sdk} host={host} viewMounted={active && mounted}
        onPageClosed={()=>{setModal(false);setDirty(false);}}
        visible={foreground} pageServices={services} canPickWorkspace={!!window.agistackDesktop?.pickWorkspace}
        /> : <HostCanvasRenderer {...props} />)}
      {active && props.feedback}
    </dialog>
  );
}
