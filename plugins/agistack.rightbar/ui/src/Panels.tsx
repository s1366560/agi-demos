import { useLayoutEffect, useRef, useState, type DragEvent, type KeyboardEvent } from 'react';
import {
  Columns2, Ellipsis, House, Maximize2, Minimize2, PanelBottom,
  PanelBottomClose, PanelRightClose, PlugZap, Plus, Rows2, X,
} from 'lucide-react';
import { Guide } from './Guide';
import { clamp, dropEdge, guideId, type Edge, type Region, type Tab } from './layout';
import { EntryIcon, labelFor, suffix, tabName, Tool, useDrag, useWidth, useWorkspace } from './ui';

export function Seat({ tab }: { tab: Tab }) {
  const { nodes, entries, t } = useWorkspace();
  const ref = useRef<HTMLDivElement>(null);
  const allowed = entries.get(tab.entryId)?.locations.includes(tab.location);
  useLayoutEffect(() => {
    if (!allowed || !ref.current) return;
    const node = nodes.get(tab.id);
    if (!node) return;
    const parent = ref.current;
    parent.appendChild(node);
    return () => {
      if (node.parentNode !== parent) return;
      if (node.contains(document.activeElement)) {
        parent.closest('.rb-panel, .rb-window')?.querySelector<HTMLElement>(
          '[role="tab"][aria-selected="true"], .rb-window-bar button',
        )?.focus();
      }
      node.remove();
    };
  }, [allowed, nodes, tab.id]);

  if (!allowed) return <div className="rb-missing" data-testid="rightbar-unavailable">
    <PlugZap size={24} />
    <strong>{t.unavailable}</strong>
    <span>{t.missing}</span>
  </div>;
  return <div className="rb-seat" ref={ref} />;
}

function TabItem({ tab, region }: { tab: Tab; region: Region }) {
  const { model, layout, t, port, entries, menu, dragging } = useWorkspace();
  const panel = layout[region];
  const active = panel.active === tab.id;
  const entry = entries.get(tab.entryId);
  const selected = active || panel.side === tab.id;
  const name = tabName(tab, entry);
  const ref = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (active) ref.current?.scrollIntoView?.({ inline: 'nearest', block: 'nearest' });
  }, [active]);
  const custom = entry?.hasTitle && port.renderTab(entry.id, {
    id: tab.id, params: tab.params, revision: tab.revision, visible: selected,
    update: patch => model.patch(tab.id, patch),
  }, 'title');

  return <div className="rb-tab" data-active={active} data-secondary={panel.side === tab.id}
    data-testid={'rightbar-tab-' + suffix(tab.entryId)} draggable
    onDragStart={event => {
      dragging.current = tab.id;
      event.dataTransfer.effectAllowed = 'move';
      event.dataTransfer.setData('application/x-agistack-tab', tab.id);
    }}
    onDragEnd={() => { dragging.current = null; }}
    onDragOver={event => { if (dragging.current) event.preventDefault(); }}
    onDrop={event => {
      const id = dragging.current;
      if (!id) return;
      event.preventDefault();
      event.stopPropagation();
      const local = layout.tabs.filter(t => t.location === region);
      const sourceIndex = local.findIndex(t => t.id === id);
      const targetIndex = local.indexOf(tab);
      const after = sourceIndex >= 0 && sourceIndex < targetIndex;
      model.moveTab(id, region, after ? local[targetIndex + 1]?.id : tab.id);
      dragging.current = null;
    }}
    onContextMenu={event => {
      event.preventDefault();
      menu({ id: tab.id, x: event.clientX, y: event.clientY });
    }}
    onAuxClick={event => { if (event.button === 1) model.closeTab(tab.id); }}>
    <button type="button" ref={ref} role="tab" aria-selected={selected} title={name}
      onClick={event => event.altKey ? model.split(region, tab.id) : model.focusTab(tab.id)}>
      <EntryIcon entry={entry} size={14} />
      <span className="rb-label">{custom || name}</span>
    </button>
    <Tool title={t.close + ' ' + name} onClick={() => model.closeTab(tab.id)}><X size={13} /></Tool>
  </div>;
}

