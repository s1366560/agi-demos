import { useLayoutEffect, useRef, useState } from 'react';
import {
  ArrowLeft, ArrowRight, ArrowUpRight, ChevronDown, Columns2, CopyX, GripHorizontal, History,
  List, Maximize2, Minimize2, PanelBottom, PanelRight, Pin, PinOff, X, type LucideIcon,
} from 'lucide-react';
import type { RightbarLocation } from '@agistack/plugin-ui-sdk';
import { clamp, type Bounds, type Tab } from './layout';
import { Seat } from './Panels';
import { EntryIcon, tabName, Tool, useDrag, useWorkspace, type Popup } from './ui';

export function fit(bounds: Bounds, viewportHeight = window.innerHeight) {
  const width = clamp(bounds.width, 300, window.innerWidth);
  const height = clamp(bounds.height, 180, viewportHeight);
  return {
    width, height,
    x: clamp(bounds.x, 0, window.innerWidth - width),
    y: clamp(bounds.y, 0, viewportHeight - height),
  };
}

export function Floating({ tab, order }: { tab: Tab; order: number }) {
  const { entries, model, t, mobile, port } = useWorkspace();
  const height = port.overlay?.clientHeight || window.innerHeight;
  const constrain = (value: Bounds) => fit(value, height);
  const entry = entries.get(tab.entryId);
  const title = tabName(tab, entry);
  const full = mobile || tab.maximized;
  const [offset] = useState(() => (order % 6) * 22);
  const bounds = constrain(tab.bounds ?? {
    x: (window.innerWidth - 510) / 2 + offset,
    y: (height - 440) / 2 + offset, width: 510, height: 440,
  });
  const move = useDrag(() => (dx, dy) => {
    if (!full) model.frame(tab.id, { bounds: constrain({ ...bounds, x: bounds.x + dx, y: bounds.y + dy }) });
  });
  const resize = useDrag(() => (dx, dy) => model.frame(tab.id, {
    bounds: constrain({
      ...bounds,
      width: Math.min(window.innerWidth - bounds.x, bounds.width + dx),
      height: Math.min(height - bounds.y, bounds.height + dy),
    }),
  }));
  const maximize = () => model.frame(tab.id, { maximized: !tab.maximized });
  const PinIcon = tab.pinned ? PinOff : Pin;
  const Zoom = full ? Minimize2 : Maximize2;
  return <section data-layout-layer="window" data-testid="rightbar-window" className="rb-window"
    aria-label={t.window + ' ' + title} data-full={!!full} onPointerDownCapture={() => model.focusTab(tab.id)}
    style={{
      zIndex: (tab.pinned && !mobile ? 1000 : 1) + order,
      ...(!full && { left: bounds.x, top: bounds.y, width: bounds.width, height: bounds.height }),
    }}>
    <div className="rb-strip rb-window-bar" data-testid="rightbar-window-title" {...move}
      onDoubleClick={event => { if (!mobile && !(event.target as Element).closest('button')) maximize(); }}>
      <EntryIcon entry={entry} />
      <span className="rb-label">{title}</span>
      {!mobile && <Tool title={tab.pinned ? t.unpin : t.pin} aria-pressed={!!tab.pinned}
        onClick={() => model.frame(tab.id, { pinned: !tab.pinned })}><PinIcon size={14} /></Tool>}
      {entry?.locations.includes('bottom') && <Tool title={t.bottomDock} data-testid="rightbar-dock-bottom"
        onClick={() => model.moveTab(tab.id, 'bottom')}><PanelBottom size={14} /></Tool>}
      {entry?.locations.includes('right') && <Tool title={t.rightDock} data-testid="rightbar-dock-right"
        onClick={() => model.moveTab(tab.id, 'right')}><PanelRight size={14} /></Tool>}
      {!mobile && <Tool title={full ? t.restore : t.maximize} onClick={maximize}><Zoom size={14} /></Tool>}
      <Tool title={t.close} onClick={() => model.closeTab(tab.id)}><X size={16} /></Tool>
    </div>
    <Seat tab={tab} />
    {!full && <div className="rb-corner" {...resize} title={t.resizeWindow} data-testid="rightbar-window-resize">
      <GripHorizontal size={14} />
    </div>}
  </section>;
}

