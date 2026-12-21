import { expect, it } from 'vitest';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionEventPayloadDto } from '@agistack/plugin-contracts/generated/SessionEventPayloadDto';
import { IncrementalTimelineAssembler } from './incrementalTimeline';
import { assembleTimeline } from './timelineAssembler';

function event(seq: number, payload: SessionEventPayloadDto): SessionEventDto {
  return {seq, timestamp_ms: seq, event_type: payload.type, text: null, payload};
}
const start = event(1, {type:'turn_start', data: {turn:1}});
const user = event(2, {type:'user_message',data:{message_id:'op-legacy',source:{kind:'user'},content:[]}});
const call = event(3, {type:'tool_call',data:{name:'write',turn:1,step:2,call_id:'c',raw_arguments:'{}'}});
const result = event(4, {type:'tool_result',data:{turn:1,step:2,call_id:'c',is_error:true,
  error:{name:'write',code:'EXECUTION_FAILED',effect:'unknown'},content:[]}});
const end = event(5, {type:'turn_end',data:{reason:'completed',turn:1}});
function binding(message: string, plugin_id = 'agistack.agent-runtime') {
  return event(0, {type:'plugin_custom',data:{plugin_id,event_type:'operation.bound.v1',payload:{message,turn:1}}});
}

it.each([
  {events:[binding('op-child'),start,user,call,result,end], operation:'child'},
  {events:[binding('op-other','other'),start,user,call,result,end], operation:'legacy'},
  {events:[start,call,result,end], operation:undefined},
  {events:[binding('op-child'),start,result,end], operation:'child'},
  {events:[binding('op-1'),binding('op-2'),start,user,call,result,end], operation:undefined},
])('keeps exact operation ownership and result identity even with partial history', ({events, operation}) => {
  const [turn] = assembleTimeline(events);
  expect(turn.uncertainTool).toBe(true);
  expect(turn.status).toBe('stopped');
  expect(turn.reviewOperationIds).toEqual(operation ? [operation] : undefined);
  const tool = turn.items.find(t => t.kind === 'process_group')?.tools[0];
  expect(tool).toMatchObject({resultSeq:4,step:2,callId:'c',unknownOutcome:true});
  expect(tool?.reviewOperationId).toBe(operation);
  expect(new IncrementalTimelineAssembler().assemble('s',events)).toEqual([turn]);
});

it.each(['TOOL_TIMEOUT', 'TOOL_CANCELLED', 'EXECUTION_FAILED', 'TOOL_OUTCOME_UNKNOWN'])(
  'protects legacy %s without creating a new task for a prevented retry', code => {
    const legacy = event(4, {type:'tool_result',data:{turn:1,step:2,call_id:'c',is_error:true,
      error:{name:'write',code},content:[]}});
    const [turn] = assembleTimeline([start,user,call,legacy,end]);
    expect(turn.uncertainTool).toBe(true);
    expect(turn.reviewOperationIds).toEqual(code === 'TOOL_OUTCOME_UNKNOWN' ? undefined : ['legacy']);
  });

it('never substitutes a later human message for a missing legacy binding', () => {
  const steer = event(2, {type:'user_message',data:{message_id:'op-steer',source:{kind:'user'},content:[]}});
  expect(assembleTimeline([start,user,steer,call,result,end])[0].reviewOperationIds).toEqual(['legacy']);
  expect(assembleTimeline([steer,call,result,end])[0].reviewOperationIds).toBeUndefined();
});
