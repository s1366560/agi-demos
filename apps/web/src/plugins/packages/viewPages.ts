import { useLayoutEffect, useMemo, useState } from 'react';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { pageNeedsReload } from '@/host/clientBootGraph';
import { watchUiLease } from '@/host/sessionLease';

type Ticket = { lease?: UiLeaseDto; error?: Error; retry: () => void };
type Watch = ReturnType<typeof watchUiLease>;
type Watches = Map<string, Watch>;
const empty = new Map<string, Ticket>();

/** Retain each visited page for this document and authority. The canvas owns
 * the actual module import, including its error boundary and local retry. */
export function useViewPages(
  assembly: UiAssemblyDto,
  providers: readonly { id: string; active: boolean }[],
  authority?: string,
  activeView?: string,
  overlay?: string,
) {
  const adapters = providers.filter(provider => provider.active).map(provider => provider.id).join(',');
  const catalog = useMemo(() => {
    const rows = new Map<string, { id: string; url?: string }>();
    const managed = new Set(adapters.split(','));
    for (const row of assembly.views) {
      const { plugin_id: id, full_view_id: key } = row;
      if (!assembly.active_plugins.includes(id) || assembly.session_plugins?.includes(id) || managed.has(id)) continue;
      const parallel = assembly.parallel_plugins?.includes(id);
      const explicit = assembly.on_demand_views?.includes(key);
      // Older parallel views have no activation metadata. Settings editors
      // and provider adapters already own their leases.
      if (!explicit && (!parallel || !row.view.entry || row.view.renderer !== 'client_module' ||
          assembly.settings_sections.some(section => section.plugin_id === id && section.settings_view))) continue;
      const authorized = parallel && row.view.renderer === 'client_module' && row.view.entry &&
        key === id + ':' + row.view.id && row.module_url;
      rows.set(key, { id, url: authorized || undefined });
    }
    return rows;
  }, [assembly, adapters]);

  const watches = useMemo<Watches>(() => new Map(), [authority]);
  const [state, set] = useState<{ watches: Watches; tickets: Map<string, Ticket> }>();
  const tickets = state?.watches === watches ? state.tickets : empty;
  useLayoutEffect(() => () => {
    watches.forEach(watch => watch.stop());
    watches.clear();
  }, [watches]);

  // A catalog can grow, reorder or shrink independently of React's hook order.
  useLayoutEffect(() => {
    const publish = (key: string, ticket?: Ticket) => set(previous => {
      if (previous?.watches === watches && ticket?.lease && previous.tickets.get(key)?.lease === ticket.lease) {
        return previous;
      }
      const next = new Map(previous?.watches === watches ? previous.tickets : empty);
      if (ticket) next.set(key, ticket);
      else next.delete(key);
      return { watches, tickets: next };
    });
    for (const [key, watch] of watches) {
      const url = catalog.get(key)?.url;
      if (url) watch.publication(url);
      else {
        watch.stop();
        watches.delete(key);
        publish(key);
      }
    }
    for (const [key, { id, url }] of catalog) {
      if ((key !== activeView && key !== overlay) || !url || watches.has(key)) continue;
      const watch = watchUiLease(id, undefined, url, result => {
        if (watches.get(key) === watch) publish(key, { ...result, retry: watch.retry });
      });
      watches.set(key, watch);
    }
  }, [catalog, watches, activeView, overlay]);

  // Keep the SDK map stable when switching between already visited views.
  const viewPages = useMemo(() => {
    const pages = new Map<string, UiLeaseDto>();
    for (const [key, { lease }] of tickets) {
      if (!lease || !catalog.get(key)?.url) continue;
      if (lease.assembly.views.some(row => row.plugin_id === lease.plugin_id &&
          row.full_view_id === key && row.module_url === lease.entry)) pages.set(key, lease);
    }
    return pages;
  }, [catalog, tickets]);
  const views = [];
  for (const [fullViewId, { id, url }] of catalog) {
    const ticket = url ? tickets.get(fullViewId) : undefined;
    if (fullViewId !== activeView && fullViewId !== overlay && !ticket) continue;
    const lease = viewPages.get(fullViewId);
    views.push({
      id, fullViewId, active: true, scoped: false, backendOnly: false,
      lease: ticket?.lease,
      denied: !url || (!!ticket?.lease && !lease),
      bound: !!lease,
      pageUpdate: !!lease && !!url && pageNeedsReload(lease, url),
      loaded: ticket?.error ? { error: ticket.error, retry: ticket.retry } : undefined,
    });
  }
  return { views, viewPages };
}
