import { describe, expect, it, vi } from 'vitest';
import { createPluginUiSdk, disposePluginUiSdk } from '../PluginUiSdk';
import { NotificationStore, isLocal } from './store';

describe('scoped notifications', () => {
  it('derives source from the SDK, isolates instances and retires actions immediately', () => {
    const notices = new NotificationStore();
    const opts = { notices, navigate: vi.fn(), notify: vi.fn(), getPrincipal: () => null };
    const one = createPluginUiSdk('one', opts);
    const two = createPluginUiSdk('two', opts);
    const run = vi.fn();
    const event = { id: 'x', source: 'forged', title: 'Review', action: { label: 'Open', run } };
    one.ui.publishNotice!(event);
    const first = notices.read().current[0]!;
    expect(first.source).toBe('one');
    two.ui.publishNotice!(event);
    one.ui.publishNotice!({ ...event, title: 'Review two' });
    expect(notices.read().current).toHaveLength(2);
    first.action!.run();
    expect(run).not.toHaveBeenCalled();
    const second = notices.read().current.find(n => n.source === 'one')!;
    second.action!.run();
    expect(run).toHaveBeenCalledOnce();
    one.ui.withdrawNotice!('x', 'resolved');
    one.ui.withdrawNotice!('x', 'resolved');
    expect(notices.read().recent).toHaveLength(1);
    expect(notices.read().recent[0]).not.toHaveProperty('action');
    second.action!.run();
    expect(run).toHaveBeenCalledOnce();
    disposePluginUiSdk(one);
    one.ui.publishNotice!(event);
    expect(notices.read().current.map(n => n.source)).toEqual(['two']);
    expect(notices.read().recent).toHaveLength(0);
    two.ui.withdrawNotice!('x');
    expect(notices.read().recent).toHaveLength(0);
    expect(notices.read().current).toHaveLength(0);
  });

  it('keeps active issues separate from bounded records and legacy text out of history', () => {
    const notices = new NotificationStore();
    const sdk = createPluginUiSdk('one', { notices, navigate: vi.fn(), notify: vi.fn(), getPrincipal: () => null });
    sdk.ui.publishNotice!({ id: 'x', title: 'Review' });
    sdk.ui.notify('raw diagnostic');
    expect(notices.read().recent).toHaveLength(0);
    for (let n = 0; n < 60; n++) notices.remember('one', 'Restored ' + n);
    notices.remember('one', 'Restored 59');
    expect(notices.read().current).toHaveLength(1);
    expect(notices.read().recent).toHaveLength(30);
    expect(notices.read().recent[0]?.title).toBe('Restored 59');
    expect(notices.read().recent[1]?.title).toBe('Restored 58');
  });

  it('suppresses only on the visible origin view and session', () => {
    const item = { id:'x', title:'Review', viewId:'chat', sessionId:'a', suppressWhenVisible:true };
    expect(isLocal(item, 'chat', 'a')).toBe(true);
    expect(isLocal(item, 'other', 'a')).toBe(false);
    expect(isLocal(item, 'chat', 'b')).toBe(false);
    expect(isLocal(item, undefined, 'a')).toBe(false);
    expect(isLocal({ ...item, suppressWhenVisible:false }, 'chat', 'a')).toBe(false);
  });
});

it('keeps plugin diagnostics out of current issues, accessible labels and recent records', () => {
  const store = new NotificationStore();
  const sdk = store.connect('plugin', new AbortController().signal);
  const run = vi.fn();
  sdk.publishNotice({
    id: 'upload', title: 'TypeError: private response', context: 'Authorization: unavailable',
    detail: '读取失败：/Users/example/draft.txt', action: { label: 'plugin.action.missing', run },
  });
  const current = store.read().current[0]!;
  expect(current.title).toBeTruthy();
  expect(current.detail).toBeFalsy();
  expect(current.context).toBeFalsy();
  expect(current.action).toBeUndefined();
  expect(current.title).not.toContain('private response');
  sdk.withdrawNotice('upload', 'resolved');
  expect(JSON.stringify(store.read().recent)).not.toMatch(/example|missing|private response|Authorization/);
});

it('lets visible panels handle an issue locally until the panel is covered or hidden', () => {
  const store = new NotificationStore();
  const publisher = store.connect('panel', new AbortController().signal);
  const record = {id: 'read', title: 'Unavailable', inline: true, sessionId: 's'};
  publisher.publishNotice(record);
  const first = store.read().current[0]!;
  expect(isLocal(first, 'chat', 's')).toBe(true);
  expect(isLocal(first, undefined, 's')).toBe(false);
  expect(isLocal(first, 'chat', 'other')).toBe(false);
  publisher.publishNotice({...record, inline: false});
  expect(store.read().current).toHaveLength(1);
  expect(isLocal(store.read().current[0]!, 'chat', 's')).toBe(false);
});
