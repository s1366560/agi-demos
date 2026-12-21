import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { LocalOperation, PluginNotice, RecoveryStore } from '@agistack/plugin-ui-sdk';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import BotWorkspace from './BotWorkspace';
import { botNotices } from './botNotices';
import { draftBot } from './client';
import { task } from './fixtures';
import { RecoveryProvider } from './recovery';

const snapshot: BotSnapshot = {
  revision:1, bots:[{...draftBot(),id:'host',name:'Host'},{...draftBot(),id:'peer',name:'Peer'}],
  tasks:[], messages:[], rooms:[],
};
const unknown = task({task_id:'other-task',state:'unknown',conversation_id:'bot:peer',bot_id:'peer',objective:'Inspect changes'});

function setup(data = snapshot, operations:Record<string,LocalOperation[]> = {}) {
  const publishNotice = vi.fn<(notice:PluginNotice)=>void>();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  const lookup = vi.fn(async (id:string): Promise<unknown> => ({operation_id:id,status:'unknown'}));
  const fetch = vi.fn(async (path:string, init?:RequestInit) => {
    if (init?.method === 'POST') throw new Error('private response');
    if (path.startsWith('/operations/')) return lookup(path.slice('/operations/'.length));
    if (path === '/snapshot' || path.startsWith('/events')) return data;
    return [];
  });
  const {sdk} = createTestUiSdk('agistack.bot',{fetch,ui:{publishNotice,withdrawNotice,navigate}});
  const recovery = (scope:string):RecoveryStore => ({
    load:async () => ({draft:'',operations:operations[scope] ?? []}),
    remember:async op => {
      operations[scope] = [...(operations[scope] ?? []),op];
      return true;
    },
    forget:async id => {
      operations[scope] = (operations[scope] ?? []).filter(op => op.id !== id);
      return true;
    },
    saveDraft:async () => {},
    onForget:() => () => {},
  });
  function mount() {
    return render(<RecoveryProvider value={recovery}>
      <BotWorkspace sdk={sdk} host={{notificationButton:<button>Notifications</button>}}/>
    </RecoveryProvider>);
  }
  return {sdk,mount,fetch,lookup,publishNotice,withdrawNotice,navigate};
}

describe('Bot notifications across workspace lifetimes', () => {
  it('returns to the specific conversation and opens the correct task without submitting its decision', async () => {
    const data = {...snapshot,tasks:[unknown]};
    const {sdk,publishNotice,fetch,mount} = setup(data);
    botNotices(sdk).snapshot(data);
    publishNotice.mock.calls[0][0].action!.run();
    const view = mount();
    const panel = within(await screen.findByRole('complementary'));
    expect(panel.getByRole('button',{name:'Confirm outcome'})).toBeDisabled();
    expect(panel.getByText('Inspect changes')).toBeVisible();
    expect(screen.getByRole('button',{name:'Peer'})).toHaveAttribute('aria-current','true');
    expect(screen.getByRole('button',{name:'Notifications'})).toBeVisible();
    expect(fetch.mock.calls.filter(([,init]) => init?.method === 'POST')).toHaveLength(0);
    view.unmount();
    expect(publishNotice.mock.lastCall![0].inline).toBe(false);
  });

  it('keeps delivery pending across conversations and accepts only an in-scope acknowledgement', async () => {
    const {mount,publishNotice,withdrawNotice,lookup,fetch} = setup(snapshot,{
      'bot:host':[{kind:'message',id:'private-id',text:'private draft'}],
    });
    mount();
    await screen.findByRole('button',{name:'Check delivery'});
    expect(publishNotice.mock.lastCall![0].inline).toBe(true);
    fireEvent.click(screen.getByRole('button',{name:'Peer'}));
    const notice = publishNotice.mock.lastCall![0];
    expect(notice.inline).toBe(false);
    expect(JSON.stringify(notice)).not.toContain('private');
    lookup.mockImplementation(async id => ({operation_id:id,message_id:id,status:'accepted',session_id:'bot:peer'}));
    await act(async () => { await notice.action!.run(); });
    const check = await screen.findByRole('button',{name:'Check delivery'});
    expect(withdrawNotice).not.toHaveBeenCalled();
    lookup.mockImplementation(async id => ({operation_id:id,message_id:id,status:'accepted',session_id:'bot:host'}));
    fireEvent.click(check);
    await waitFor(() => expect(withdrawNotice).toHaveBeenCalledWith(notice.id,'resolved'));
    expect(fetch.mock.calls.every(([,init]) => init?.method !== 'POST')).toBe(true);
  });

  it('never acknowledges a reserved control ID without its task or automatically resends a decision', async () => {
    const {mount,fetch,publishNotice,withdrawNotice,lookup} = setup(snapshot,{
      controls:[{kind:'control',id:'private-control'}],
    });
    const view = mount();
    await screen.findByRole('button',{name:'Check receipts'});
    const notice = publishNotice.mock.lastCall![0];
    expect(notice.inline).toBe(true);
    expect(JSON.stringify(notice)).not.toContain('private');
    view.unmount();
    expect(publishNotice.mock.lastCall![0].inline).toBe(false);
    lookup.mockImplementation(async id => ({operation_id:id,task_id:'checked',status:'completed'}));
    mount();
    await waitFor(() => expect(withdrawNotice).toHaveBeenCalledWith(notice.id,'resolved'));
    expect(lookup).toHaveBeenCalledTimes(2);
    expect(fetch.mock.calls.every(([,init]) => init?.method !== 'POST')).toBe(true);
  });

  it('does not mark another conversation read when the original notification target has disappeared', async () => {
    const {mount,publishNotice,sdk} = setup({...snapshot,bots:[snapshot.bots[0]]});
    botNotices(sdk).snapshot({...snapshot,tasks:[unknown]});
    publishNotice.mock.calls[0][0].action!.run();
    mount();
    await screen.findByText('This conversation is no longer available.');
    expect(screen.queryByRole('log')).toBeNull();
  });
});

it('shows the notification button in the shared task center and keeps hidden conversations pending', async () => {
  const failed = task({ state: 'failed', result: 'private-diagnostic', objective: 'Draft notes' });
  const data = { ...snapshot, tasks: [failed] };
  const { sdk, mount, publishNotice, withdrawNotice, fetch } = setup(data);
  botNotices(sdk).snapshot({ ...snapshot, revision: 0 });
  mount();
  await screen.findByRole('button', { name: 'Host' });
  await waitFor(() => expect(publishNotice.mock.lastCall?.[0].inline).toBe(true));
  fireEvent.click(screen.getByRole('button', { name: 'Task center' }));
  const panel = within(screen.getByRole('region', { name: 'Task center' }));
  expect(panel.getByRole('button', { name: 'Notifications' })).toBeVisible();
  expect(panel.getByText(/Task incomplete/)).toBeVisible();
  expect(document.body.textContent).not.toContain('private-diagnostic');
  const notice = publishNotice.mock.lastCall![0];
  expect(notice.inline).toBe(false);
  expect(withdrawNotice).not.toHaveBeenCalled();
  fireEvent.click(panel.getByText('Draft notes'));
  expect(withdrawNotice).toHaveBeenCalledWith(notice.id, 'resolved');
  expect(fetch.mock.calls.some(([, init]) => init?.method === 'POST')).toBe(false);
});
