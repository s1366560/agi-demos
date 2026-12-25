import { act, cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { ChatWorkbench } from '@agistack/agent-runtime-ui';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { localeRuntime } from '@/i18n/localeRuntime';
import { AgentBindings } from '@/integration/packages';
import { render, testSdk } from '@/integration/render';
import type { SessionEventPayloadDto } from '@/generated/SessionEventPayloadDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';

afterEach(() => {
  cleanup();
  useSessionStore.getState().reset();
  localeRuntime.setLocale('en');
});

const info = {turn:3,step:8,trigger:'progress_check'};
function custom(event_type:string, fields:Record<string,unknown>): SessionEventPayloadDto {
  return {type:'plugin_custom',data:{plugin_id:'agistack.agent-runtime',event_type,payload:{...info,...fields}}};
}
const bound = custom('operation.bound.v1',{message:'op-original'});
const review = custom('supervisor.review.v1',{decision:'unavailable',code:'SUPERVISOR_TIMEOUT',exhausted:true,attempt:6});
const skipped:SessionEventPayloadDto[] = ['one','two'].flatMap(call_id => [
  {type:'tool_call',data:{...info,call_id,name:'bash',raw_arguments:'{"command":"true"}'}},
  {type:'tool_result',data:{...info,call_id,is_error:true,content:[],
    error:{name:'ToolCallRecovery',code:'TOOL_BATCH_SKIPPED'}}},
]);
const paused = {
  session_id:'s',operation_id:'original',revision:7,status:'awaiting_user',
  failure:{code:'SUPERVISOR_UNAVAILABLE',actions:['reassess','skip_once','end_task']},
};
function seed(payloads:SessionEventPayloadDto[], reason: SessionSnapshotDto['last_turn_end_reason']='awaiting_human', pending:string[]=[]) {
  const store = useSessionStore.getState();
  store.setActiveSession('s');
  const events:SessionEventPayloadDto[] = [{type:'turn_start',data:{turn:3}}, ...payloads];
  if (reason === 'awaiting_human' || reason === 'error') events.push({type:'turn_end',data:{turn:3,reason}});
  store.hydrateSession('s',events.map((payload,seq)=>({
    seq, timestamp_ms:Date.now(), event_type:payload.type, text:null, payload,
  })),{
    session_id:'s',current_turn:3,active_surface_count:1,event_count:events.length,plugin_projections:{},
    total_usage:{prompt_tokens:0,completion_tokens:0,cache_write_tokens:0,cached_tokens:0},tool_cards:[],
    team_tasks:[],pending_inbox_next_turn:0,pending_inbox_next_step:0,pending_hitl_calls:pending,last_turn_end_reason:reason,
  });
}
function open(fetch = vi.fn().mockResolvedValue(paused)) {
  const sdk = testSdk('agent-runtime');
  const props = { onSend:vi.fn(),onSteer:vi.fn(),onCancel:vi.fn(),onSelectSession:vi.fn(),onOpenModelsSettings:vi.fn(),onFork:vi.fn() };
  render(<AgentBindings><ChatWorkbench sdk={{...sdk,routes:{...sdk.routes,fetch}}} {...props}/></AgentBindings>);
  return {fetch,...props};
}
const skip = /Skip this review and replan/;

it('recovers a bound continuation with no user message and skips only via the verified operation', async () => {
  seed([bound,review,...skipped]);
  const {fetch,onSend,onSteer} = open(vi.fn().mockResolvedValueOnce(paused).mockResolvedValueOnce({
    session_id:'s',operation_id:'child',status:'completed',
  }));
  const button = await screen.findByRole('button',{name:skip});
  expect(screen.queryByTestId('hitl-fallback-banner')).toBeNull();
  expect(screen.getAllByText('Not run')).toHaveLength(2);
  expect(screen.queryByText(/Shell \(Error\)/)).toBeNull();
  fireEvent.change(screen.getByRole('textbox',{name:'Additional guidance'}),{target:{value:'Check the output first'}});
  fireEvent.click(button);
  fireEvent.click(button);
  expect(await screen.findByText('Task completed')).toBeVisible();
  expect(screen.queryByTestId('hitl-takeover-gate')).toBeNull();
  expect(screen.getByRole('textbox')).toBeEnabled();
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(fetch.mock.calls[0][0]).toBe('/operations/original?session_id=s');
  expect(fetch.mock.calls[1][0]).toBe('/operations/original/review?action=supervision');
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({
    session_id:'s',expected_revision:7,request_id:expect.any(String),action:'skip_once',guidance:'Check the output first',
  });
  expect(onSend).not.toHaveBeenCalled();
  expect(onSteer).not.toHaveBeenCalled();
});

it('keeps Stop and Steer during supervision backoff without any stream frames', () => {
  seed([bound,custom('supervisor.attempt.v1',{attempt:2,deadline_ms:Date.now()+100000,
    retry_at_ms:Date.now()+6000,code:'SUPERVISOR_RATE_LIMITED'})],null);
  const {onCancel,fetch} = open();
  expect(screen.getByText(/Progress check/)).toBeVisible();
  expect(screen.getByText(/Retry 1 of 5/)).toBeVisible();
  expect(screen.getByRole('button',{name:'Steer'})).toBeVisible();
  fireEvent.click(screen.getByRole('button',{name:'Stop'}));
  expect(onCancel).toHaveBeenCalledTimes(1);
  expect(fetch).not.toHaveBeenCalled();
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
});

it('offers reassessment alone on older history and does not require a composer draft', async () => {
  localeRuntime.setLocale('zh-CN');
  seed([bound,custom('supervisor.review.v1',{decision:'unavailable'})]);
  const {fetch} = open(vi.fn().mockResolvedValueOnce({...paused,failure:{...paused.failure,actions:['reassess']}})
    .mockResolvedValueOnce({session_id:'s',operation_id:'child',status:'running'}));
  const button = await screen.findByRole('button',{name:'重新评估'});
  expect(screen.getByText(/未记录具体原因/)).toBeVisible();
  expect(screen.queryByRole('button',{name:/跳过/})).toBeNull();
  fireEvent.click(button);
  expect(await screen.findByText('任务已继续')).toBeVisible();
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({
    session_id:'s',request_id:expect.any(String),expected_revision:7,action:'reassess',
  });
});

it('never promotes a valid pause to a skip and requires bounded guidance', async () => {
  seed([bound,custom('supervisor.review.v1',{decision:'paused'})]);
  const {fetch} = open(vi.fn().mockResolvedValueOnce({...paused,
    failure:{code:'LOOP_PAUSED',actions:['guide','skip_once','end_task']},
  }).mockResolvedValueOnce({session_id:'s',operation_id:'child',status:'running'}));
  const button = await screen.findByRole('button',{name:'Send guidance and replan'});
  expect(button).toBeDisabled();
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  const box = screen.getByRole('textbox',{name:'Additional guidance'});
  fireEvent.change(box,{target:{value:'测'.repeat(684)}});
  expect(button).toBeDisabled();
  fireEvent.change(box,{target:{value:'Inspect logs'}});
  expect(button).toBeEnabled();
  fireEvent.click(button);
  expect(await screen.findByText('Continuing task')).toBeVisible();
  expect(JSON.parse(fetch.mock.calls[1][1].body).action).toBe('guide');
});

it('reconciles a lost reply by following a cancelled successor without another write', async () => {
  seed([bound,review]);
  const {fetch,onSend,onSteer} = open(vi.fn().mockResolvedValueOnce(paused).mockRejectedValueOnce(new Error())
    .mockResolvedValueOnce({...paused,successor_id:'child'})
    .mockResolvedValueOnce({session_id:'s',operation_id:'child',status:'cancelled'}));
  fireEvent.click(await screen.findByRole('button',{name:'End task'}));
  const check = await screen.findByRole('button',{name:'Check progress'});
  expect(screen.queryByRole('textbox')).toBeNull();
  fireEvent.click(check);
  await screen.findByText('Task ended');
  expect(fetch.mock.calls.filter(([,init])=>init?.method==='POST')).toHaveLength(1);
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  expect(screen.queryByTestId('hitl-takeover-gate')).toBeNull();
  const input = screen.getByRole('textbox');
  fireEvent.change(input,{target:{value:'Start another task'}});
  fireEvent.keyDown(input,{key:'Enter',code:'Enter'});
  await waitFor(()=>expect(onSend).toHaveBeenCalledWith('Start another task'));
  expect(onSteer).not.toHaveBeenCalled();
});

it.each(['cancelled','completed'])('restores a fresh composer for a verified %s successor only', async status => {
  seed([bound,review]);
  const {onSend,onSteer,fetch} = open(vi.fn().mockResolvedValueOnce({...paused,successor_id:'child'})
    .mockResolvedValueOnce({session_id:'s',operation_id:'child',status})
    .mockResolvedValueOnce(paused));
  expect(await screen.findByText(status === 'cancelled' ? 'Task ended' : 'Task completed')).toBeVisible();
  expect(screen.queryByTestId('hitl-takeover-gate')).toBeNull();
  fireEvent.change(screen.getByRole('textbox'),{target:{value:'Independent follow-up'}});
  fireEvent.click(screen.getByRole('button',{name:'Send'}));
  await waitFor(()=>expect(onSend).toHaveBeenCalledWith('Independent follow-up'));
  expect(onSteer).not.toHaveBeenCalled();
  act(()=>seed([bound,review],'awaiting_human',['fresh-call']));
  expect(screen.getByRole('button',{name:'Reload approval'})).toBeVisible();
  expect(screen.queryByRole('button',{name:'Send'})).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('rejects mismatched receipts and cannot leak actions to a different session', async () => {
  seed([bound,review]);
  open(vi.fn().mockResolvedValue({...paused,session_id:'other'}));
  await screen.findByRole('button',{name:'Check progress'});
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  act(()=>useSessionStore.getState().setActiveSession('other'));
  expect(screen.queryByRole('button',{name:'Check progress'})).toBeNull();
});

it('reloads a real missing approval without implying that an ordinary message approves it', () => {
  seed([bound],null,['pending-1']);
  const {onSelectSession,fetch} = open();
  expect(screen.queryByText(/Type your approval/)).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'Reload approval'}));
  expect(onSelectSession).toHaveBeenCalledWith('s');
  expect(fetch).not.toHaveBeenCalled();
});

