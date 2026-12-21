import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, renderHook, screen } from '@testing-library/react';
import type { PropsWithChildren } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { LocalOperation, RecoveryStore } from '@agistack/plugin-ui-sdk';
import { createAgentRuntimeClient } from './agentRuntimeClient';
import { DeliveryNotice } from './DeliveryNotice';
import { RecoveryProvider } from './recovery';
import { useSessionStore } from './sessionStore';
import { useAgentDelivery } from './useAgentDelivery';

const state = useSessionStore.getState;
const operation = {id: 'op1', kind: 'send', text: 'Remote question'};
const path = '/operations/op1?session_id=here';
const done = {session_id: 'here', operation_id: 'op1', task_id: 'task1',
  status: 'completed', revision: 10, session_created_at_ms: 42};
const answer = {...done, final_text: 'Verified reply'};

afterEach(() => {
  cleanup();
  state().reset();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

async function setup(fetch: ReturnType<typeof vi.fn>, saved?: LocalOperation) {
  vi.useFakeTimers();
  state().setActiveSession('here');
  state().setSessionSummaries([{session_id:'here', created_at_ms:42, updated_at_ms:45, title:null,
    workspace_root:null, pinned:false, archived:false, agent_preset:null, parent_session_id:null}]);
  state().ingestWireFrame({wire:'session_event',session_id:'here',event:{
    seq:1,timestamp_ms:1,event_type:'user_message',text:'Local turn',payload:{
      type:'user_message',data:{message_id:'op-old',source:{kind:'user'},content:[{kind:'text',text:'Local turn'}]},
    },
  }});
  const {sdk} = createTestUiSdk('agistack.agent-runtime', {fetch});
  const client = createAgentRuntimeClient(sdk);
  const ws = {current:{connect:vi.fn(),close:vi.fn(),send:vi.fn(() => true)}};
  const storage: RecoveryStore = {
    load: async () => ({draft:'',operations:saved ? [saved] : []}),
    remember: vi.fn(async (op: LocalOperation) => { saved=op; return true; }),
    onForget: () => () => {}, saveDraft: vi.fn(), forget: vi.fn(async () => true),
  };
  const owner = () => storage;
  const wrapper = ({children}: PropsWithChildren) => <RecoveryProvider value={owner}>{children}</RecoveryProvider>;
  const hook = renderHook(() => useAgentDelivery(sdk,client,ws,'here',true), {wrapper});
  function Notices() {
    const pending = useSessionStore(s=>s.pendingInputsBySession.here);
    return (pending ?? []).filter(row => row.deferred).map(input =>
      <DeliveryNotice key={input.id} sid="here" input={input} routes={sdk.routes} restore={vi.fn()} />);
  }
  render(<Notices/>, {wrapper});
  await act(async()=>{});
  if (!saved) {
    await act(async()=>{ await hook.result.current.send('here',operation); });
    await act(()=>vi.advanceTimersByTimeAsync(10000));
  }
  return {storage,send:ws.current.send};
}

it('recovers a remote answer with read-only requests and keeps the local transcript intact', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({...done,status:'accepted',revision:9})
    .mockResolvedValueOnce(done).mockResolvedValueOnce(answer);
  const {storage,send} = await setup(fetch);
  await act(()=>vi.advanceTimersByTimeAsync(4000));
  expect(screen.getByText(answer.final_text)).toBeVisible();
  expect(screen.getByText(operation.text)).toBeVisible();
  expect(screen.queryByText('Waiting for confirmation')).toBeNull();
  expect(fetch.mock.calls.map(([url])=>url)).toEqual([path,path,path+'&include_final_text=true']);
  expect(fetch.mock.calls.every(([,init])=>!init?.method || init.method==='GET')).toBe(true);
  expect(send).toHaveBeenCalledTimes(1);
  expect(storage.forget).not.toHaveBeenCalled();
  expect((await storage.load()).operations).toEqual([{...operation,kind:'remote'}]);
  expect(JSON.stringify(state())).not.toContain(answer.final_text);
  expect(state().eventsBySession.here.map(e=>e.text)).toEqual(['Local turn']);
});

it.each([
  {operation_id:'wrong'}, {session_id:'other'}, {task_id:'other'}, {revision:9}, {revision:11},
  {session_created_at_ms:13}, {status:'failed'}, {successor_id:'later'}, {final_text:undefined},
])('does not expose mismatched results for %j', async changed => {
  const fetch = vi.fn().mockResolvedValueOnce(done).mockResolvedValue({...answer,...changed});
  const {storage}=await setup(fetch,operation);
  expect(fetch.mock.calls.map(([url])=>url)).toEqual([path,path+'&include_final_text=true']);
  expect(screen.queryByText(answer.final_text)).toBeNull();
  expect(screen.getByText(/Remote task receipt unconfirmed/)).toBeVisible();
  expect(storage.forget).not.toHaveBeenCalled();
});

it.each(['cancelled','failed','rejected'])('shows a %s remote send without retrieving text', async status => {
  const fetch = vi.fn().mockResolvedValue({...answer,status});
  const {storage}=await setup(fetch,operation);
  expect(fetch).toHaveBeenCalledOnce();
  expect(screen.getByRole('status')).toHaveTextContent(new RegExp(status,'i'));
  expect(screen.queryByText(answer.final_text)).toBeNull();
  expect(storage.forget).not.toHaveBeenCalled();
});

it('never offers to resubmit even after a remote receipt disappears on restart', async () => {
  const fetch = vi.fn().mockResolvedValue({session_id:'here',operation_id:'op1',status:'not_found'});
  const confirm = vi.spyOn(window,'confirm').mockReturnValue(true);
  const {send}=await setup(fetch,{...operation,kind:'remote'});
  await act(async()=>{fireEvent.click(screen.getByText('Check receipt'));});
  expect(screen.queryByText('Copy to draft')).toBeNull();
  expect(confirm).not.toHaveBeenCalled();
  expect(send).not.toHaveBeenCalled();
  expect(fetch.mock.calls.every(([url])=>url===path)).toBe(true);
});

it('drops late answers after a session change', async () => {
  let release!: (data: typeof answer) => void;
  const fetch = vi.fn().mockResolvedValueOnce(done)
    .mockReturnValueOnce(new Promise(resolve=>{ release=resolve; }));
  await setup(fetch,operation);
  expect(fetch).toHaveBeenCalledTimes(2);
  await act(async()=>{ state().setActiveSession('other'); release(answer); });
  expect(screen.queryByText(answer.final_text)).toBeNull();
});

it.each([
  {session_created_at_ms:5}, {session_created_at_ms:undefined}, {task_id:'bad id'}, {revision:undefined}, {revision:-1}, {successor_id:'replacement'},
  {status:'not_a_status'}, {failure:{code:'OPERATION_CONFLICT'}},
])('keeps a remote send read-only when its first receipt cannot be verified %j', async changed => {
  const fetch = vi.fn().mockResolvedValue({...answer,...changed});
  const {storage} = await setup(fetch,operation);
  expect(fetch.mock.calls.map(([url])=>url)).toEqual([path]);
  expect(screen.queryByText(answer.final_text)).toBeNull();
  expect(screen.queryByRole('button',{name:'Copy to draft'})).toBeNull();
  expect((await storage.load()).operations[0]?.kind).toBe('remote');
});

it('pins the task and revision across manual checks after a missed acknowledgement', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({...done,task_id:undefined,status:'not_found'})
    .mockResolvedValueOnce({...done,status:'running'})
    .mockResolvedValueOnce({...done,task_id:'swapped',revision:11}).mockResolvedValue(answer);
  await setup(fetch,{...operation,kind:'remote'});
  const check = () => act(async()=>{ fireEvent.click(screen.getByText('Check receipt')); });
  await check();
  expect(screen.getByRole('status')).toHaveTextContent('Running remotely');
  await check();
  expect(fetch.mock.calls.map(([url])=>url)).toEqual([path,path,path]);
  expect(screen.queryByText(answer.final_text)).toBeNull();
  expect(screen.getByRole('status')).toHaveTextContent('Remote task receipt unconfirmed.');
});

