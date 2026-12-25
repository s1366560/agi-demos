import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';
import { usePackageComposition } from './composition';

const load = vi.hoisted(() => vi.fn());
vi.mock('@/host/useClientModule', () => ({ useClientModule: load }));

const reports = 'vendor.reports';
const legacy = 'agistack.observability';
const viewId = (id: string) => id + ':records';
function view(id: string, rev: string): UiAssemblyViewDto {
  return {
    plugin_id: id, plugin_name: id, full_view_id: viewId(id), asset_url: null,
    view: { id: 'records', title: 'Reports', description: '', icon: 'box', nav_group: 'insights', order: 1,
      chrome: 'standard', renderer: 'client_module', entry: 'ui/main.mjs', declarative_spec: null },
    module_url: '/api/v1/plugins/' + id + '/assets/ui/main.mjs?rev=' + rev.repeat(64),
  };
}

function publication(ids = [reports, legacy], rev = 'a'): UiAssemblyDto {
  return {
    active_plugins: ids, parallel_plugins: ids, views: ids.map(id => view(id, rev)),
    on_demand_views: ids.filter(id => id !== legacy).map(viewId), commands: [], slots: [], settings_sections: [],
    plugin_generations: Object.fromEntries(ids.map(id => [id, rev])),
  };
}

function leases(viewsFor?: (id: string, entry: string) => UiAssemblyViewDto[]) {
  const opened: string[] = [];
  const closed: string[] = [];
  const renewals = new Map<string, object>();
  let denied = false;
  vi.stubGlobal('fetch', vi.fn(async (path: string, init: RequestInit) => {
    if (init.method === 'DELETE') {
      closed.push(path.split('/').at(-1)!);
      return new Response(null, { status: 204 });
    }
    if (denied) return new Response('', { status: 403 });
    if (path.endsWith('/renew')) return Response.json(renewals.get(path));
    const request = JSON.parse(String(init.body));
    const id = request.plugin_id;
    opened.push(id);
    const lease_id = crypto.randomUUID();
    const rev = 'a'.repeat(64);
    const entry = '/api/v1/plugins/' + id + '/leases/' + lease_id + '/modules/' + rev + '/ui/main.mjs';
    const lease = { scope: request.scope, plugin_id: id, lease_id, entry, generation: 'a',
      expires_at_ms: Date.now() + 90_000, graph: { plugins: [{ plugin_id: id, rev, external_imports: [], entries: [entry] }] },
      assembly: { active_plugins: [id], views: viewsFor ? viewsFor(id, entry) : [{ ...view(id, 'a'), module_url: entry }] } };
    renewals.set(path + '/' + lease_id + '/renew', lease);
    return Response.json(lease);
  }));
  return { opened, closed, deny: () => { denied = true; } };
}

afterEach(() => { cleanup(); vi.unstubAllGlobals(); load.mockClear(); });

it('keeps inactive view metadata visible and pins each visited page across navigation and publication', async () => {
  const { opened, closed } = leases();
  const ui = renderHook(({ assembly, active }) => usePackageComposition(assembly, null, 'owner', active), {
    initialProps: { assembly: publication(), active: 'host:plugins' },
  });
  await act(async () => {});
  expect(opened).toEqual([]);
  expect(ui.result.current.visible).toEqual([reports, legacy]);
  expect(load.mock.calls.some(([, url]) => url)).toBe(false);

  ui.rerender({ assembly: publication(), active: viewId(reports) });
  expect(ui.result.current.unavailable).toMatchObject([{ id: reports }]);
  await waitFor(() => expect(ui.result.current.pages.has(reports)).toBe(true));
  const first = ui.result.current.pages.get(reports)!;
  expect(ui.result.current.pageUpdates).toEqual([]);
  ui.rerender({ assembly: publication([legacy, reports]), active: viewId(legacy) });
  await waitFor(() => expect(ui.result.current.pages.has(legacy)).toBe(true));
  ui.rerender({ assembly: publication(undefined, 'b'), active: viewId(reports) });
  expect(ui.result.current.pages.get(reports)).toBe(first);
  expect(ui.result.current.generations?.[reports]).toBe('a');
  expect(ui.result.current.pageUpdates).toEqual([reports, legacy]);
  expect(opened).toEqual([reports, legacy]);
  ui.rerender({ assembly: publication([legacy]), active: 'host:plugins' });
  expect(ui.result.current.pages.has(reports)).toBe(false);
  expect(closed).toContain(first.lease_id);
  ui.rerender({ assembly: publication(), active: 'host:plugins' });
  await act(async () => {});
  expect(opened).toEqual([reports, legacy]);
});