it('retains the status control when a resumed operation has no user message', () => {
  seed([bound,{type:'tool_call',data:{...info,call_id:'c',name:'bash',raw_arguments:'{}'}},
    {type:'tool_result',data:{...info,call_id:'c',is_error:true,content:[],
      error:{code:'TOOL_CALL_INTERRUPTED',name:'ToolCallRecovery',effect:'unknown'}}}],'error');
  open();
  expect(screen.getByRole('button',{name:'Inspect tool status'})).toBeVisible();
});

it('requires explicit confirmation of a changed provider and never confirms ending a task', async () => {
  seed([bound,review]);
  const {fetch} = open(vi.fn().mockResolvedValueOnce({...paused,
    supervision_target:{provider:'current-provider',model:'current-model',binding:'verified'},
  }).mockResolvedValueOnce({session_id:'s',operation_id:'child',status:'running'}));
  const confirm = await screen.findByRole('checkbox',{name:/current-provider.*current-model/});
  expect(screen.getByRole('button',{name:'Reassess'})).toBeDisabled();
  expect(screen.getByRole('button',{name:'End task'})).toBeEnabled();
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  fireEvent.click(confirm);
  fireEvent.click(screen.getByRole('button',{name:'Reassess'}));
  expect(await screen.findByText('Continuing task')).toBeVisible();
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toMatchObject({action:'reassess',confirmed_binding:'verified'});
});

