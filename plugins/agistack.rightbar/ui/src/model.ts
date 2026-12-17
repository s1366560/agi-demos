import type {
  RightbarEntry, RightbarLocation, RightbarNavigation, RightbarOpen, RightbarTabProps,
} from '@agistack/plugin-ui-sdk';
import { loadLayout } from './storage';
import { clamp, guideId, reconcile, type Edge, type Layout, type Region, type Tab } from './layout';

function select(layout: Layout, region: Region, id: string, split = false): Layout {
  const panel = layout[region];
  let active = id;
  let side = panel.side;
  if (split && id !== panel.active) {
    active = panel.active;
    side = id;
  } else if (id === side) {
    side = panel.active;
  }
  return {
    ...layout, recent: region, fullscreen: region === 'right' && layout.fullscreen,
    [region]: { ...panel, open: true, active, side },
  };
}

function reveal(layout: Layout, tab: Tab): Layout {
  if (tab.location !== 'float') return select(layout, tab.location, tab.id);
  if (layout.tabs.at(-1) === tab && layout.recent === 'float') return layout;
  return { ...layout, recent: 'float', tabs: [...layout.tabs.filter(t => t !== tab), tab] };
}

/** One instance per mounted session. Navigation always returns the allocated id synchronously. */
export class DockModel implements RightbarNavigation {
  private state: Layout;
  private readonly subscribers = new Set<() => void>();

  constructor(identity: string, session: string | null, public entries: readonly RightbarEntry[], saved?: string | null) {
    this.state = loadLayout(identity, session, saved);
  }

  snapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.subscribers.add(listener);
    return () => { this.subscribers.delete(listener); };
  };

  private set(next: Layout) {
    if (next === this.state) return;
    this.state = next;
    this.subscribers.forEach(listener => listener());
  }

  private tab(id: string) {
    return this.state.tabs.find(item => item.id === id);
  }

  private toggle(region: Region) {
    const panel = this.state[region];
    const open = !panel.open;
    this.set({
      ...this.state, [region]: { ...panel, open },
      recent: open ? region : region === 'right' ? 'bottom' : 'right',
      fullscreen: false,
    });
  }

  toggleRightbar = () => this.toggle('right');
  toggleBottom = () => this.toggle('bottom');

  fullscreen() {
    this.set({ ...this.state, recent: 'right', fullscreen: !this.state.fullscreen });
  }

  guide(region: Region) {
    this.set(select(this.state, region, guideId(region)));
  }

  openFromGuide(entry: RightbarEntry, region: Region) {
    const panel = this.state[region];
    const location = region === 'bottom' ? 'bottom' : entry.default_location;
    const existing = this.state.tabs.find(item => item.entryId === entry.id && item.contentId === 'guide');
    const id = this.openTab({ entryId: entry.id, location, contentId: existing?.contentId });
    if (!id || this.tab(id)?.location !== region || panel.side !== guideId(region)) return;
    // Opening from the second pane only replaces its start page.
    if (panel.active === id) this.split(region);
    else this.set(select(select(this.state, region, panel.active), region, id, true));
  }

  openTab = (spec: RightbarOpen) => {
    const entry = this.entries.find(item => item.id === spec.entryId);
    if (!entry || (spec.location && !entry.locations.includes(spec.location))) return;
    const existing = this.state.tabs.find(tab => tab.entryId === spec.entryId &&
      (!entry.multiple || (spec.contentId !== undefined && tab.contentId === spec.contentId)));
    const tab: Tab = {
      id: existing?.id ?? crypto.randomUUID(),
      entryId: spec.entryId,
      contentId: spec.contentId ?? existing?.contentId,
      location: existing && entry.locations.includes(existing.location)
        ? existing.location : spec.location ?? entry.default_location,
      params: spec.params ?? existing?.params,
      title: spec.title ?? existing?.title,
      revision: (existing?.revision ?? 0) + 1,
      bounds: existing?.bounds,
      pinned: existing?.pinned,
      maximized: existing?.maximized,
    };
    const tabs = existing
      ? this.state.tabs.map(item => item === existing ? tab : item)
      : [...this.state.tabs, tab];
    const next = { ...this.state, tabs };
    if (existing && existing.location !== 'float' && existing.location !== tab.location) {
      next[existing.location] = reconcile(this.state[existing.location], existing.location, tabs);
    }
    this.set(reveal(next, tab));
    return tab.id;
  };

  openResource = this.openTab;

  patch(id: string, patch: Parameters<RightbarTabProps['update']>[0]) {
    const tab = this.tab(id);
    if (!tab) return;
    const { title = tab.title, params = tab.params, contentId = tab.contentId } = patch;
    if (title === tab.title && params === tab.params && contentId === tab.contentId) return;
    // Some resources (notably shells) are selected after the tab has mounted.
    // If the resource already has a seat, retire the duplicate without adding
    // an unbound placeholder to the recent-tabs menu.
    const duplicate = contentId && this.state.tabs.find(other =>
      other.id !== tab.id && other.entryId === tab.entryId && other.contentId === contentId);
    if (duplicate) {
      this.remove([tab], false);
      this.focusTab(duplicate.id);
      return;
    }
    const next = { ...tab, title, params, contentId };
    this.set({ ...this.state, tabs: this.state.tabs.map(item => item === tab ? next : item) });
  }

  frame(id: string, patch: Pick<Tab, 'bounds' | 'pinned' | 'maximized'>) {
    this.set({ ...this.state, tabs: this.state.tabs.map(item => item.id === id ? { ...item, ...patch } : item) });
  }

  resize(size: Partial<Pick<Layout, 'height' | 'width'>>) {
    this.set({ ...this.state, ...size });
  }

  ratio(region: Region, ratio: number) {
    this.set({ ...this.state, [region]: { ...this.state[region], ratio: clamp(ratio, 0.25, 0.75) } });
  }

  focusTab = (id: string) => {
    const tab = this.tab(id);
    if (tab) this.set(reveal(this.state, tab));
  };

  split(region: Region, id?: string) {
    const panel = this.state[region];
    if (!id && panel.side) {
      this.set({ ...this.state, [region]: { ...panel, side: null } });
      return;
    }
    const other = this.state.tabs.find(tab => tab.location === region && tab.id !== panel.active);
    const target = id ?? other?.id ?? guideId(region);
    if (target === panel.active) {
      if (other) {
        this.set(select(select(this.state, region, other.id), region, target, true));
      } else if (target !== guideId(region)) {
        this.set(select(this.state, region, guideId(region), true));
      }
    } else if (target === guideId(region) || this.tab(target)?.location === region) {
      this.set(select(this.state, region, target, true));
    }
  }

  drop(id: string, region: Region, edge: Edge) {
    const tab = this.tab(id);
    if (!tab || !this.entries.find(item => item.id === tab.entryId)?.locations.includes(region)) return;
    const panel = this.state[region];
    if (tab.location !== region) this.moveTab(id, region);
    if (edge === 'center') {
      this.focusTab(id);
      return;
    }
    const first = edge === 'left' || edge === 'top';
    const other = panel.active !== id ? panel.active : panel.side ??
      this.state.tabs.find(item => item.location === region && item.id !== id)?.id ?? guideId(region);
    this.set({
      ...this.state, recent: region,
      [region]: {
        ...panel, open: true, active: first ? id : other, side: first ? other : id,
        axis: edge === 'left' || edge === 'right' ? 'columns' : 'rows',
      },
    });
  }

  moveTab = (id: string, location: RightbarLocation, before?: string) => {
    const tab = this.tab(id);
    if (!tab || before === id || !this.entries.find(item => item.id === tab.entryId)?.locations.includes(location)) return;
    const moved = { ...tab, location, maximized: false };
    const tabs = this.state.tabs.filter(item => item !== tab);
    const index = tabs.findIndex(item => item.id === before && item.location === location);
    tabs.splice(index < 0 ? tabs.length : index, 0, moved);
    this.set(reveal({
      ...this.state, tabs,
      right: reconcile(this.state.right, 'right', tabs),
      bottom: reconcile(this.state.bottom, 'bottom', tabs),
    }, moved));
  };

  closeTab = (id: string) => {
    const tab = this.tab(id);
    if (!tab) return;
    this.remove([tab]);
  };

  closeOthers(id: string) {
    const current = this.tab(id);
    if (current) this.remove(this.state.tabs.filter(item => item !== current && item.location === current.location));
  }

  private remove(items: Tab[], remember = true) {
    const tabs = this.state.tabs.filter(item => !items.includes(item));
    this.set({
      ...this.state, tabs, closed: remember ? [...items, ...this.state.closed].slice(0, 10) : this.state.closed,
      right: reconcile(this.state.right, 'right', tabs),
      bottom: reconcile(this.state.bottom, 'bottom', tabs),
    });
  }

  reopen(id?: string) {
    const tab = this.state.closed.find(item => (!id || item.id === id) &&
      this.entries.some(entry => entry.id === item.entryId && entry.locations.includes(item.location)));
    if (tab && this.openTab(tab)) {
      this.set({ ...this.state, closed: this.state.closed.filter(item => item !== tab) });
    }
  }
}