it('blocks a denied renewal and does not fall through to a live, unleased module', async () => {
  const { opened, deny } = leases();
  const ui = renderHook((rev: string) => usePackageComposition(publication([reports], rev), null, 'owner', viewId(reports)),
    { initialProps: 'a' });
  await waitFor(() => expect(ui.result.current.pages.has(reports)).toBe(true));
  deny();
  ui.rerender('b');
  await waitFor(() => expect(ui.result.current.pages.has(reports)).toBe(false));
  expect(ui.result.current.unavailable[0].loaded?.error).toBeInstanceOf(Error);
  expect(ui.result.current.visible).toEqual([]);
  expect(opened).toEqual([reports]);
});

it('loads a selected overlay and clears visited pages on account changes', async () => {
  const { opened, closed } = leases();
  const ui = renderHook(({ actor, overlay }) =>
    usePackageComposition(publication(), null, actor, 'host:plugins', overlay),
  { initialProps: { actor: 'owner', overlay: viewId(reports) } });
  await waitFor(() => expect(ui.result.current.pages.has(reports)).toBe(true));
  const old = ui.result.current.pages.get(reports)!;
  ui.rerender({ actor: 'owner', overlay: '' });
  expect(ui.result.current.pages.get(reports)).toBe(old);
  ui.rerender({ actor: 'viewer', overlay: '' });
  expect(ui.result.current.pages.size).toBe(0);
  expect(closed).toEqual([old.lease_id]);
  ui.rerender({ actor: 'viewer', overlay: viewId(reports) });
  await waitFor(() => expect(ui.result.current.pages.has(reports)).toBe(true));
  expect(ui.result.current.pages.get(reports)?.lease_id).not.toBe(old.lease_id);
  expect(opened).toEqual([reports, reports]);
});

it('requires both the module grant and parallel lease support for explicit on-demand views', async () => {
  const { opened } = leases();
  const data = publication([reports]);
  const initialProps: UiAssemblyDto = { ...data, parallel_plugins: [] };
  const ui = renderHook((assembly: UiAssemblyDto) => usePackageComposition(assembly, null, 'owner', viewId(reports)),
    { initialProps });
  expect(ui.result.current.unavailable).toMatchObject([{ id: reports, denied: true }]);
  ui.rerender({ ...data, views: [{ ...data.views[0], module_url: null }] });
  expect(ui.result.current.unavailable).toMatchObject([{ id: reports, denied: true }]);
  await act(async () => {});
  expect(opened).toEqual([]);
});

it('tracks independent per-view leases and deduplicates pageUpdates for multi-view plugins', async () => {
  const detailView = (rev: string): UiAssemblyViewDto => ({
    ...view(reports, rev),
    full_view_id: reports + ':detail',
    view: { ...view(reports, rev).view, id: 'detail', title: 'Detail' },
  });
  const { opened } = leases((id, entry) => [
    { ...view(id, 'a'), module_url: entry },
    { ...detailView('a'), module_url: entry },
  ]);
  const multi = (rev: string): UiAssemblyDto => ({
    active_plugins: [reports],
    parallel_plugins: [reports],
    views: [view(reports, rev), detailView(rev)],
    on_demand_views: [viewId(reports), reports + ':detail'],
    commands: [],
    slots: [],
    settings_sections: [],
    plugin_generations: { [reports]: rev },
  });
  const ui = renderHook(({ rev, active }) => usePackageComposition(multi(rev), null, 'owner', active), {
    initialProps: { rev: 'a', active: viewId(reports) },
  });
  await waitFor(() => expect(ui.result.current.bindings.viewPages?.has(viewId(reports))).toBe(true));
  expect(ui.result.current.bindings.viewPages?.has(reports + ':detail')).toBe(false);
  ui.rerender({ rev: 'a', active: reports + ':detail' });
  await waitFor(() => expect(ui.result.current.bindings.viewPages?.has(reports + ':detail')).toBe(true));
  const firstLease = ui.result.current.bindings.viewPages?.get(viewId(reports))?.lease_id;
  const secondLease = ui.result.current.bindings.viewPages?.get(reports + ':detail')?.lease_id;
  expect(firstLease).toBeTruthy();
  expect(secondLease).toBeTruthy();
  expect(secondLease).not.toBe(firstLease);
  ui.rerender({ rev: 'b', active: reports + ':detail' });
  expect(ui.result.current.pageUpdates).toEqual([reports]);
  expect(opened).toEqual([reports, reports]);
});