it.each(['REMOTE_SUPERVISOR_UNAVAILABLE','REMOTE_LOOP_PAUSED','REMOTE_AWAITING_HUMAN'])(
  'checks %s only against the original remote delegation', async code => {
    seed([bound]);
    const {fetch} = open(vi.fn().mockResolvedValue({...paused,task_id:'delegated',failure:{...paused.failure,code}}));
    await screen.findByText(/original remote session/);
    expect(screen.queryByRole('button',{name:'Reassess'})).toBeNull();
    expect(screen.queryByRole('button',{name:'End task'})).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'Check progress'}));
    expect(await screen.findByText(/original remote session/)).toBeVisible();
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(fetch.mock.calls.every(row=>row.length===1 && row[0]==='/operations/original?session_id=s')).toBe(true);
  },
);

it('uses the actual review turn for keyboard steering before the projection catches up', async () => {
  seed([bound,custom('supervisor.attempt.v1',{attempt:1,deadline_ms:Date.now()+110000})],null);
  const before = useSessionStore.getState().snapshotsBySession.s;
  useSessionStore.setState({snapshotsBySession:{s:{...before,current_turn:2,last_turn_end_reason:'awaiting_human'}}});
  const {onSteer,onCancel,onSend} = open();
  const input = screen.getByPlaceholderText(/steer/i);
  fireEvent.change(input,{target:{value:'Check the actual output'}});
  fireEvent.keyDown(input,{key:'Enter',code:'Enter'});
  await waitFor(()=>expect(onSteer).toHaveBeenCalledWith('Check the actual output',3));
  fireEvent.click(screen.getByRole('button',{name:'Stop'}));
  expect(onCancel).toHaveBeenCalledWith(3);
  expect(onSend).not.toHaveBeenCalled();
});

