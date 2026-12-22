import { describe, expect, it, vi } from 'vitest';
import { NotificationStore } from './store';
import { createPluginUiSdk, disposePluginUiSdk } from '../PluginUiSdk';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';

function assembly(granted = true, version = 'a'): UiAssemblyDto {
  return {
    active_plugins: ['one'], plugin_generations: { one: version },
    notification_policies: { one: { granted, types: ['notice'], reasons: [], actions: ['open_record'] } },
    views: [], commands: [], slots: [], settings_sections: [],
  };
}

describe('notification authorization', () => {
  it('bounds the fields a guest can keep in the preference queue', () => {
    const store = new NotificationStore();
    store.configure(assembly(), () => undefined);
    const client = store.connectPlugin('one','a',new AbortController().signal);
    const tooLong = 'x'.repeat(8193);
    for (const key of ['sessionId','viewId','context','detail','title']) {
      client.publishNotice({id:key,title:'Item',[key]:tooLong});
    }
    client.notify(tooLong);
    client.publishNotice({id:'valid',title:'Valid'});
    store.configure(assembly(), () => true);
    expect(store.read().current.map(item => item.id)).toEqual(['valid']);
  });

  it('requires an active, declared permission, checks actions and retires old publishers', () => {
    const store = new NotificationStore();
    const toast = vi.fn();
    const sdk = createPluginUiSdk('one', { generation: 'a', notices: store, notify: toast,
      navigate: vi.fn(), getPrincipal: () => null });
    const run = vi.fn();
    const issue = {id:'x', title:'Check', action: {id:'open_record', label:'Open', run}};
    sdk.ui.notify('Unauthorized');
    sdk.ui.publishNotice!(issue);
    expect(store.read().current).toEqual([]);
    store.configure(assembly(false), () => true);
    sdk.ui.publishNotice!(issue);
    expect(store.read().current).toEqual([]);
    store.configure(assembly(), () => true);
    sdk.ui.publishNotice!({...issue, action:{...issue.action, id:'other'}});
    sdk.ui.publishNotice!({...issue, kind:'action_required', reason:'other'});
    expect(store.read().current).toEqual([]);
    sdk.ui.publishNotice!(issue);
    const action = store.read().current[0]!.action!;
    store.configure(assembly(), () => false);
    expect(store.read().current).toEqual([]);
    action.run();
    expect(run).not.toHaveBeenCalled();
    store.configure(assembly(), () => true);
    sdk.ui.notify('Check this operation');
    expect(toast).not.toHaveBeenCalled();
    expect(store.read().current[0]?.title).toBe('Check this operation');
    store.configure(assembly(true,'b'), () => true);
    sdk.ui.publishNotice!(issue);
    sdk.ui.notify('Old connection');
    expect(store.read().current).toEqual([]);
    disposePluginUiSdk(sdk);
  });

  it('waits for preferences and clears drafts after withdrawal or revocation', () => {
    const store = new NotificationStore();
    const controller = new AbortController();
    store.configure(assembly(), () => undefined);
    const client = store.connectPlugin('one', 'a', controller.signal);
    const host = store.connect('one', controller.signal);
    host.publishNotice({id:'host', title:'Load failure'});
    client.publishNotice({id:'x', title:'One'});
    client.publishNotice({id:'y', title:'Two'});
    client.withdrawNotice('y');
    expect(store.read().current.map(n => n.id)).toEqual(['host']);
    store.configure(assembly(), () => true);
    expect(store.read().current.map(n => n.id)).toEqual(['x','host']);
    store.configure(assembly(false), () => true);
    store.configure(assembly(), () => true);
    expect(store.read().current.map(n => n.id)).toEqual(['host']);
  });

  it('allows host dismissal without a registered plugin action and bounds each publisher', () => {
    const store = new NotificationStore();
    const ui = assembly();
    ui.notification_policies!.one!.actions = [];
    store.configure(ui, () => true);
    const client = store.connectPlugin('one', 'a', new AbortController().signal);
    client.notify('Finished');
    expect(store.read().current[0]?.title).toBe('Finished');
    store.read().current[0]!.action!.run();
    expect(store.read().current).toEqual([]);
    for (let id = 1; id <= 68; id++) client.publishNotice({id:String(id),title:'Item'});
    expect(store.read().current).toHaveLength(64);
    client.withdrawNotice('3');
    client.publishNotice({id:'69',title:'Replacement'});
    expect(store.read().current[0]?.title).toBe('Replacement');
  });

  it('checks live ownership separately from a panel transport lease, including restored pins', () => {
    const store = new NotificationStore();
    const lease = {
      plugin_id:'one', generation:'panel', scope:'right', entry:'ui/client.mjs', expires_at_ms:1,
      lease_id:'bfbaae63-6600-45a1-bbed-676728e9637b', assembly:assembly(),
      graph:{plugins:[{plugin_id:'one', sandbox:true, rev:'a'.repeat(64), entries:[], config:{}, external_imports:[]}]},
    };
    const build = (notificationGeneration: string) => createPluginUiSdk('one',{
      lease, generation:'panel', notificationGeneration, notices:store,
      getPrincipal:()=>null, navigate:vi.fn(), notify:vi.fn(),
    });
    store.configure(assembly(), () => true);
    const origin = build('a');
    origin.ui.notify('Panel failed');
    expect(store.read().current).toHaveLength(1);
    store.configure(assembly(true,'b'), () => true);
    expect(origin.routes.url('/file')).toContain('__agistack_generation=panel');
    origin.ui.notify('Old result');
    lease.assembly = {...assembly(), notification_policies:{}};
    const restored = build('b');
    restored.ui.notify('Restored old artifact');
    expect(store.read().current).toHaveLength(0);
    disposePluginUiSdk(origin);
    disposePluginUiSdk(restored);
  });
});
