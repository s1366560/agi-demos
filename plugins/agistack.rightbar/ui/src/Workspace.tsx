import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { useI18n, type PluginSlotProps, type RightbarLayoutProps, type RightbarTabProps } from '@agistack/plugin-ui-sdk';
import { en, zhCN } from './locale';
import { DockModel } from './model';
import { minBottomHeight, type Layout, type Region, type Tab } from './layout';
import { Floating, Menu } from './Overlay';
import { Panel } from './Panels';
import { loadPreferences } from './storage';
import { useLayoutIssues } from './useLayoutIssues';
import { Context, type Workspace } from './ui';

interface ContentProps extends Pick<Tab, 'id' | 'entryId' | 'params' | 'revision'> {
  node: HTMLElement;
  visible: boolean;
  renderTab: RightbarLayoutProps['renderTab'];
  model: DockModel;
}

/** Keep the portal destination stable when a tab changes seats. Only the
 * destination element moves, so provider state and subscriptions survive. */
const Content = memo(function Content({
  id, entryId, params, revision, node, visible, renderTab, model,
}: ContentProps) {
  const [visited, setVisited] = useState(visible);
  useLayoutEffect(() => { if (visible) setVisited(true); }, [visible]);
  const live = useRef(true);
  useLayoutEffect(() => {
    live.current = true;
    return () => { live.current = false; };
  }, []);
  const update = useCallback<RightbarTabProps['update']>(patch => {
    if (live.current) model.patch(id, patch);
  }, [model, id]);
  const focus = useCallback(() => {
    if (live.current) model.focusTab(id);
  }, [id, model]);
  if (!visited && !visible) return null;
  return createPortal(renderTab(entryId, { id, visible, revision, params, update, focus }), node);
});

function useShortcuts(model: DockModel, mobile: boolean) {
  useEffect(() => {
    const handle = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || !(event.ctrlKey || event.metaKey)) return;
      const target = event.target instanceof Element ? event.target : null;
      const panel = target?.closest<HTMLElement>('.rb-panel');
      const region: Region = panel?.dataset.region === 'bottom' ? 'bottom' : 'right';
      const current = model.snapshot();
      // Option can change the character reported by key on macOS.
      const key = event.altKey && event.code
        ? event.code.replace(/^Key/, '').toLowerCase()
        : event.key.toLowerCase();
      if (!panel || event.composedPath().some(node => node instanceof Element &&
        node.matches('textarea,input,[contenteditable="true"],[role="textbox"]'))) return;
      if (event.shiftKey && key === 't') model.reopen();
      else if (event.altKey && key === 't') model.guide(region);
      else if (event.altKey && key === 'w') model.closeTab(current[region].active);
      else if (!mobile && event.altKey && key === 's') model.split(region);
      else if (event.altKey && (key === 'arrowright' || key === 'arrowleft')) {
        const local = current.tabs.filter(tab => tab.location === region);
        const idx = local.findIndex(tab => tab.id === current[region].active);
        if (local.length) model.focusTab(local[(idx + (key === 'arrowright' ? 1 : -1) + local.length) % local.length].id);
      } else return;
      event.preventDefault();
    };
    window.addEventListener('keydown', handle);
    return () => window.removeEventListener('keydown', handle);
  }, [model, mobile]);
}

function visibility(layout: Layout, mobile: boolean) {
  const floats = layout.tabs.filter(tab => tab.location === 'float');
  const right = layout.right.open;
  const bottom = layout.bottom.open && !layout.fullscreen;
  if (!mobile) return { right, bottom, floats };
  if (floats.length && (layout.recent === 'float' || (!right && !bottom))) {
    return { right: false, bottom: false, floats: floats.slice(-1) };
  }
  const showRight = right && (!bottom || layout.recent !== 'bottom');
  return { right: showRight, bottom: bottom && !showRight, floats: [] };
}

function surface(children: ReactNode, target: HTMLElement, key: string) {
  return createPortal(<div data-plugin="agistack.rightbar" style={{ display: 'contents' }}>
    {children}
  </div>, target, key);
}