it('keeps checking the original send while the router is waiting for its remote task id', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({...done,revision:9,status:'accepted',task_id:undefined,message_id:'op-op1'})
    .mockResolvedValueOnce(done).mockResolvedValueOnce(answer);
  const {send}=await setup(fetch);
  await act(()=>vi.advanceTimersByTimeAsync(15000));
  expect(screen.getByText(answer.final_text)).toBeVisible();
  expect(send).toHaveBeenCalledOnce();
  expect(fetch.mock.calls.map(([url])=>url)).toEqual([path,path,path+'&include_final_text=true']);
});

it('does not turn an early receipt miss into a local delivery warning', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({...done,task_id:undefined,status:'not_found'})
    .mockResolvedValueOnce(done).mockResolvedValueOnce(answer);
  const {send}=await setup(fetch);
  expect(screen.getByText(answer.final_text)).toBeVisible();
  expect(send).toHaveBeenCalledOnce();
});

it('keeps a matching, delayed local event on the normal timeline', async () => {
  const fetch = vi.fn().mockResolvedValue({...done,task_id:undefined,status:'accepted',message_id:'op-op1'});
  const {send}=await setup(fetch);
  await act(async()=>{
    state().ingestWireFrame({wire:'session_event',session_id:'here',event:{
      seq:2,timestamp_ms:2,event_type:'user_message',text:'Local input',payload:{
        type:'user_message',data:{message_id:'op-op1',source:{kind:'user'},content:[{kind:'text',text:'Local input'}]},
      },
    }});
  });
  await act(()=>vi.advanceTimersByTimeAsync(30000));
  expect(send).toHaveBeenCalledOnce();
  expect(state().pendingInputsBySession.here).toBeUndefined();
  expect(state().eventsBySession.here.map(e=>e.text)).toEqual(['Local turn','Local input']);
  expect(screen.queryByTestId('remote-turn')).toBeNull();
});