function Controls({ region, stacked }: { region: Region; stacked: boolean }) {
  const { t, model, layout, menu, mobile, port } = useWorkspace();
  const panel = layout[region];
  const right = region === 'right';
  const Split = stacked ? Rows2 : Columns2;
  const Collapse = right ? PanelRightClose : PanelBottomClose;
  const Full = layout.fullscreen ? Minimize2 : Maximize2;
  return <div className="rb-controls">
    <Tool title={t.newTab} data-testid="rightbar-add-btn" onClick={() => model.guide(region)}>
      <Plus size={16} />
    </Tool>
    {!mobile && <Tool title={panel.side ? t.unsplit : t.split} aria-pressed={!!panel.side}
      disabled={!layout.tabs.some(tab => tab.location === region)} data-testid="rightbar-split-btn"
      onClick={() => model.split(region)}><Split size={15} /></Tool>}
    <Tool title={t.options} aria-haspopup="menu" data-testid="rightbar-options" onClick={event => {
      const rect = event.currentTarget.getBoundingClientRect();
      menu({ id: panel.active, x: rect.right - 205, y: rect.bottom + 4 });
    }}><Ellipsis size={16} /></Tool>
    {right && !mobile && !layout.fullscreen && port.entries.some(e => e.locations.includes('bottom')) &&
      <Tool title={t.toggleBottom} data-testid="rightbar-bottom-btn" aria-pressed={layout.bottom.open}
        onClick={model.toggleBottom}><PanelBottom size={15} /></Tool>}
    {right && !mobile && <Tool title={layout.fullscreen ? t.restore : t.full}
      data-testid="rightbar-fullscreen-btn" onClick={() => model.fullscreen()}><Full size={15} /></Tool>}
    <Tool title={t.collapse} data-testid="rightbar-collapse-btn"
      onClick={right ? model.toggleRightbar : model.toggleBottom}><Collapse size={15} /></Tool>
  </div>;
}

function Handle({ region, split, stacked = false }: { region: Region; split?: boolean; stacked?: boolean }) {
  const { layout, model, t } = useWorkspace();
  const ref = useRef<HTMLDivElement>(null);
  const vertical = split ? !stacked : region === 'right';
  const apply = () => {
    if (split) {
      const rect = ref.current?.parentElement?.getBoundingClientRect();
      const size = (vertical ? rect?.width : rect?.height) || 1;
      return (dx: number, dy: number) => model.ratio(region, layout[region].ratio + (vertical ? dx : dy) / size);
    }
    const size = ref.current?.parentElement?.getBoundingClientRect();
    return (dx: number, dy: number) => model.resize(vertical
      ? { width: clamp(Math.round((size?.width || layout.width) - dx), 300, Math.floor(window.innerWidth * 0.68)) }
      : { height: clamp(Math.round((size?.height || layout.height) - dy), 156, Math.floor(window.innerHeight * 0.72)) });
  };
  const drag = useDrag(apply);
  return <div role="separator" tabIndex={0} aria-label={split ? t.ratio : t.resize}
    className={'rb-handle ' + (vertical ? 'rb-vertical' : 'rb-horizontal') + (split ? ' rb-divider' : '')}
    ref={ref} data-testid={split ? 'rightbar-divider' : 'rightbar-resize-' + region}
    aria-orientation={vertical ? 'vertical' : 'horizontal'}
    aria-valuenow={split ? Math.round(layout[region].ratio * 100) : vertical ? layout.width : layout.height}
    aria-valuemin={split ? 25 : vertical ? 300 : 156}
    aria-valuemax={split ? 75 : Math.floor(vertical ? window.innerWidth * 0.68 : window.innerHeight * 0.72)}
    {...drag}
    onKeyDown={event => {
      const delta = ({ ArrowLeft: [-16, 0], ArrowRight: [16, 0], ArrowUp: [0, -16], ArrowDown: [0, 16] })[event.key];
      if (delta) {
        event.preventDefault();
        apply()(delta[0], delta[1]);
      }
    }}
    onDoubleClick={() => split ? model.ratio(region, 0.5) : model.resize(vertical ? { width: 460 } : { height: 288 })} />;
}

