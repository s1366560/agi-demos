import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { PlanDocumentDto } from '@agistack/plan-todo-contracts/generated/PlanDocumentDto';
import { PlanProvider } from './provider';
import { PlanReviewCard, ModeToggle } from './composer';

afterEach(cleanup);
const plan: PlanDocumentDto = {session_id:'A',version:7,title:'Original plan',status:'approved',
  content_markdown:'Review me',updated_at_ms:1};
const receipt = {operation_id:'once',approve:true,retryable:true,feedback:'original feedback'};
function mount(current: PlanDocumentDto) {
  const writes: unknown[] = [];
  const fetch = vi.fn(async (path:string, init?:RequestInit) => {
    if (path.endsWith('/mode')) return {mode:'plan'};
    if (path.endsWith('/todos')) return [];
    if (init?.method === 'POST') {
      writes.push(JSON.parse(String(init.body)));
      if (!current.receipt) throw new Error('offline');
      return {plan:{ ...current,receipt:{ ...current.receipt,status:'dispatched'}},
        receipt:{...current.receipt,status:'dispatched'}};
    }
    return current;
  });
  const host = createTestUiSdk('agistack.plan-todo',{fetch,scope:{sessionId:'A'}});
  render(<PlanProvider sdk={host.sdk}><PlanReviewCard /></PlanProvider>);
  const refresh = async () => act(async () => host.emit('plan.updated',{session_id:'A'}));
  return {writes,refresh};
}

it('shows checklist progress without counting examples in code blocks or requiring feedback', async () => {
  const content_markdown = '- [X] Ready\n  * [ ] Check\n1. [ ] Ship\n~~~md\r\n- [x] Example\r\n~~~';
  const {refresh} = mount({...plan, status:'pending_approval', content_markdown});
  await refresh();
  expect(screen.getByRole('status').textContent).toContain('1/3');
  expect((screen.getByTestId('plan-approve') as HTMLButtonElement).disabled).toBe(false);
});

it('retries a committed operation once with its original decision and feedback', async () => {
  const {writes,refresh} = mount({...plan,receipt:{...receipt,status:'pending'}});
  await refresh();
  await waitFor(() => expect(writes).toEqual([{approve:true,version:7,feedback:receipt.feedback}]));
  expect(screen.getByTestId('plan-dispatch').dataset.status).toBe('dispatched');
  await refresh();
  expect(writes).toHaveLength(1);
});

it.each(['unknown','failed','dispatched','pending'] as const)('does not auto-send %s without a retryable pending receipt', async status => {
  const {writes,refresh} = mount({...plan,receipt:{...receipt,status,retryable:false}});
  await refresh();
  expect(screen.getByTestId('plan-dispatch').dataset.status).toBe(status);
  expect(writes).toHaveLength(0);
  if (status === 'unknown') {
    await act(async () => fireEvent.click(screen.getByTestId('plan-verify')));
    expect(writes).toHaveLength(0);
  }
});

it('checks an unknown delivery only after an authorized explicit click, preserving the exact original operation', async () => {
  const {writes,refresh}=mount({...plan,receipt:{...receipt,approve:false,status:'unknown'}});
  await refresh();
  await refresh();
  expect(writes).toHaveLength(0);
  await act(async()=>fireEvent.click(screen.getByTestId('plan-verify')));
  expect(writes).toEqual([{approve:false,version:7,feedback:receipt.feedback}]);
});

it('preserves feedback and offers a deliberate retry if the decision was not committed', async () => {
  const {writes,refresh} = mount({...plan,status:'pending_approval'});
  await refresh();
  const input = screen.getByLabelText('Plan feedback') as HTMLInputElement;
  fireEvent.change(input,{target:{value:'keep this feedback'}});
  await act(async () => fireEvent.click(screen.getByTestId('plan-approve')));
  expect(writes).toHaveLength(1);
  expect(input.value).toBe('keep this feedback');
  expect(screen.getByRole('alert')).toBeTruthy();
});

it('verifies a lost approval response before reporting a failure and never posts an already dispatched action', async () => {
  let committed=false;
  let attempts=0;
  const host=createTestUiSdk('agistack.plan-todo',{scope:{sessionId:'A'},fetch:async(path,init)=>{
    if (path.endsWith('/mode')) return {mode:committed?'execute':'plan'};
    if (init?.method==='POST') {
      committed=true;
      attempts++;
      throw Error('connection interrupted after commit');
    }
    return committed ? {...plan,receipt:{...receipt,status:'dispatched',retryable:false}}
      : {...plan,status:'pending_approval'};
  }});
  render(<PlanProvider sdk={host.sdk}><PlanReviewCard/></PlanProvider>);
  await act(async()=>host.emit('plan.updated',{session_id:'A'}));
  await act(async()=>fireEvent.click(screen.getByTestId('plan-approve')));
  expect(screen.getByTestId('plan-dispatch').dataset.status).toBe('dispatched');
  expect(screen.queryByRole('alert')).toBeNull();
  expect(attempts).toBe(1);
});

it('does not submit feedback for an earlier plan with the next revision', async () => {
  let version=7;
  const host=createTestUiSdk('agistack.plan-todo',{scope:{sessionId:'A'},fetch:async path=>
    path.endsWith('/mode') ? {mode:'plan'} : {...plan,version,status:'pending_approval'}});
  render(<PlanProvider sdk={host.sdk}><PlanReviewCard/></PlanProvider>);
  await act(async()=>host.emit('plan.updated',{session_id:'A'}));
  fireEvent.change(screen.getByLabelText('Plan feedback'),{target:{value:'only for seven'}});
  version++;
  await act(async()=>host.emit('plan.updated',{session_id:'A'}));
  expect((screen.getByLabelText('Plan feedback') as HTMLInputElement).value).toBe('');
});

it.each([403,404,409])('removes old content when a session read returns HTTP %i', async status=>{
  let denied=false;
  const host=createTestUiSdk('agistack.plan-todo',{scope:{sessionId:'A'},fetch:async path=>{
    if (path.endsWith('/mode')) return {mode:'plan'};
    if (denied) throw Object.assign(new Error('unavailable'),{status});
    return {...plan,status:'pending_approval'};
  }});
  render(<PlanProvider sdk={host.sdk}><PlanReviewCard/></PlanProvider>);
  await act(async()=>host.emit('plan.updated',{session_id:'A'}));
  expect(screen.getByTestId('plan-review-card')).toBeTruthy();
  denied=true;
  await act(async()=>host.emit('plan.updated',{session_id:'A'}));
  expect(screen.queryByTestId('plan-review-card')).toBeNull();
});

it('keeps plan mode when the agent has already submitted a newer revision', async()=>{
  const host=createTestUiSdk('agistack.plan-todo',{scope:{sessionId:'A'},fetch:async(path,init)=>{
    if (path.endsWith('/mode')) return {mode:'plan'};
    if (init?.method==='POST') return {plan:{...plan,status:'pending_approval',version:8},receipt:{...receipt,status:'dispatched'}};
    return {...plan,status:'pending_approval'};
  }});
  render(<PlanProvider sdk={host.sdk}><PlanReviewCard/><ModeToggle/></PlanProvider>);
  await act(async()=>host.emit('plan.updated',{session_id:'A'}));
  await act(async()=>fireEvent.click(screen.getByTestId('plan-approve')));
  expect(screen.getByRole('button',{name:'composer.mode.plan'}).getAttribute('aria-pressed')).toBe('true');
});
