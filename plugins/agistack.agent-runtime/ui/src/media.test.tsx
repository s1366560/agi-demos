import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, it, expect, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { AttachmentUrlProvider, MarkdownBody } from '@agistack/ui-primitives';
import { MessageIconActions, UserAttachments } from './timeline/MessagePrimitives';
import { ToolCopyButton } from './timeline/ToolBlockBodies';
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

it('delegates local image downloads and clipboard actions without granting browser APIs',async()=>{
  const {sdk}=createTestUiSdk('agistack.agent-runtime');
  const media={download:vi.fn().mockResolvedValue(undefined),copyText:vi.fn().mockResolvedValue(undefined)};
  vi.stubGlobal('URL',Object.assign(class extends URL {},{createObjectURL:()=> 'blob:local',revokeObjectURL:vi.fn()}));
  const fetchBlob=vi.fn(async()=>new Blob(['image'],{type:'image/png'}));
  const source=protectedAttachments({...sdk,routes:{...sdk.routes,fetchBlob}},'unavailable',media);
  const {container}=render(<AttachmentUrlProvider value={source}>
    <MarkdownBody text={'[image:att-preview]\n```js\nhello\n```'} />
    <UserAttachments imageIds={['att-one']}/>
    <MessageIconActions variant="user" alwaysVisible copyText="prompt"/>
    <ToolCopyButton text="result"/>
  </AttachmentUrlProvider>);
  for (const id of ['att-preview','att-one']) {
    const img=screen.getByAltText(id);
    await waitFor(()=>expect(img.getAttribute('src')).toBe('blob:local'));
    fireEvent.click(img);
    fireEvent.click(screen.getByRole('button',{name:'Download'}));
    expect(media.download).toHaveBeenCalledWith('/attachments/'+id,id);
    fireEvent.click(screen.getByRole('button',{name:'Close'}));
  }
  fireEvent.click(container.querySelector('.md-code-actions button:last-child')!);
  fireEvent.click(container.querySelector('.msg-action-btn')!);
  fireEvent.click(container.querySelector('.tool-mini-btn')!);
  await waitFor(()=>expect(media.copyText.mock.calls.map(([text])=>text)).toEqual(['hello','prompt','result']));
  expect(fetchBlob).toHaveBeenCalledTimes(2);
});