export function Menu({ x, y, id, region }: Popup) {
  const { entries, layout, model, menu, t, mobile } = useWorkspace();
  const [section, setSection] = useState<'actions' | 'history' | 'tabs'>('actions');
  const ref = useRef<HTMLDivElement>(null);
  const close = () => menu(null);
  const tab = layout.tabs.find(item => item.id === id);
  const entry = tab && entries.get(tab.entryId);
  const local = layout.tabs.filter(item => item.location === region);
  const index = local.indexOf(tab!);
  useLayoutEffect(() => {
    const popup = ref.current!;
    const original = document.activeElement;
    const host = popup.offsetParent?.getBoundingClientRect();
    const height = host?.height || window.innerHeight;
    popup.style.maxHeight = Math.min(780, Math.max(0, height - 16)) + 'px';
    popup.style.left = clamp(x - (host?.left ?? 0), 8, (host?.width || window.innerWidth) - popup.offsetWidth - 8) + 'px';
    popup.style.top = clamp(y - (host?.top ?? 0), 8, height - popup.offsetHeight - 8) + 'px';
    popup.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus();
    const dismiss = (event: PointerEvent) => {
      if (!popup.contains(event.target as Node)) menu(null);
    };
    document.addEventListener('pointerdown', dismiss, true);
    return () => {
      document.removeEventListener('pointerdown', dismiss, true);
      if (original instanceof HTMLElement && original.isConnected && popup.contains(document.activeElement)) original.focus();
    };
  }, [x, y, section, menu]);

  const action = (label: string, Icon: LucideIcon, run: () => void, key: string, disabled = false) =>
    <button type="button" role="menuitem" key={key} disabled={disabled} data-testid={'rightbar-' + key}
      onClick={() => { run(); close(); }}><Icon size={14} /><span className="rb-label">{label}</span></button>;
  const move = (label: string, Icon: LucideIcon, to: RightbarLocation) =>
    tab && tab.location !== to && entry?.locations.includes(to) &&
      action(label, Icon, () => model.moveTab(tab.id, to), 'move-' + to);
  return <div ref={ref} className="rb-menu" data-layout-layer="menu" role="menu" data-testid="rightbar-menu"
    aria-label={t.options} onKeyDown={event => {
      if (event.key === 'Escape' || event.key === 'Tab') {
        event.stopPropagation();
        close();
      }
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
      event.preventDefault();
      const items = Array.from(event.currentTarget.querySelectorAll('button:not(:disabled)')) as HTMLButtonElement[];
      const current = items.indexOf(event.target as HTMLButtonElement);
      items[(current + (event.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length]?.focus();
    }}>
    {section === 'actions' && tab && <>
      {move(t.float, ArrowUpRight, 'float')}
      {move(t.rightDock, PanelRight, 'right')}
      {move(t.bottomDock, PanelBottom, 'bottom')}
      {!mobile && action(t.side, Columns2, () => model.split(region, tab.id), 'split-tab', local.length < 2)}
      {local.length > 1 && <>
        {action(t.moveLeft, ArrowLeft, () => model.moveTab(tab.id, tab.location, local[index - 1].id),
          'reorder-left', index < 1)}
        {action(t.moveRight, ArrowRight, () => model.moveTab(tab.id, tab.location, local[index + 2]?.id),
          'reorder-right', index === local.length - 1)}
      </>}
      <hr />
      {action(t.close, X, () => model.closeTab(tab.id), 'close-tab')}
      {action(t.closeOthers, CopyX, () => model.closeOthers(tab.id), 'close-others', local.length < 2)}
      <hr />
    </>}
    {section !== 'history' && local.length > 0 &&
      <button type="button" role="menuitem" aria-expanded={section === 'tabs'} data-testid="rightbar-switch"
        onClick={() => setSection(section === 'tabs' ? 'actions' : 'tabs')}>
        <List size={14} /><span className="rb-label">{t.switchTab}</span><ChevronDown size={13} />
      </button>}
    {section === 'tabs' && local.map(item => {
      const source = entries.get(item.entryId);
      const label = tabName(item, source);
      return <button type="button" key={item.id} role="menuitem" aria-current={item.id === layout[region].active}
        title={typeof item.params?.path === 'string' ? item.params.path : label}
        onClick={() => { model.focusTab(item.id); close(); }}>
        <EntryIcon entry={source} size={14} /><span className="rb-label">{label}</span>
      </button>;
    })}
    {section !== 'tabs' && <button type="button" role="menuitem" aria-expanded={section === 'history'}
      data-testid="rightbar-history" onClick={() => setSection(section === 'history' ? 'actions' : 'history')}>
      <History size={14} /><span className="rb-label">{t.recent}</span><ChevronDown size={13} />
    </button>}
    {section === 'history' && (!layout.closed.length ? <p>{t.emptyHistory}</p> :
      layout.closed.map(item => action(tabName(item, entries.get(item.entryId)), History,
        () => model.reopen(item.id), 'reopen-' + item.id, !entries.has(item.entryId))))}
  </div>;
}
