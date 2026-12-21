import { render } from '@/integration/render';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createPluginUiSdk } from '../../host/PluginUiSdk';
import { recoveryStore } from '@/host/useRecoveryStore';
import { RecoveryProvider } from '@/integration/RecoveryProvider';
import { draftBot } from '@agistack/bot-ui/testing';
import BotWorkspace from '@agistack/bot-ui';
import type { BotMessage } from '@agistack/bot-contracts/generated/BotMessage';

async function setup(recovered = false) {
  const owner = crypto.randomUUID();
  const target = 'acp:demo';
  const bot = {...draftBot(), autonomous:false, id:'coord', name:'Coordinator', version:2, workspace:'project', tools:['read','write','list'],
    targets:[target], acp_grants:[{target, binding:'image', transport:'docker_stdio', workspace:'changes', allow_network:false}]};
  const store = recoveryStore(owner,'agistack.bot','bot:coord');
  if (recovered) await store.remember({kind:'acp_message', id:'previous', text:'Review these'}, false);
  const sent: BotMessage[] = [];
  const sdk = createPluginUiSdk('agistack.bot',{getPrincipal:()=>null,navigate:vi.fn(),notify:vi.fn()});
  const fetch=vi.spyOn(sdk.routes,'fetch').mockImplementation(async (path,init)=>{
    const body=init?.body? JSON.parse(String(init.body)) : null;
    if (path.startsWith('/events?') || path==='/snapshot') return {revision:1,bots:[bot],messages:[],rooms:[],tasks:[]};
    if (path.startsWith('/history?')) return [];
    if (path.startsWith('/operations/')) return {operation_id:'previous',status:'not_found'};
    if (path.startsWith('/acp/files?')) return ['one.rs','two.rs'];
    if (path==='/acp/preview') return {request:body,bot_version:2,binding:'snapshot',workspace:'changes',allow_network:false,
      files:body.paths.map((p:string)=>({path:p,size:19,version:'v1'}))};
    if (path==='/acp/messages' || path==='/messages') {
      sent.push(body);
      return {message_id:body.message_id,task_id:'task',request_id:'request'};
    }
    throw new Error(path);
  });
  render(<RecoveryProvider owner={owner}><BotWorkspace sdk={sdk} host={{}} /></RecoveryProvider>);
  const input=await screen.findByRole('textbox');
  return {input,sent,fetch};
}

it('previews one recipient, edits and new files, then sends only through the scoped route',async()=>{
  const {input,sent,fetch}=await setup();
  fireEvent.change(input,{target:{value:'Review these'}});
  fireEvent.click(screen.getByRole('button',{name:/选择外发文件|Choose files for ACP/}));
  fireEvent.click(await screen.findByRole('checkbox',{name:'one.rs'}));
  fireEvent.click(screen.getByRole('checkbox',{name:/允许修改 one.rs|Allow edits to one.rs/}));
  fireEvent.change(screen.getByLabelText(/允许新建的路径|New paths/),{target:{value:'new.rs'}});
  fireEvent.click(screen.getByRole('button',{name:/预览外发范围|Preview sharing/}));
  await screen.findByText(/19 B/);
  expect(sent).toHaveLength(0);
  fireEvent.click(screen.getByRole('button',{name:/确认并发送|Confirm and send/}));
  await waitFor(()=>expect(sent).toHaveLength(1));
  expect(sent[0].acp_selection?.request).toEqual({bot_id:'coord',target:'acp:demo',paths:['one.rs'],editable:['one.rs'],create:['new.rs']});
  expect(fetch.mock.calls.some(([p])=>p==='/messages')).toBe(false);
});

it('never restores an unacknowledged scoped message as a whole-workspace send',async()=>{
  const {input,sent}=await setup(true);
  await waitFor(()=>expect((input as HTMLTextAreaElement).value).toEqual('Review these'));
  fireEvent.keyDown(input,{key:'Enter'});
  expect(screen.getByRole('button',{name:/发送消息|Send message/}).hasAttribute('disabled')).toBe(true);
  expect(sent).toEqual([]);
});
