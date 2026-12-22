import { expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { editorGuard, guestEditor, invalidateSelectors, subscribeSelector } from './editorChannel';
import { popupBounds } from './composerPopup';

it('sends only guard states and lets the shell own the discard dialog', async () => {
  const signal = new AbortController();
  const removed = vi.fn();
  let check!: () => boolean | string;
  const update = editorGuard((guard:typeof check) => { check = guard; return removed; }, signal.signal, () => 'Discard unsaved edits?')!;
  const send = vi.fn((_method:string,state:unknown)=>update(state));
  const register = guestEditor(send);
  const clean = register(()=>true);
  await Promise.resolve();
  expect(check()).toBe(true);
  const unmark = register(()=>'sensitive guest message');
  await Promise.resolve();
  expect(check()).toBe('Discard unsaved edits?');
  expect(send).toHaveBeenCalledWith('guard','dirty');
  expect(JSON.stringify(send.mock.calls)).not.toContain('sensitive');
  const finish = register(()=>false);
  await Promise.resolve();
  expect(check()).toBe(false);
  update('unknown');
  expect(check()).toBe(false);
  finish();
  await Promise.resolve();
  expect(check()).toBe('Discard unsaved edits?');
  unmark();
  clean();
  await Promise.resolve();
  expect(check()).toBe(true);
  signal.abort();
  expect(removed).toHaveBeenCalledOnce();
});

it('invalidates the matching live selector without passing a credential or model across documents', () => {
  const signal = new AbortController();
  const reload = vi.fn();
  const sdk = {scope:{}} as PluginUiSdk;
  subscribeSelector(sdk,signal.signal,reload);
  invalidateSelectors({scope:{}} as PluginUiSdk);
  expect(reload).not.toHaveBeenCalled();
  invalidateSelectors({...sdk});
  expect(reload).toHaveBeenCalledWith();
  signal.abort();
  invalidateSelectors(sdk);
  expect(reload).toHaveBeenCalledOnce();
});

it('only the shell selects the popup anchor and clamps the menu to the viewport', () => {
  const bounds = popupBounds({left:184,bottom:180,width:42} as DOMRect,240,4096);
  expect(bounds).toEqual({x:6,y:6,w:228,h:174,offset:178,trigger:42});
  expect(popupBounds({left:23,bottom:800,width:160} as DOMRect,1440,4096)).toEqual({
    x:23,y:440,w:320,h:360,offset:0,trigger:160,
  });
});