it('rechecks an interrupted receipt on reconnect and does not authorize work from time alone', async () => {
  seed([bound,custom('supervisor.review.v1',{decision:'unavailable',exhausted:false,attempt:6,deadline_ms:1})]);
  const {fetch} = open(vi.fn().mockRejectedValueOnce(new Error()).mockResolvedValue(paused));
  await screen.findByRole('button',{name:'Check progress'});
  act(()=>useSessionStore.getState().setWsConnected(true));
  expect(await screen.findByRole('button',{name:'Reassess'})).toBeEnabled();
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  expect(fetch.mock.calls.every(row=>row.length===1)).toBe(true);
});

it('never opens a supervision action when a pending approval owns the turn', () => {
  seed([bound,review],'awaiting_human',['call-id']);
  const {fetch} = open();
  expect(screen.getByRole('button',{name:'Reload approval'})).toBeVisible();
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  expect(fetch).not.toHaveBeenCalled();
});

it('offers model settings and a fresh receipt when a route is unavailable', async () => {
  seed([bound,custom('supervisor.review.v1',{decision:'unavailable',code:'SUPERVISOR_ROUTE_UNAVAILABLE'})]);
  const {onOpenModelsSettings,fetch}=open(vi.fn().mockResolvedValueOnce({...paused,
    failure:{...paused.failure,actions:['end_task']},
  }).mockResolvedValueOnce(paused));
  fireEvent.click(await screen.findByRole('button',{name:'Model settings'}));
  expect(onOpenModelsSettings).toHaveBeenCalledOnce();
  expect(screen.queryByRole('button',{name:'Reassess'})).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'Check progress'}));
  await screen.findByRole('button',{name:'Reassess'});
  expect(fetch.mock.calls.every(args=>args.length===1)).toBe(true);
});

it('never treats a review from another plugin or a prior turn as the active pause', async () => {
  seed([bound,custom('supervisor.review.v1',{turn:2,decision:'unavailable',exhausted:true}),
    {type:'plugin_custom',data:{plugin_id:'other',event_type:'supervisor.review.v1',
      payload:{...info,decision:'unavailable',exhausted:true}}}]);
  open();
  await screen.findByRole('button',{name:'Check progress'});
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
});

it('does not display an old decision after an accepted continuation starts', async () => {
  seed([bound,review]);
  open();
  await screen.findByRole('button',{name:skip});
  const next:SessionEventPayloadDto[]=[
    {type:'turn_start',data:{turn:4}},
    custom('operation.bound.v1',{turn:4,message:'op-new'}),
    custom('supervisor.attempt.v1',{turn:4,attempt:2,deadline_ms:Date.now()+60000}),
  ];
  act(()=>next.forEach((payload,i)=>useSessionStore.getState().ingestWireFrame({
    wire:'session_event',session_id:'s',
    event:{payload,event_type:payload.type,timestamp_ms:Date.now(),text:null,seq:i+4},
  })));
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  expect(screen.getByRole('button',{name:'Stop'})).toBeEnabled();
});

it.each([
  ['history', /paused session history/i],
  ['budget', /budget is exhausted/i],
  ['effects', /workspace, execution settings and tool outcomes/i],
  ['binding', /previous model connection/i],
  ['access', /Access to the session, workspace or model could not be verified/i],
  ['approval', /pending approval/i],
] as const)('explains the %s restriction when no continuation is authorized', async (restriction,reason) => {
  seed([bound,review]);
  const actions = restriction==='history' ? [] : ['end_task'];
  open(vi.fn().mockResolvedValue({...paused,supervision_restriction:restriction,
    failure:{...paused.failure,actions}}));
  expect(await screen.findByText(reason)).toBeVisible();
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  expect(screen.queryByRole('button',{name:'Reassess'})).toBeNull();
  expect(screen.queryAllByRole('button',{name:'End task'})).toHaveLength(actions.length);
  expect(screen.getByRole('button',{name:'Check progress'})).toBeEnabled();
});

