import { cleanup, render, screen, waitFor } from '@testing-library/react';
import { afterEach, it, expect, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { AttachmentUrlProvider, MarkdownBody } from '@agistack/ui-primitives';
import { UserAttachments } from './timeline/MessagePrimitives';
import { protectedAttachments } from './media';
import { StagedImage } from './composer/ComposerDock';

afterEach(() => {cleanup(); vi.unstubAllGlobals();});
it('fetches only visible local images under the SDK and revokes object URLs on unmount',async()=>{
  const {sdk}=createTestUiSdk('agistack.agent-runtime');
  const createObjectURL=vi.fn(()=> 'blob:test');
  const revokeObjectURL=vi.fn();
  vi.stubGlobal('URL',Object.assign(class extends URL {},{createObjectURL,revokeObjectURL}));
  const fetchBlob=vi.fn(async(path:string,_signal?:AbortSignal)=>new Blob(['x'],{
    type:path.includes('unsafe')?'text/html':'image/png',
  }));
  const media=protectedAttachments({...sdk,routes:{...sdk.routes,fetchBlob}},'unavailable');
  const {unmount}=render(<AttachmentUrlProvider value={media}>
    <MarkdownBody text="[image:att-preview]" allowImages/>
    <UserAttachments imageIds={['att-one','att-unsafe']}/>
    <StagedImage file={{id:'att-uploaded',filename:'uploaded',url:'/previous'}}/>
    <StagedImage file={{id:'local-1',filename:'local',url:'blob:local'}}/>
  </AttachmentUrlProvider>);
  await waitFor(()=>expect(screen.getByAltText('att-one').getAttribute('src')).toBe('blob:test'));
  expect(screen.getByAltText('att-preview').getAttribute('src')).toBe('blob:test');
  expect(screen.getByAltText('att-unsafe').hasAttribute('src')).toBe(false);
  expect(screen.getByAltText('uploaded').getAttribute('src')).toBe('blob:test');
  expect(screen.getByAltText('local').getAttribute('src')).toBe('blob:local');
  expect(fetchBlob).toHaveBeenCalledTimes(4);
  expect(createObjectURL).toHaveBeenCalledTimes(3);
  unmount();
  expect(revokeObjectURL).toHaveBeenCalledTimes(3);
  expect(fetchBlob.mock.calls.every(([,signal])=>signal?.aborted)).toBe(true);
});
