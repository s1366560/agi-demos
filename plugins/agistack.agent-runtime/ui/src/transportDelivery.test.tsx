import { act, cleanup, renderHook } from '@testing-library/react';
import type { PropsWithChildren } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { LocalOperation, RecoveryStore } from '@agistack/plugin-ui-sdk';
import type { ServerWireFrame } from '@agistack/plugin-contracts/generated/ServerWireFrame';
import { createAgentRuntimeClient } from './agentRuntimeClient';
import { RecoveryProvider } from './recovery';
import { useSessionStore } from './sessionStore';
import { useAgentDelivery } from './useAgentDelivery';

const state=useSessionStore.getState;
const operation={id:'op1',kind:'send',text:'hello'};
const updating:ServerWireFrame={wire:'error',operation_id:operation.id,session_id:'one',message:'updating',
  failure:{domain:'plugin',operation_id:operation.id,diagnostic_id:'d',code:'PLUGIN_UPDATING',
    effect:'none',severity:'warning',actions:['retry_safe']}};

afterEach(()=>{
  cleanup();
  state().reset();
  vi.useRealTimers();
});

async function setup() {
  vi.useFakeTimers();
  state().setActiveSession('one');
  const fetch=vi.fn().mockResolvedValue({operation_id:'op1',session_id:'one',status:'not_found'});
  const {sdk}=createTestUiSdk('agistack.agent-runtime',{fetch});
  const client=createAgentRuntimeClient(sdk);
  let finish:(result:boolean)=>void=()=>{};
  const send=vi.fn(()=>new Promise<boolean>(resolve=>{finish=resolve;}));
  const ws={current:{connect:vi.fn(),close:vi.fn(),send}};
  let saved:LocalOperation|undefined;
  const listeners=new Set<(id:string)=>void>();
  const store:RecoveryStore={
    load:async()=>({draft:'',operations:saved ? [saved] : []}),
    remember:async(op:LocalOperation)=>{saved=op; return true;},
    onForget:listener=>{listeners.add(listener);return ()=>listeners.delete(listener);},
    saveDraft:vi.fn(),
    forget:async id=>{listeners.forEach(listener=>listener(id)); saved=undefined;return true;},
  };
  const owner=()=>store;
  const wrapper=({children}:PropsWithChildren)=><RecoveryProvider value={owner}>{children}</RecoveryProvider>;
  const hook=renderHook(({online})=>useAgentDelivery(sdk,client,ws,'one',online),{wrapper,initialProps:{online:true}});
  await act(async()=>{});
  let result:Promise<boolean>|undefined;
  await act(async()=>{result=hook.result.current.send('one',operation);});
  return {send,fetch,store,hook,finish:async (ok:boolean)=>act(async()=>{finish(ok);await result;})};
}

it('uses the socket reply, not the Promise, to decide when to reconcile a failed send',async()=>{
  const {finish,send,fetch}=await setup();
  await act(()=>vi.advanceTimersByTimeAsync(1600));
  expect(fetch).not.toHaveBeenCalled();
  await finish(false);
  await act(()=>vi.advanceTimersByTimeAsync(0));
  expect(fetch.mock.calls.map(([url])=>url)).toEqual(['/operations/op1?session_id=one']);
  expect(send).toHaveBeenCalledOnce();
});

it('does not revive a retry after a matching event or disconnect precedes the socket reply',async()=>{
  const {finish,store,hook,send,fetch}=await setup();
  act(()=>hook.result.current.ingest(updating));
  await act(async()=>{await store.forget('op1');});
  await finish(true);
  hook.rerender({online:false});
  hook.rerender({online:true});
  await act(()=>vi.advanceTimersByTimeAsync(20000));
  expect(send).toHaveBeenCalledOnce();
  expect(fetch).not.toHaveBeenCalled();
});

it('waits for transmission before retrying a verified pre-admission rejection once, with the same operation id',async()=>{
  const {finish,hook,send,fetch}=await setup();
  act(()=>hook.result.current.ingest(updating));
  await act(()=>vi.advanceTimersByTimeAsync(2000));
  expect(send).toHaveBeenCalledOnce();
  await finish(true);
  await act(()=>vi.advanceTimersByTimeAsync(1000));
  expect(send).toHaveBeenCalledTimes(2);
  expect(send.mock.calls[0]).toEqual(send.mock.calls[1]);
  await finish(false);
  await act(()=>vi.advanceTimersByTimeAsync(0));
  expect(fetch).toHaveBeenCalledOnce();
  await act(()=>vi.advanceTimersByTimeAsync(20000));
  expect(send).toHaveBeenCalledTimes(2);
});
