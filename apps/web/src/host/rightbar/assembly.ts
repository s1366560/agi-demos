import type { RightbarEntry, RightbarNavigation, RightbarOpen } from '@agistack/plugin-ui-sdk';
import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import { lookupMessage, type PackageMessages } from '@/plugins/packages/translations';
import { isAllowedPluginModuleUrl } from '../clientBootGraph';

export const qualified = (s: UiAssemblySlotDto) => s.plugin_id + ':' + s.id;

export function catalog(slots: readonly UiAssemblySlotDto[], visible: readonly string[],
  sessionId: string | null, fallback: (key: string) => string, messages?: PackageMessages, locale = 'en') {
  const active = slots.filter(s => visible.includes(s.plugin_id) &&
    (sessionId || s.scope !== 'session') && s.renderer === 'client_module' && s.entry &&
    s.module_url && isAllowedPluginModuleUrl(s.module_url, s.plugin_id) &&
    s.module_url.split('?')[0] === '/api/v1/plugins/' + s.plugin_id + '/assets/' + s.entry)
    .sort((a, b) => a.order - b.order || qualified(a).localeCompare(qualified(b)));
  const root = active.find(s => s.slot === 'workspace.rightbar' && s.scope === 'root');
  const bottom = active.find(s => s.slot === 'workspace.bottom' && s.scope === 'root' && s.plugin_id === root?.plugin_id);
  const surfaces = new Map(active.map(s => [s.slot + '/' + qualified(s), s]));
  const entries: RightbarEntry[] = [];
  for (const s of active) {
    if (s.slot !== 'rightbar.tab.body' || !s.tab || s.match_key === '*') continue;
    const id = qualified(s);
    const locations = s.tab.locations.filter(l => bottom || l !== 'bottom');
    if (!locations.length) continue;
    const translate = (key: string) => lookupMessage(messages?.[s.plugin_id], locale, key) ?? fallback(key);
    entries.push(Object.freeze({
      ...s.tab, id, order: s.order, locations,
      default_location: locations.includes(s.tab.default_location) ? s.tab.default_location : locations[0],
      title: translate(s.title), description: translate(s.description),
      hasTitle: surfaces.has('rightbar.tab.title/' + id), hasGuide: surfaces.has('rightbar.guide/' + id),
    }));
  }
  return { root, bottom, entries: Object.freeze(entries), surfaces };
}

export type NavigationBinding = { sessionId: string | null; nav: RightbarNavigation };
export type NavigationReader = () => NavigationBinding | undefined;

/** Ordinary modules can navigate their own contributions only. Never hand them a layout controller. */
export function scopedNavigation(owner: string, session: () => string | null, lifetime: AbortSignal,
  read: NavigationReader): RightbarNavigation {
  const owned = new Set<string>();
  let previous: NavigationBinding | undefined;
  function current() {
    const binding = read();
    if (binding !== previous) {
      previous = binding;
      owned.clear();
    }
    if (!lifetime.aborted && binding && binding.sessionId === session()) return binding.nav;
  }
  function open(spec: RightbarOpen, method: 'openTab' | 'openResource') {
    if (!spec.entryId.startsWith(owner + ':')) return;
    const id = current()?.[method](spec);
    if (id) owned.add(id);
    return id;
  }
  function forId(id: string) {
    const nav = current();
    if (owned.has(id)) return nav;
  }
  return {
    openTab: spec => open(spec, 'openTab'),
    openResource: spec => open(spec, 'openResource'),
    toggleRightbar: () => current()?.toggleRightbar(),
    toggleBottom: () => current()?.toggleBottom(),
    focusTab: id => forId(id)?.focusTab(id),
    closeTab: id => { forId(id)?.closeTab(id); owned.delete(id); },
    moveTab: (id, location) => forId(id)?.moveTab(id, location),
  };
}
