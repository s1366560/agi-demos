import {mkdtemp, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {act, cleanup, fireEvent, render, renderHook, screen, waitFor} from '@testing-library/react';
import {test, expect, vi, beforeEach, afterEach} from 'vitest';
import {localRecovery} from '../../desktop/electron/recoveryStore';

const owner = 'review-test-owner';
const sid = 'review-test-session';
const text = 'Synthetic review request';
const agent = 'agistack.agent-runtime';
const bot = 'agistack.bot';
let root;
let injectFailure;
let failedWrites;
let warnings;

const warned = () => { warnings++; };
beforeEach(async () => {
  vi.resetModules();
  root = await mkdtemp(join(tmpdir(), 'agistack-fake-profile-'));
  injectFailure = false;
  failedWrites = 0;
  warnings = 0;
  window.addEventListener('agistack:draft-unavailable', warned);
  vi.stubGlobal('agistackDesktop', {
    recovery(key, change) {
      if (injectFailure && change?.put) {
        injectFailure = false;
        failedWrites++;
        return Promise.reject(new Error('Injected single IPC write failure'));
      }
      return localRecovery(root, owner, key, change);
    },
  });
});
afterEach(async () => {
  cleanup();
  vi.useRealTimers();
  window.removeEventListener('agistack:draft-unavailable', warned);
  vi.unstubAllGlobals();
  await rm(root, {recursive: true, force: true});
});

async function recovery(plugin) {
  const {RecoveryProvider} = await import('./integration/RecoveryProvider');
  const {recoveryStore} = await import('./host/useRecoveryStore');
  const wrapper = ({children}) => <RecoveryProvider owner={owner}>{children}</RecoveryProvider>;
  return {wrapper, store: recoveryStore(owner, plugin, sid)};
}

test('reselect a temporary workspace after reload without persisting its path or changing message ID', async () => {
  const client = {
    operation: vi.fn(async () => ({status:'not_found'})), refresh: vi.fn(),
    send: vi.fn(async msg => ({message_id:msg.message_id, task_id:'task'})),
  };
  const {wrapper, store} = await recovery(bot);
  const {useOutbox} = await import('@agistack/bot-ui/testing');
  const mount = () => renderHook(() => useOutbox(client, sid), {wrapper});
  const first = mount();
  client.send.mockRejectedValueOnce(new Error('Transport unavailable'));
  act(() => first.result.current.setDraft({text}));
  act(() => first.result.current.send([], 'project-folder'));
  await waitFor(() => expect(first.result.current.items[0]?.status).toBe('absent'));
  const id = client.send.mock.calls[0][0].message_id;
  expect(JSON.stringify(await store.load())).not.toContain('project-folder');
  first.unmount();
  const second = mount();
  await waitFor(() => expect(second.result.current.items[0]?.status).toBe('absent'));
  act(() => second.result.current.retry(second.result.current.items[0]));
  expect(second.result.current.draft).toMatchObject({text, nonce:id});
  expect(second.result.current.requiresWorkspace).toBe(true);
  expect((await store.load()).draft).toBe('');
  act(() => second.result.current.send([]));
  expect(client.send).toHaveBeenCalledTimes(1);
  act(() => second.result.current.send([], 'project-folder'));
  await waitFor(() => expect(second.result.current.items[0]?.status).toBe('delivered'));
  expect(client.send.mock.calls[1][0]).toMatchObject({message_id:id, workspace_once:'project-folder'});
});

for (const fail of [false,true]) {
  test('Bot outbox preserves identity on cold reload, put failure = ' + fail, async () => {
    const posted = [];
    const client = {
      send: vi.fn(async msg => {
        posted.push(msg);
        return {message_id:msg.message_id, request_id:'request', task_id:'task'};
      }),
      operation: vi.fn(), refresh: vi.fn(),
    };
    const mountBot = async () => {
      const {wrapper, store} = await recovery(bot);
      const {useOutbox} = await import('@agistack/bot-ui/testing');
      const view = renderHook(() => useOutbox(client, sid), {wrapper});
      let saved;
      await act(async () => { saved = await store.load(); });
      return {view, store, saved};
    };
    const first = await mountBot();
    act(() => first.view.result.current.setDraft({text}));
    expect(await first.store.load()).toEqual({draft:text,operations:[]});
    injectFailure = fail;
    act(() => first.view.result.current.send([]));
    await waitFor(() => {
      const status = first.view.result.current.items[0]?.status;
      expect(status === 'delivered' || (fail && !posted.length && warnings > 0)).toBe(true);
    });
    await first.store.load();
    const firstSent = posted.length === 1;
    first.view.unmount();
    vi.resetModules(); // Drop renderer state only. Same owner, session and private profile directory.
    const second = await mountBot();
    if (second.saved.draft) {
      await waitFor(() => expect(second.view.result.current.draft.text).toBe(text));
      // Explicit second user click. No automatic resubmission is assumed.
      act(() => second.view.result.current.send([]));
      await waitFor(() => expect(second.view.result.current.items[0]?.status).toBe('delivered'));
      await second.store.load();
    }
    const duplicated = firstSent && posted.length > 1 && posted[0].text === posted[1].text &&
      posted[0].message_id !== posted[1].message_id;

    expect(failedWrites).toBe(Number(fail));
    expect(firstSent).toBe(!fail);
    expect(posted).toHaveLength(1);
    expect(duplicated).toBe(false);
  });

  test('Agent keeps an operation id after dispatch without echo, put failure = ' + fail, async () => {
    const {wrapper, store} = await recovery(agent);
    const {useAgentDelivery} = await import('@agistack/agent-runtime-ui/testing');
    const ws = {send:vi.fn(() => true)};
    await store.saveDraft(text);
    expect(await store.load()).toEqual({draft:text,operations:[]});
    injectFailure = fail;
    const hook = renderHook(() => useAgentDelivery({},{},{current:ws},sid,true),{wrapper});
    await act(async () => { await store.load(); });
    const op = {id:'agent-id',kind:'send',text};
    await act(async () => { await hook.result.current.send(sid,op); });
    const before = await store.load();
    hook.unmount();
    vi.resetModules();
    const after = await (await recovery(agent)).store.load();
    const sent = Boolean(ws.send.mock.calls.length);
    const keptId = after.operations.some(x => x.id === op.id);

    expect(failedWrites).toBe(Number(fail));
    expect(before).toEqual(after);
    expect(sent).toBe(!fail);
    expect(keptId).toBe(!fail);
    expect(after.draft).toBe(fail ? text : '');
  });
}

for (const during of [false,true]) {
  test('Stopping tracking is final, receipt query already in flight = ' + during, async () => {
    const {wrapper, store} = await recovery(agent);
    const {useAgentDelivery} = await import('@agistack/agent-runtime-ui/testing');
    const {useSessionStore} = await import('@agistack/agent-runtime-ui/testing');
    const {DeliveryNotice} = await import('@agistack/agent-runtime-ui/testing');
    useSessionStore.setState({activeSessionId:sid});
    const op = {id:'agent-stop',kind:'send',text};
    const deferred = Promise.withResolvers();
    const sdk = {routes:{fetch:vi.fn(() => deferred.promise)}};
    const ws = {send:vi.fn(() => true)};
    const hook = renderHook(() => useAgentDelivery(sdk,{},{current:ws},sid,true),{wrapper});
    await act(async () => { await store.load(); });
    function Notices() {
      const pending = useSessionStore(state => state.pendingInputsBySession[sid]);
      return (pending ?? []).filter(entry => entry.deferred).map(entry =>
        <DeliveryNotice key={entry.id} sid={sid} input={entry} routes={sdk.routes} restore={() => {}} />);
    }
    render(<Notices/>,{wrapper});
    vi.useFakeTimers();
    await act(async () => { await hook.result.current.send(sid,op); });
    act(() => hook.result.current.ingest({
      wire:'error',session_id:sid,operation_id:op.id,message:'Synthetic transport error',
    }));
    const stop = () => screen.queryByRole('button',{name:/Stop tracking|停止跟进/});
    expect(stop()).not.toBeNull();
    if (during) await act(async () => {
      await vi.advanceTimersByTimeAsync(10000);
      await store.load();
    });
    await act(async () => {
      fireEvent.click(stop());
      expect((await store.load()).operations).toHaveLength(0);
    });
    expect(stop()).toBeNull();
    await act(async () => {
      if (!during) await vi.advanceTimersByTimeAsync(10000);
      deferred.resolve({operation_id:op.id,session_id:sid,status:'not_found'});
      await Promise.resolve();
    });

    expect(sdk.routes.fetch).toHaveBeenCalledTimes(Number(during));
    expect(Boolean(stop())).toBe(false);
  });
}

test('Agent repeats only the original rejected command after a verified update, and stops on forget', async () => {
  const {wrapper,store} = await recovery(agent);
  const {useAgentDelivery,useSessionStore} = await import('@agistack/agent-runtime-ui/testing');
  useSessionStore.setState({activeSessionId:sid});
  const ws = {send:vi.fn(() => true)};
  const socket = {current:ws};
  const hook = renderHook(() => useAgentDelivery({},{},socket,sid,true),{wrapper});
  await act(async () => { await store.load(); });
  vi.useFakeTimers();
  const op = {id:'upgrade-retry',kind:'send',text,attachmentIds:['original-file'],preset:'dev'};
  const updating = {wire:'error',session_id:sid,operation_id:op.id,message:'Busy',
    failure:{domain:'plugin',code:'PLUGIN_UPDATING',operation_id:op.id,actions:['retry_safe'],
      effect:'none',retry_after_ms:1000,diagnostic_id:'blocked-a'}};
  await act(async () => {await hook.result.current.send(sid,op);});
  await store.saveDraft('separate draft');
  act(() => {
    hook.result.current.ingest(updating);
    hook.result.current.ingest(updating);
    vi.advanceTimersByTime(999);
  });
  expect(ws.send).toHaveBeenCalledTimes(1);
  await act(async () => {await vi.advanceTimersByTimeAsync(1);});
  expect(ws.send).toHaveBeenCalledTimes(2);
  expect(ws.send.mock.calls[1]).toEqual(ws.send.mock.calls[0]);
  expect((await store.load()).draft).toBe('separate draft');
  act(() => hook.result.current.ingest({...updating,failure:{...updating.failure,diagnostic_id:'blocked-b'}}));
  await act(async () => {await store.forget(op.id);});
  await act(async () => {await vi.advanceTimersByTimeAsync(40000);});
  expect(ws.send).toHaveBeenCalledTimes(2);
  hook.unmount();
});

test('only a runtime discard clears the matching queued steering operation', async () => {
  const {wrapper,store} = await recovery(agent);
  const {useAgentDelivery,useSessionStore} = await import('@agistack/agent-runtime-ui/testing');
  useSessionStore.setState({activeSessionId:sid});
  const socket = {current:{send:vi.fn(()=>true)}};
  const hook = renderHook(() => useAgentDelivery({},{},socket,sid,true), {wrapper});
  await act(async () => { await store.load(); });
  await act(async () => {
    await hook.result.current.send(sid,{id:'old',kind:'steer',text,turn:1});
    await hook.result.current.send(sid,{id:'other',kind:'steer',text,turn:2});
  });
  const discard = (plugin,seq,id='old') => ({wire:'session_event',session_id:sid,
    event:{event_type:'plugin_custom',seq,payload:{type:'plugin_custom',
      data:{plugin_id:plugin,event_type:'supervisor.steering_discarded.v1',payload:{message:'op-'+id}}}}});
  const pending = () => useSessionStore.getState().pendingInputsBySession[sid]?.map(op=>op.id) ?? [];
  act(()=>hook.result.current.ingest(discard('unrelated.plugin',1)));
  expect(pending()).toEqual(['old','other']);
  act(()=>hook.result.current.ingest(discard(agent,2)));
  expect(pending()).toEqual(['other']);
  await waitFor(async()=>expect((await store.load()).operations.map(op=>op.id)).toEqual(['other']));
  await act(async () => {
    await hook.result.current.send(sid,{id:'fresh',kind:'send',text});
    hook.result.current.ingest(discard(agent,3,'fresh'));
  });
  expect(pending()).toEqual(['other','fresh']);
  expect((await store.load()).operations.map(op=>op.id)).toEqual(['other','fresh']);
  hook.unmount();
});

test('Agent upgrade retry is disarmed by unknown effects, cancellation or disconnect', async () => {
  const {wrapper,store} = await recovery(agent);
  const {useAgentDelivery,useSessionStore} = await import('@agistack/agent-runtime-ui/testing');
  useSessionStore.setState({activeSessionId:sid});
  const ws = {send:vi.fn(() => true)};
  const socket = {current:ws};
  const hook = renderHook(online => useAgentDelivery({},{},socket,sid,online), {wrapper,initialProps:true});
  await act(async () => { await store.load(); });
  vi.useFakeTimers();
  async function sendDuringUpdate(id) {
    await act(async () => {await hook.result.current.send(sid,{id,kind:'send',text});});
    const frame = {wire:'error',session_id:sid,operation_id:id,message:'Busy',
      failure:{domain:'plugin',code:'PLUGIN_UPDATING',operation_id:id,actions:['retry_safe'],
        effect:'none',retry_after_ms:1000,diagnostic_id:id}};
    act(() => hook.result.current.ingest(frame));
    return frame;
  }
  const frame = await sendDuringUpdate('effect');
  act(() => hook.result.current.ingest({...frame,failure:{...frame.failure,effect:'unknown'}}));
  await act(async () => {await vi.advanceTimersByTimeAsync(1100);});
  await sendDuringUpdate('stop');
  await act(async () => {await hook.result.current.send(sid,{kind:'cancel',id:'cancel',turn:1});});
  await act(async () => {await vi.advanceTimersByTimeAsync(1100);});
  await sendDuringUpdate('disconnect');
  hook.rerender(false);
  await act(async () => {await vi.advanceTimersByTimeAsync(1100);});
  expect(ws.send.mock.calls.map(args => args[0].operation_id)).toEqual(['effect','stop','cancel','disconnect']);
  hook.unmount();
});

test('the same live review receives only one stop command even with a double click', async () => {
  const {wrapper,store} = await recovery(agent);
  const {useAgentDelivery,useSessionStore} = await import('@agistack/agent-runtime-ui/testing');
  useSessionStore.setState({activeSessionId:sid});
  const ws = {send:vi.fn(() => true)};
  const socket = {current:ws};
  const hook = renderHook(() => useAgentDelivery({},{},socket,sid,true),{wrapper});
  await act(async () => {await store.load();});
  await act(async () => {
    await Promise.all(['first','second'].map(id=>hook.result.current.send(sid,{id,kind:'cancel',turn:7})));
    await hook.result.current.send(sid,{id:'other-turn',kind:'cancel',turn:8});
  });
  expect(ws.send.mock.calls.map(([request])=>[request.operation_id,request.expected_turn])).toEqual([
    ['first',7], ['other-turn',8],
  ]);
  hook.unmount();
});

test('steering is never resubmitted or marked applied solely on an operation receipt', async () => {
  const {wrapper,store}=await recovery(agent);
  const {DeliveryNotice,useSessionStore}=await import('@agistack/agent-runtime-ui/testing');
  const id='steering-review';
  const input={id,text,placement:'steering',deferred:true,operationId:id};
  useSessionStore.setState({activeSessionId:sid,pendingInputsBySession:{[sid]:[input]}});
  await store.remember({id,text,kind:'steer',turn:4});
  const confirm=vi.spyOn(window,'confirm').mockReturnValue(false);
  const receipt={session_id:sid,operation_id:id,status:'not_found'};
  const fetch=vi.fn().mockResolvedValueOnce(receipt)
    .mockResolvedValueOnce({...receipt,status:'completed'})
    .mockResolvedValueOnce([]).mockResolvedValueOnce({session_id:sid,current_turn:4,event_count:0});
  try {
    render(<DeliveryNotice sid={sid} routes={{fetch}} input={input} restore={()=>{}}/>,{wrapper});
    const check=screen.getByRole('button',{name:'Check receipt'});
    fireEvent.click(check);
    await waitFor(()=>expect(check.disabled).toBe(false));
    expect(confirm).not.toHaveBeenCalled();
    expect(fetch).toHaveBeenCalledTimes(1);
    fireEvent.click(check);
    await waitFor(()=>expect(fetch).toHaveBeenCalledTimes(4));
    expect((await store.load()).operations.some(entry=>entry.id===id)).toBe(true);
    expect(fetch.mock.calls.every(args=>args.length===1)).toBe(true);
  } finally {confirm.mockRestore();}
});

test('a remote supervision pause with no local turn can only be queried', async () => {
  const {wrapper,store}=await recovery(agent);
  const {DeliveryNotice,useAgentDelivery,useSessionStore}=await import('@agistack/agent-runtime-ui/testing');
  const id='remote-review';
  const socket={current:{send:vi.fn(()=>true)}};
  const sdk={routes:{fetch:vi.fn().mockResolvedValueOnce({
    session_id:sid,operation_id:id,status:'awaiting_user',task_id:'remote-task',
    failure:{code:'REMOTE_SUPERVISOR_UNAVAILABLE',actions:[]},
  }).mockResolvedValueOnce({session_id:sid,operation_id:id,status:'not_found'})}};
  useSessionStore.setState({activeSessionId:sid,pendingInputsBySession:{}});
  const hook=renderHook(()=>useAgentDelivery(sdk,{},socket,sid,true),{wrapper});
  await act(async()=>{await store.load();});
  vi.useFakeTimers();
  await act(async()=>{
    await hook.result.current.send(sid,{id,text,kind:'send'});
    await vi.advanceTimersByTimeAsync(10000);
    await store.load();
  });
  const [input]=useSessionStore.getState().pendingInputsBySession[sid];
  expect(input.remoteTask).toBe('remote-task');
  render(<DeliveryNotice sid={sid} input={input} routes={sdk.routes} restore={()=>{}}/>,{wrapper});
  expect(screen.getByText(/original remote session/)).toBeTruthy();
  expect(screen.queryByRole('button',{name:'Copy to draft'})).toBeNull();
  await act(async()=>{
    fireEvent.click(screen.getByRole('button',{name:'Check receipt'}));
    await store.load();
  });
  expect(sdk.routes.fetch.mock.calls.every(args=>args.length===1)).toBe(true);
  expect(socket.current.send).toHaveBeenCalledTimes(1);
  hook.unmount();
});
