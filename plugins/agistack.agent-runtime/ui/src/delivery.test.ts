import '@testing-library/jest-dom/vitest';
import { beforeEach, expect, it } from 'vitest';
import { useSessionStore } from './sessionStore';
import type { ServerWireFrame } from '@agistack/plugin-contracts/generated/ServerWireFrame';

const state = useSessionStore.getState;
beforeEach(() => {
  state().reset();
  state().setActiveSession('current');
  for (const id of ['a','b']) state().addPendingInput('current', {
    id, operationId: id, text:'same', attachmentIds:[], placement:'turn',createdAtMs:1,
  });
});
it('correlates duplicate text by operation, including reverse-order receipts', () => {
  state().ingestWireFrame({wire:'session_event',session_id:'current',event:{
    seq:1,timestamp_ms:1,event_type:'user_message',text:'same',payload:{
      type:'user_message',data:{message_id:'op-b',source:{kind:'user'},content:[{kind:'text',text:'same'}]},
    },
  }});
  expect(state().pendingInputsBySession.current.map(i=>i.id)).toEqual(['a']);
});
it('ignores late and unscoped failures for delivery and approvals', () => {
  state().markApprovalResolving('current','call','test','approve_once');
  state().ingestWireFrame({wire:'error',message:'failure',session_id:'another',operation_id:'a'} as ServerWireFrame);
  expect(state().lastError).toBeNull();
  state().ingestWireFrame({wire:'error',message:'failure'});
  expect(state().pendingInputsBySession.current).toHaveLength(2);
  expect(state().resolvingApprovalsBySession.current.call).toBeDefined();
});
