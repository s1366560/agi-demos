import { useCallback, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { RightbarLayoutProps, RightbarNavigation, RightbarPresentation } from '@agistack/plugin-ui-sdk';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import { SlotHost } from '@/slots/SlotRegistry';
import type { PackageMessages } from '@/plugins/packages/translations';
import { useI18n } from '@/i18n/localeRuntime';
import { catalog, qualified, type NavigationBinding } from './assembly';
import { closePanel, leasedPanel, releaseLayout } from './panelLeases';
import { usePanelState } from './usePanelState';
import { bindLayout } from './layoutBinding';

const closed: RightbarPresentation = { expanded: false, fullscreen: false, width: 460, bottomHeight: 0 };

function target(slot: UiAssemblySlotDto, generations: UiAssemblyDto['plugin_generations'], parallel?: string[]) {
  return {
    id: 'plugin-slot:' + qualified(slot), pluginId: slot.plugin_id,
    rev: leasedPanel(slot, parallel) ? 'leased' : generations?.[slot.plugin_id] || slot.module_url?.split('?rev=')[1],
  };
}

/** The shell allocates space and lends DOM mounts. The layout module owns the panes and tabs. */
export function useRightbar(assembly: UiAssemblyDto, visible: string[], profile: string,
  principal: PrincipalDto | null, sessionId: string | null, compact: boolean, messages?: PackageMessages) {
  const { t, locale } = useI18n();
  const { slots, plugin_generations: generations } = assembly;
  const { root, bottom, entries, surfaces } = useMemo(
    () => catalog(slots, visible, sessionId, t, messages, locale), [slots, visible, sessionId, t, messages, locale],
  );
  const storageKey = JSON.stringify([profile, principal?.tenant_id, principal?.project_id,
    principal?.user_id, root?.plugin_id]);
  const [epoch, reopen] = useState(0);
  const key = JSON.stringify([storageKey, sessionId, epoch, root && target(root, generations, assembly.parallel_plugins)]);
  const layout = root && leasedPanel(root, assembly.parallel_plugins) ? qualified(root) : undefined;
  const switchLayout = useCallback(async () => {
    if (!layout) return;
    await releaseLayout(layout);
    reopen(value => value + 1);
  }, [layout]);
  const owner = profile === 'desktop' && principal?.tenant_id && principal.user_id
    ? JSON.stringify([principal.tenant_id, principal.user_id, principal.project_id ?? 'default']) : '';
  const persisted = usePanelState(window.agistackDesktop?.panelState, owner, root?.plugin_id, sessionId, key);
  const [right, setRight] = useState<HTMLDivElement | null>(null);
  const [bottomNode, setBottom] = useState<HTMLDivElement | null>(null);
  const [overlay, setOverlay] = useState<HTMLDivElement | null>(null);
  const [view, setView] = useState({ key, state: closed });
  const [ready, setReady] = useState<string>();
  const binding = useRef<NavigationBinding & { key: string } | undefined>(undefined);
  const current = useRef(key);
  useLayoutEffect(() => { current.current = key; }, [key]);
  const read = useCallback(() => binding.current?.key === current.current ? binding.current : undefined, []);
  const bind = useCallback((nav: RightbarNavigation) => {
    const instance = { key, sessionId, nav };
    binding.current = instance;
    setReady(key);
    return () => {
      if (binding.current !== instance) return;
      binding.current = undefined;
      setReady(undefined);
    };
  }, [key, sessionId]);
  const present = useCallback((state: RightbarPresentation) => {
    const { expanded, fullscreen, width, bottomHeight } = state;
    if (!Number.isFinite(width) || !Number.isFinite(bottomHeight)) return;
    setView(prev => prev.key === key && prev.state.width === width && prev.state.expanded === expanded &&
      prev.state.fullscreen === fullscreen && prev.state.bottomHeight === bottomHeight ? prev : { key, state: { ...state } });
  }, [key]);
  const renderTab = useCallback<RightbarLayoutProps['renderTab']>((id, props, surface = 'body') => {
    if (!entries.some(e => e.id === id)) return null;
    const name = surface === 'guide' ? 'rightbar.guide' : surface === 'title' ? 'rightbar.tab.title' : 'rightbar.tab.body';
    const slot = surfaces.get(name + '/' + id);
    if (!slot) return null;
    return <SlotHost name={name} only={target(slot, generations, assembly.parallel_plugins)} props={{ ...props, sessionId }}
      fallback={surface === 'body' ? <div className="rightbar-empty">{t('shell.viewIsolated')}</div> : null} />;
  }, [entries, surfaces, generations, sessionId, t, assembly.parallel_plugins]);
  const props = useMemo<RightbarLayoutProps>(() => ({
    usePublishedLayout: layout ? switchLayout : undefined,
    onTabClosed: (entry, tab) => closePanel(entry, sessionId, tab),
    sessionId, storageKey, persisted: persisted ?? undefined, compact, entries, right,
    bottom: bottom ? bottomNode : null, overlay, bind, present, renderTab,
  }), [sessionId, storageKey, persisted, compact, entries, right, bottom, bottomNode, overlay, bind, present, renderTab,
    layout, switchLayout]);
  const available = !!root && ready === key;
  const toggle = useCallback(() => read()?.nav.toggleRightbar(), [read]);
  const toggleBottom = useCallback(() => read()?.nav.toggleBottom(), [read]);
  return {
    read, toggle, available, setRight, setOverlay,
    toggleBottom: available && bottom && entries.some(e => e.locations.includes('bottom')) ? toggleBottom : undefined,
    state: available && view.key === key ? view.state : closed,
    controller: root && persisted !== null &&
      <SlotHost key={key} name={root.slot} only={target(root, generations, assembly.parallel_plugins)} props={bindLayout(root,props)} />,
    bottom: bottom && <SlotHost key={key} name={bottom.slot} only={target(bottom, generations, assembly.parallel_plugins)}
      props={bindLayout(bottom,{ mount:setBottom })} />,
  };
}
