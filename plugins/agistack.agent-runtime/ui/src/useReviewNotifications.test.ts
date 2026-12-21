import { afterEach, expect, it, vi } from 'vitest';
import { useSessionStore } from './sessionStore';
import { findToolRecord } from './useReviewNotifications';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';

const data = {turn:1, step:1, call_id:'repeat'};
const item = {...data, session_id:'a', session_created_at_ms:1, operation_id:'orig', revision:1, seq:4};
function ev(seq:number, payload:SessionEventDto['payload']):SessionEventDto {
  return {seq, timestamp_ms:seq, event_type:payload.type,text:null,payload};
}
const history = [
  ev(1,{type:'turn_start',data:{turn:1}}),
  ev(2,{type:'user_message',data:{source:{kind:'user'},message_id:'op-orig',content:[{kind:'text',text:'go'}]}}),
  ev(3,{type:'tool_call',data:{...data,name:'write',raw_arguments:'{}'}}),
  ev(4,{type:'tool_result',data:{...data,is_error:true,content:[],
    error:{name:'write',code:'TOOL_CALL_INTERRUPTED',effect:'unknown'}}}),
  ev(5,{type:'turn_end',data:{turn:1,reason:'error'}}),
];
afterEach(()=>useSessionStore.getState().reset());
it('paginates through more than 200 events to locate the exact call and never switches back to A', async () => {
  const latest = Array.from({length:200},(_,i)=>ev(i+206,{type:'system_message',data:{}} as SessionEventDto['payload']));
  useSessionStore.setState({activeSessionId:'a',eventsBySession:{a:latest},hasMoreEventsBySession:{a:true}});
  const older = vi.fn(async () => {
    useSessionStore.setState({eventsBySession:{a:[...history,...latest]},hasMoreEventsBySession:{a:false}});
  });
  expect(await findToolRecord(item,older,()=>true)).toBe(1);
  expect(older).toHaveBeenCalledWith('a');
  expect(await findToolRecord({...item,operation_id:'wrong'},older,()=>true)).toBeUndefined();
  useSessionStore.setState({eventsBySession:{a:latest},hasMoreEventsBySession:{a:true}});
  const switchToC = async () => {
    await older();
    useSessionStore.getState().setActiveSession('c');
  };
  expect(await findToolRecord(item,switchToC,()=>true)).toBeUndefined();
  expect(useSessionStore.getState().activeSessionId).toBe('c');
});
it('stops if the cursor cannot advance or a newer selection supersedes the jump',async()=>{
  useSessionStore.setState({activeSessionId:'a',eventsBySession:{a:history.slice(3)},hasMoreEventsBySession:{a:true}});
  const older = vi.fn(async () => {});
  expect(await findToolRecord(item,older,()=>true)).toBeUndefined();
  expect(await findToolRecord(item,older,()=>false)).toBeUndefined();
  expect(older).toHaveBeenCalledTimes(1);
});