function Tabs({ region }: { region: Region }) {
  const { layout, model, dragging, t } = useWorkspace();
  const tabs = layout.tabs.filter(tab => tab.location === region);
  const panel = layout[region];
  const guide = guideId(region);
  const guideRef = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (panel.active === guide) guideRef.current?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }, [guide, panel.active]);
  const handleKeys = (event: KeyboardEvent) => {
    if (event.altKey || event.metaKey || event.ctrlKey) return;
    const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('[role=tab]'));
    const index = buttons.indexOf(event.target as HTMLButtonElement);
    if (index === -1) return;
    const next = ({
      ArrowRight: index + 1, ArrowLeft: index - 1, Home: 0, End: buttons.length - 1,
    })[event.key];
    if (next !== undefined) {
      event.preventDefault();
      const button = buttons[(next + buttons.length) % buttons.length];
      button.focus();
      button.click();
    }
  };

  return <div role="tablist" className="rb-tabs" aria-label={labelFor(region, t)} onKeyDown={handleKeys}
    onDragOver={event => { if (dragging.current) event.preventDefault(); }}
    onDrop={event => {
      if (!dragging.current) return;
      event.preventDefault();
      model.moveTab(dragging.current, region);
      dragging.current = null;
    }}>
    {(panel.active === guide || panel.side === guide) &&
      <div className="rb-tab" data-active={panel.active === guide} data-secondary={panel.side === guide}>
        <button ref={guideRef} type="button" role="tab" aria-selected="true" onClick={() => model.guide(region)}>
          <House size={14} />{t.start}
        </button>
      </div>}
    {tabs.map(tab => <TabItem key={tab.id} tab={tab} region={region} />)}
  </div>;
}

export function Panel({ region }: { region: Region }) {
  const { layout, model, mobile, dragging, t } = useWorkspace();
  const panel = layout[region];
  const ref = useRef<HTMLDivElement>(null);
  const width = useWidth(ref);
  const columns = width >= 560;
  const stacked = !columns || panel.axis === 'rows';
  const side = !mobile && panel.side;
  const right = region === 'right';
  const [zone, setZone] = useState<Edge>();
  const pane = (id: string) => {
    const tab = layout.tabs.find(tab => tab.id === id);
    return tab ? <Seat tab={tab} /> : <Guide region={region} />;
  };
  const drop = (event: DragEvent) => {
    const id = dragging.current;
    if (!id) return;
    event.preventDefault();
    const rect = event.currentTarget.getBoundingClientRect();
    const zone = mobile ? 'center' : dropEdge((event.clientX - rect.left) / rect.width,
      (event.clientY - rect.top) / rect.height, columns);
    if (event.type === 'dragover') return setZone(zone);
    setZone(undefined);
    dragging.current = null;
    model.drop(id, region, zone);
  };

  return <aside className="rb-panel" data-region={region}
    aria-label={labelFor(region, t)} data-mobile={mobile} ref={ref}
    data-testid={right ? 'right-sidebar-host' : 'rightbar-bottom'}>
    {!mobile && !layout.fullscreen && <Handle region={region} />}
    <div className="rb-strip"><Tabs region={region} /><Controls region={region} stacked={stacked} /></div>
    <div className="rb-grid" data-stack={stacked} data-zone={zone} onDragOver={drop} onDrop={drop}
      onDragLeave={event => {
        if (!(event.relatedTarget instanceof Node) || !event.currentTarget.contains(event.relatedTarget)) setZone(undefined);
      }}
      style={side ? { [stacked ? 'gridTemplateRows' : 'gridTemplateColumns']:
        'minmax(0, ' + panel.ratio + 'fr) 1px minmax(0, ' + (1 - panel.ratio) + 'fr)' } : undefined}>
      <div role="tabpanel" className="rb-pane" data-testid="rightbar-primary-pane">{pane(panel.active)}</div>
      {side && <>
        <Handle region={region} split stacked={stacked} />
        <div role="tabpanel" className="rb-pane" data-testid="rightbar-secondary-pane">{pane(side)}</div>
      </>}
    </div>
  </aside>;
}
