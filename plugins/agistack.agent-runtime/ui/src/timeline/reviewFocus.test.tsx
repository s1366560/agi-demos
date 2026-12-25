import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import { ToolReview } from '../ToolReview';
import { TimelineTurnView } from './TimelineTurnView';
import { assembleTimeline } from './timelineAssembler';

function event(seq:number,payload:SessionEventDto['payload']): SessionEventDto {
  return {seq,event_type:payload.type,timestamp_ms:seq,text:null,payload};
}

const results = [1,2].map(step => ({turn:1,step,seq:step*2+2,call_id:'reused',tracking_stopped:false,evidence_chars:0}));
const receipt = {operation_id:'child',session_id:'s',revision:4,status:'unknown' as const};
const [turn] = assembleTimeline([
  event(0,{type:'plugin_custom',data:{plugin_id:'agistack.agent-runtime',event_type:'operation.bound.v1',
    payload:{turn:1,message:'op-child'}}}),
  event(1,{type:'turn_start', data:{turn:1}}),
  event(2,{type:'user_message',data:{message_id:'op-parent',source:{kind:'user'},content:[]}}),
  ...results.flatMap(({step,seq,turn,call_id})=>[
    event(seq-1, {type:'tool_call', data:{turn,step,call_id,name:'bash',raw_arguments:'{}'}}),
    event(seq, {type:'tool_result',data:{turn,step,call_id,content:[],is_error:true,
      error:{code:'TOOL_CALL_INTERRUPTED',name:'bash',effect:'unknown'}}}),
  ]),
  event(7,{type:'turn_end',data:{turn:1,reason:'error'}}),
]);
afterEach(cleanup);

it('opens a notification directly on the corresponding execution and switches focus between steps', () => {
  const fetch = vi.fn();
  render(<TimelineTurnView turn={turn} isLatestTurn={false}
    reviewTarget={{operationId:'child',callId:'reused',step:2,seq:6,token:'jump'}}
    toolReview={<ToolReview sessionId="s" operationId="child" routes={{fetch}}
      receipt={{...receipt,tool_reviews:results}} />} />);
  expect(screen.queryByRole('combobox')).toBeNull();
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(screen.getAllByText('Stop tracking')).toHaveLength(2);
  const headers = screen.getAllByTestId('timeline-tool-reused').map(row=>row.querySelector('[role=button]'));
  expect(headers[1]).toHaveFocus();
  fireEvent.click(screen.getAllByText('View execution')[0]);
  expect(headers[0]).toHaveFocus();
  expect(fetch).not.toHaveBeenCalled();
});

it('prevents a legacy or mismatched receipt from picking one of two indistinguishable calls', async () => {
  const mock = {...receipt,tool_review:{call_id:'reused',tracking_stopped:false,evidence_chars:0}};
  const fetch = vi.fn().mockResolvedValue(mock);
  render(<TimelineTurnView turn={turn} isLatestTurn
    toolReview={<ToolReview sessionId="s" operationId="child" routes={{fetch}} />} />);
  fireEvent.click(screen.getByText('Inspect tool status'));
  await screen.findByRole('alert');
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(fetch.mock.calls).toEqual([['/operations/child?session_id=s']]);
});

it('keeps resolved items available without a new reminder or any execution action', () => {
  const fetch = vi.fn();
  render(<TimelineTurnView turn={turn} isLatestTurn reviewPending={false}
    progress={<button>Resume</button>} onRetry={vi.fn()}
    toolReview={<ToolReview sessionId="s" operationId="child" routes={{fetch}}
      receipt={{...receipt,tool_reviews:results.map(item=>({...item,tracking_stopped:true}))}} />} />);
  expect(screen.queryByText(/Tool outcome unconfirmed/)).toBeNull();
  expect(screen.queryByRole('button',{name:/Resume|Retry|Regenerate/})).toBeNull();
  fireEvent.click(screen.getByText('Tracking stopped'));
  expect(screen.getAllByText('View execution')).toHaveLength(2);
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(fetch).not.toHaveBeenCalled();
});

it('distinguishes proven non-execution from both historical unconfirmed and dispatched unknown outcomes', () => {
  const mkTurn = (error: { code: string; name: string; effect?: 'none' | 'unknown' }) =>
    assembleTimeline([
      event(1, { type: 'turn_start', data: { turn: 1 } }),
      event(2, { type: 'user_message', data: { message_id: 'op-1', source: { kind: 'user' }, content: [] } }),
      event(3, { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c1', name: 'web_fetch', raw_arguments: '{}' } }),
      event(4, { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c1', content: [], is_error: true, error } }),
      event(5, { type: 'turn_end', data: { turn: 1, reason: 'error' } }),
    ])[0];

  const provenNone = mkTurn({ code: 'EXECUTION_FAILED', name: 'ToolError', effect: 'none' });
  const { rerender } = render(
    <TimelineTurnView turn={provenNone} isLatestTurn progress={<button>Resume</button>} onRetry={vi.fn()} />,
  );
  expect(screen.queryByText(/Tool outcome unconfirmed/)).toBeNull();
  expect(screen.getByRole('button', { name: 'Resume' })).toBeInTheDocument();

  const legacyUnconfirmed = mkTurn({ code: 'EXECUTION_FAILED', name: 'ToolError' });
  rerender(<TimelineTurnView turn={legacyUnconfirmed} isLatestTurn progress={<button>Resume</button>} onRetry={vi.fn()} />);
  expect(screen.getByText(/Tool outcome unconfirmed/)).toBeInTheDocument();
  expect(screen.getByText(/paused safely without retrying/)).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: /Resume|Retry|Regenerate/ })).toBeNull();

  const dispatchedUnknown = mkTurn({ code: 'EXECUTION_FAILED', name: 'ToolError', effect: 'unknown' });
  rerender(<TimelineTurnView turn={dispatchedUnknown} isLatestTurn progress={<button>Resume</button>} onRetry={vi.fn()} />);
  expect(screen.getByText(/Tool outcome unconfirmed/)).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: /Resume|Retry|Regenerate/ })).toBeNull();
});