it('keeps exposing only the server-approved action to older hosts without a restriction', async () => {
  seed([bound,review]);
  open(vi.fn().mockResolvedValue({...paused,failure:{...paused.failure,actions:['end_task']}}));
  await screen.findByRole('button',{name:'End task'});
  expect(screen.getByText(/review timed out/i)).toBeVisible();
  expect(screen.queryByText(/supervision\.restriction/)).toBeNull();
});

it.each(['STALE_OPERATION','OPERATION_CONFLICT'])('reconciles %s without leaking the response or replaying', async code => {
  seed([bound,review]);
  const {fetch}=open(vi.fn().mockResolvedValueOnce(paused).mockRejectedValueOnce({
    failure:{operation_id:'original',code},bodyText:'sensitive raw response',
  }).mockResolvedValueOnce({...paused,successor_id:'child'})
    .mockResolvedValueOnce({operation_id:'child',session_id:'s',status:'completed'}));
  fireEvent.click(await screen.findByRole('button',{name:skip}));
  expect(await screen.findByText(/task has changed/i)).toBeVisible();
  expect(screen.queryByText(/sensitive raw response/)).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'Check progress'}));
  await screen.findByText('Task completed');
  expect(fetch.mock.calls.filter(([,init])=>init?.method==='POST')).toHaveLength(1);
});

it.each(['guide','reassess','skip_once'])('continues only the unstarted reservation for %s', async action => {
  seed([bound,action==='guide' ? custom('supervisor.review.v1',{decision:'paused'}) : review]);
  const {fetch} = open(vi.fn().mockResolvedValueOnce({...paused,
    successor_id:'reserved',reserved_supervision_action:action,
    failure:{code:action==='guide' ? 'LOOP_PAUSED' : 'SUPERVISOR_UNAVAILABLE',actions:[action,'reconcile']},
  }).mockResolvedValueOnce({session_id:'s',operation_id:'reserved',request_id:'original-request',status:'completed'}));
  const button=await screen.findByRole('button',{name:'Continue confirmed action'});
  expect(screen.getByText(/reserved but has not started/i)).toBeVisible();
  expect(screen.queryByRole('textbox',{name:'Additional guidance'})).toBeNull();
  expect(screen.queryByRole('checkbox')).toBeNull();
  expect(screen.queryByRole('button',{name:'End task'})).toBeNull();
  expect(screen.queryByRole('button',{name:skip})).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(1);
  fireEvent.click(button);
  fireEvent.click(button);
  await screen.findByText('Task completed');
  expect(fetch.mock.calls.map(([path])=>path)).toEqual([
    '/operations/original?session_id=s','/operations/original/review?action=supervision_retry',
  ]);
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({
    session_id:'s',expected_revision:7,request_id:expect.any(String),action,
  });
});

it('rejects a receipt for the wrong reservation even if it belongs to the same session', async () => {
  localeRuntime.setLocale('zh-CN');
  seed([bound,review]);
  const {fetch}=open(vi.fn().mockResolvedValueOnce({...paused,successor_id:'reserved',
    reserved_supervision_action:'reassess',failure:{...paused.failure,actions:['reassess']}})
    .mockResolvedValueOnce({session_id:'s',operation_id:'unrelated',status:'completed'}));
  fireEvent.click(await screen.findByRole('button',{name:'继续已确认的操作'}));
  await screen.findByRole('button',{name:'核对进度'});
  expect(screen.queryByText('任务已完成')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('does not turn a non-actionable child into a retry from a stale reservation label', async () => {
  seed([bound,review]);
  const {fetch} = open(vi.fn().mockResolvedValueOnce({...paused,successor_id:'reserved',
    reserved_supervision_action:'reassess',failure:{...paused.failure,actions:['reconcile']}})
    .mockResolvedValueOnce({session_id:'s',operation_id:'reserved',status:'unknown'}));
  await screen.findByRole('button',{name:'Check progress'});
  expect(screen.queryByRole('button',{name:'Continue confirmed action'})).toBeNull();
  expect(fetch.mock.calls.every(args=>args.length===1)).toBe(true);
});
