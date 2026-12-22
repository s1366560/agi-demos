import { act, fireEvent, render } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createPluginUiSdk } from './PluginUiSdk';
import { SandboxIframeHost } from './SandboxIframeHost';

function dispatchSdkReq(source: Window, id: number, method: string, params: unknown) {
  return act(async () => {
    window.dispatchEvent(new MessageEvent('message', {
      source, origin:'null', data: {type:'agistack:sdk:request',id,method,params},
    }));
  });
}

it('binds structured notices to one document and drops its notices on reload', async () => {
  const sdk = createPluginUiSdk('demo.sandbox', {
    getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
  });
  const publishNotice = vi.fn();
  const withdrawNotice = vi.fn();
  const scoped = {...sdk, ui:{...sdk.ui, publishNotice, withdrawNotice}};
  const {container} = render(<SandboxIframeHost pluginId={sdk.pluginId} title="Notices"
    assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html" sdk={scoped}/>);
  const frame = container.querySelector('iframe')!;
  const win = frame.contentWindow!;
  const item = {id:'local', title:'Ready'};
  await dispatchSdkReq(win, 1, 'ui.publishNotice', {...item, kind:'action_required'});
  await dispatchSdkReq(win, 2, 'ui.publishNotice', {...item, action:{id:'open_record'}});
  await dispatchSdkReq(win, 3, 'ui.withdrawNotice', {id:'other'});
  expect(publishNotice).not.toHaveBeenCalled();
  expect(withdrawNotice).not.toHaveBeenCalled();
  await dispatchSdkReq(win, 4, 'ui.publishNotice', item);
  const owned = publishNotice.mock.calls[0]?.[0]?.id;
  expect(owned).toMatch(/.+\/local$/);
  fireEvent.load(frame);
  expect(withdrawNotice).toHaveBeenCalledWith(owned);
  await dispatchSdkReq(win, 5, 'ui.withdrawNotice', {id:'local'});
  expect(withdrawNotice).toHaveBeenCalledTimes(1);
});