export function Rightbar({ props: port, sdk }: PluginSlotProps<RightbarLayoutProps>) {
  const { storageKey, sessionId, persisted, entries, renderTab, bind, present } = port;
  const [model] = useState(() => new DockModel(storageKey, sessionId, entries, persisted?.layout));
  useLayoutEffect(() => { model.entries = entries; }, [model, entries]);
  useLayoutEffect(() => bind(model), [bind, model]);
  const layout = useSyncExternalStore(model.subscribe, model.snapshot);
  const [prefs, setPrefs] = useState(() => loadPreferences(storageKey, persisted?.preferences));
  const [popup, menu] = useState<Parameters<Workspace['menu']>[0]>(null);
  const dragging = useRef<string | null>(null);
  const [viewport, setViewport] = useState(() => [window.innerWidth, window.innerHeight]);
  const { locale } = useI18n();
  const mobile = port.compact || viewport[0] < 768;
  const show = visibility(layout, mobile);
  const right = mobile ? port.overlay : port.right;
  const bottom = mobile ? port.overlay : port.bottom;
  const bottomHeight = show.bottom && !mobile ? Math.min(
    Math.max(layout.height, minBottomHeight(!!layout.bottom.side)), Math.floor(viewport[1] * 0.72),
  ) : 0;
  useLayoutEffect(() => {
    present({ expanded: show.right, fullscreen: show.right && layout.fullscreen, width: layout.width, bottomHeight });
  }, [present, show.right, layout.fullscreen, layout.width, bottomHeight]);
  useEffect(() => {
    const resize = () => {
      menu(null);
      setViewport([window.innerWidth, window.innerHeight]);
    };
    window.addEventListener('resize', resize);
    return () => window.removeEventListener('resize', resize);
  }, []);
  useShortcuts(model, mobile);
  const known = useRef(layout.tabs);
  useLayoutEffect(() => {
    const alive = new Set(layout.tabs.map(tab => tab.id));
    for (const tab of known.current) if (!alive.has(tab.id)) port.onTabClosed?.(tab.entryId, tab.id);
    known.current = layout.tabs;
  }, [layout.tabs, port.onTabClosed]);
  const t = locale.startsWith('zh') ? zhCN : en;
  const issues = useLayoutIssues(sdk, port, model, layout, prefs, show, mobile, t);

  const [nodes] = useState(() => new Map<string, HTMLElement>());
  const parking = useRef<HTMLDivElement>(null);
  const mounted = new Set<string>();
  const byId = new Map(entries.map(entry => [entry.id, entry]));
  const contents = layout.tabs.map(tab => {
    const entry = byId.get(tab.entryId);
    if (!entry?.locations.includes(tab.location)) return null;
    const region = tab.location;
    const visible = region === 'float' ? !!port.overlay && (!mobile || show.floats[0] === tab) :
      show[region] && !!(region === 'right' ? right : bottom) &&
      (layout[region].active === tab.id || (!mobile && layout[region].side === tab.id));
    if (!visible && !entry.keep_mounted) return null;
    mounted.add(tab.id);
    let node = nodes.get(tab.id);
    if (!node) {
      node = document.createElement('div');
      node.className = 'rb-content';
      nodes.set(tab.id, node);
    }
    return <Content key={tab.id} id={tab.id} entryId={tab.entryId} params={tab.params} revision={tab.revision}
      node={node} visible={visible} renderTab={renderTab} model={model} />;
  });
  useLayoutEffect(() => {
    for (const [id,node] of nodes) if (!mounted.has(id)) {
      if (node.parentNode === parking.current) node.remove();
      nodes.delete(id);
    }
  }, [mounted, nodes]);

  return <Context.Provider value={{
    port, sdk, model, layout, entries: byId, prefs, setPrefs, t, issues,
    mobile, nodes, parking, menu, dragging,
  }}>
    <div hidden inert ref={parking} data-rb-parking="" />
    {show.right && right && surface(<Panel region="right" />, right, 'right')}
    {show.bottom && bottom && surface(<Panel region="bottom" />, bottom, 'bottom')}
    {port.overlay && surface(<>
      {show.floats.map((tab, index) => <Floating key={tab.id} tab={tab} order={index} />)}
      {popup && <Menu {...popup} />}
    </>, port.overlay, 'overlay')}
    {contents}
  </Context.Provider>;
}

export function Bottom({ props }: PluginSlotProps<{ mount: (node: HTMLDivElement | null) => void }>) {
  return <div ref={props.mount} style={{ height: '100%', minHeight: 0 }} />;
}
