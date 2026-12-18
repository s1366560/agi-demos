import { workspaceScope } from '@agistack/dev-workspace-ui/runtime';
import { createPluginUiSdk } from '../PluginUiSdk';
import { SlotHost as PluginOutlet, PluginSdkProvider, usePluginSdk, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { PluginSurface } from '../PluginSurface';
import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it } from 'vitest';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import { catalog, scopedNavigation } from './assembly';

const tab = (plugin: string): UiAssemblySlotDto => ({
  plugin_id: plugin, slot: 'rightbar.tab.body', id: 'preview', title: plugin, description: '', order: 5,
  entry: 'ui/client.mjs', export_name: 'Preview', scope: 'session', renderer: 'client_module',
  asset_url: null, badge: null, action_event: null, action_view: null, match_key: null,
  module_url: '/api/v1/plugins/' + plugin + '/assets/ui/client.mjs?rev=' + 'a'.repeat(64),
  tab: { icon: 'files', multiple: true, keep_mounted: false, locations: ['right'], default_location: 'right' },
});
afterEach(cleanup);

it('assembles only current, visible modules and never merges different publishers by local id', () => {
  const a = tab('one');
  const b = tab('two');
  const root = { ...a, slot: 'workspace.rightbar', scope: 'root' as const, tab: undefined };
  const slots = [a, b, root, { ...a, id: 'bad', module_url: b.module_url }, tab('disabled')];
  expect(catalog(slots, ['one','two'], null, s => s).entries).toEqual([]);
  const model = catalog(slots, ['one','two'], 's', s => s);
  expect(model.root).toEqual(root);
  expect(model.entries.map(e => e.id)).toEqual(['one:preview','two:preview']);
  expect(catalog(slots, ['two'], 's', s => s).root).toBeUndefined();
});

it('renders only the authorized owner and revision, even for a competing wildcard or dynamic slot', () => {
  const registry = new SlotRegistry();
  const slot = 'rightbar.tab.body';
  registry.defineSlot(slot, 'keyed');
  const own = {id:'plugin-slot:one:preview', pluginId:'one', rev:'r1'};
  registry.register(slot, { ...own, pluginId:'two', id:'bad', matchKey:'*', render: () => 'leaked' });
  registry.register(slot, { ...own, boundSessionId:'s', render: () => 'intercepted' });
  registry.register(slot, { ...own, render: () => 'safe' });
  const tree = (rev:string) => <SlotRegistryProvider registry={registry}>
    <SlotHost name={slot} only={{...own, rev}} props={{sessionId:'s'}} />
  </SlotRegistryProvider>;
  const view = render(tree('r1'));
  expect(screen.getByText('safe')).toBeVisible();
  view.rerender(tree('r2'));
  expect(view.container.textContent).toBe('');
});

it('limits plugin navigation to its own contributions and the current session and SDK lifetime', () => {
  const opened: string[] = [];
  const signal = new AbortController();
  let session = 'one';
  const api = scopedNavigation('demo', () => session, signal.signal, () => ({
    sessionId: 'one', nav: {
      openTab: ({entryId}) => { opened.push(entryId); return 'example'; },
      openResource: () => undefined, toggleBottom() {}, toggleRightbar() {}, closeTab() {}, focusTab() {}, moveTab() {},
    },
  }));
  api.openTab({entryId:'other:file'});
  api.openTab({entryId:'demo:file'});
  session = 'two';
  api.openTab({entryId:'demo:file'});
  session = 'one';
  signal.abort();
  api.openTab({entryId:'demo:file'});
  expect(opened).toEqual(['demo:file']);
});

it('keeps host layout mounts private when a plugin requests an outlet with forged props', () => {
  const registry = new SlotRegistry();
  const slot = 'workspace.rightbar';
  registry.register(slot, { id: 'plugin-slot:one:preview', pluginId: 'one', render: () => 'intercepted' });
  render(<SlotRegistryProvider registry={registry}><PluginSurface>
    <PluginOutlet name={slot} props={{ sessionId: 'other' }} fallback="not accessible" />
  </PluginSurface></SlotRegistryProvider>);
  expect(screen.getByText('not accessible')).toBeVisible();
});

it('revokes navigation from retired slot callbacks even if the user returns to the same session', async () => {
  let sessionId = 'a';
  const calls: string[] = [];
  const sdk = createPluginUiSdk('agistack.dev-workspace', {
    getPrincipal: () => null, getActivePlugins: () => ['agistack.dev-workspace'],
    navigate() {}, notify() {},
    sources: { workspace: workspaceScope, session: {
      subscribe: () => () => {},
      getWorkspaceSummary: () => undefined,
      getSnapshot: () => ({ sessionId, projections: {}, teamTasks: [] }),
    } },
    readNavigation: () => ({ sessionId, nav: {
      openTab: () => { calls.push(sessionId); return 'tab'; },
      openResource: () => { calls.push(sessionId); return 'resource'; },
      toggleRightbar() {}, toggleBottom() {}, moveTab() {}, focusTab() {}, closeTab() {},
    } }),
  });
  let mounted!: PluginUiSdk;
  function Capture() {
    mounted = usePluginSdk();
    return null;
  }
  const tree = () => <PluginSdkProvider sdk={sdk} sessionId={sessionId}><Capture /></PluginSdkProvider>;
  const view = render(tree());
  const retired = mounted;
  const spec = { entryId: 'agistack.dev-workspace:files' };
  retired.rightbar?.openTab(spec);
  sessionId = 'b';
  view.rerender(tree());
  retired.rightbar?.openTab(spec);
  mounted.rightbar?.openTab(spec);
  sessionId = 'a';
  view.rerender(tree());
  retired.rightbar?.openTab(spec);
  expect(calls).toEqual(['a', 'b']);
  await expect(retired.commands.execute('workspace.openFile', { path: 'old' })).rejects.toThrow();
  await mounted.commands.execute('workspace.openFile', { path: 'current' });
  expect(calls).toEqual(['a', 'b', 'a']);
});

it('resolves a tab title and description from its owner without letting other packages rename it', () => {
  const key = 'rightbar.tab.plan';
  const slots = ['one','two'].map(id => ({ ...tab(id), title:key, description:'rightbar.description.plan' }));
  const messages = {
    one: { en: { [key]:'Plan', 'rightbar.description.plan':'Review' }, 'zh-CN': { [key]:'计划' } },
    two: { en: { [key]:'Other' } },
  };
  const entries = catalog(slots,['one','two'],'s',k => k, messages, 'zh-CN').entries;
  expect(entries[0]).toMatchObject({title:'计划',description:'Review'});
  expect(entries[1]).toMatchObject({title:'Other',description:'rightbar.description.plan'});
  expect(catalog(slots,['one'],'s',k => k, {}, 'en').entries[0].title).toBe(key);
});
