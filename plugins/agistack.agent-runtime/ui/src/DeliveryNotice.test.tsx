import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { RecoveryProvider } from './recovery';
import { DeliveryNotice } from './DeliveryNotice';
import { useSessionStore, type PendingUserInput } from './sessionStore';

const input = {id:'mail',createdAtMs:0,placement:'turn' as const,text:'Hello',attachmentIds:[],deferred:true};
afterEach(() => {
  cleanup();
  useSessionStore.getState().reset();
  vi.restoreAllMocks();
});

function mount(fetch: ReturnType<typeof vi.fn>, forget = vi.fn().mockResolvedValue(true),
  queued: PendingUserInput = input) {
  useSessionStore.getState().setActiveSession('s');
  useSessionStore.getState().addPendingInput('s',queued);
  const restore = vi.fn();
  const kind = queued.placement === 'steering' ? 'steer' : 'send';
  const storage = {load: async () => ({draft:'',operations:[{id:'mail',kind,text:'Hello'}]}),
    saveDraft:vi.fn(), remember:vi.fn(), onForget:vi.fn(), forget};
  render(<RecoveryProvider value={()=>storage}>
    <DeliveryNotice sid="s" input={queued} routes={{fetch}} restore={restore} />
  </RecoveryProvider>);
  return {restore,forget};
}

it('keeps deferred delivery quiet and retains the original if verification fails', async () => {
  const fetch = vi.fn().mockRejectedValue(new Error('private'));
  const {restore} = mount(fetch);
  expect(screen.getByRole('status')).toHaveTextContent('Waiting for confirmation');
  expect(document.querySelector('.turn-terminal-notice.error')).toBeNull();
  fireEvent.click(screen.getByText('Copy to draft'));
  expect(restore).toHaveBeenCalledWith('Hello');
  expect(fetch).not.toHaveBeenCalled();
  fireEvent.click(screen.getByText('Check receipt'));
  await screen.findByText(/Request retained/);
  expect(screen.queryByText(/private/)).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(useSessionStore.getState().pendingInputsBySession.s).toHaveLength(1);
});

it('keeps missing steering receipts pending without submitting guidance as a new turn', async () => {
  const fetch = vi.fn().mockResolvedValue({operation_id:'mail',session_id:'s',status:'not_found'});
  const confirm = vi.spyOn(window,'confirm').mockReturnValue(true);
  const { forget } = mount(fetch,undefined,{...input,placement:'steering'});
  fireEvent.click(screen.getByText('Check receipt'));
  await screen.findByText(/Guidance receipt unavailable/);
  expect(confirm).not.toHaveBeenCalled();
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(forget).not.toHaveBeenCalled();
});

it('keeps a paused remote task linked to its original receipt even if a later check misses it', async () => {
  const fetch = vi.fn().mockResolvedValueOnce({operation_id:'mail',session_id:'s',task_id:'remote',
    status:'awaiting_user',failure:{code:'REMOTE_LOOP_PAUSED'}})
    .mockResolvedValueOnce({operation_id:'mail',session_id:'s',status:'not_found'});
  const confirm = vi.spyOn(window,'confirm').mockReturnValue(true);
  const { forget } = mount(fetch);
  fireEvent.click(screen.getByText('Check receipt'));
  await screen.findByText(/original remote session/);
  expect(screen.queryByText('Copy to draft')).toBeNull();
  fireEvent.click(screen.getByText('Check receipt'));
  await screen.findByText(/Remote task receipt unconfirmed/);
  expect(confirm).not.toHaveBeenCalled();
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(forget).not.toHaveBeenCalled();
});

it('requires confirmation before resubmitting a missing message with exactly the original ID', async () => {
  const fetch = vi.fn().mockResolvedValue({operation_id:'mail',session_id:'s',status:'not_found'});
  mount(fetch);
  fireEvent.click(screen.getByText('Check receipt'));
  const firstDialog = await screen.findByRole('dialog');
  fireEvent.click(firstDialog.querySelector('button.btn:not(.primary)') as HTMLButtonElement);
  expect(fetch).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByText('Check receipt'));
  const secondDialog = await screen.findByRole('dialog');
  fireEvent.click(secondDialog.querySelector('button.primary') as HTMLButtonElement);
  await waitFor(()=>expect(fetch).toHaveBeenCalledTimes(3));
  expect(fetch.mock.calls[2][0]).toBe('/sessions/s/messages');
  expect(JSON.parse(fetch.mock.calls[2][1].body)).toMatchObject({operation_id:'mail',message:'Hello'});
});

it('never turns an unknown state into resubmission and stops only after durable removal',async()=>{
  const fetch = vi.fn().mockResolvedValueOnce({operation_id:'mail',session_id:'s',status:'unknown'});
  const forget = vi.fn().mockRejectedValueOnce(new Error()).mockResolvedValueOnce(true);
  mount(fetch,forget);
  fireEvent.click(screen.getByText('Check receipt'));
  await screen.findByText(/Delivery unconfirmed/);
  expect(fetch).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByText('Stop tracking'));
  await screen.findByText(/Could not save/);
  expect(useSessionStore.getState().pendingInputsBySession.s).toHaveLength(1);
  fireEvent.click(screen.getByText('Stop tracking'));
  await waitFor(()=>expect(useSessionStore.getState().pendingInputsBySession.s ?? []).toHaveLength(0));
});
