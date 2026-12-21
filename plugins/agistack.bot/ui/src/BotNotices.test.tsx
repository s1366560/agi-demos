import '@testing-library/jest-dom/vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { PluginNotice } from '@agistack/plugin-ui-sdk';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import { BotHeaderAction } from './BotHeaderAction';
import { botNotices } from './botNotices';
import { draftBot } from './client';
import { task } from './fixtures';
import { FailureNotice } from './FailureNotice';
import { RecoveryActions } from './RecoveryActions';

function setup(fetch?: (path: string, init?: RequestInit) => Promise<unknown>) {
  const publishNotice = vi.fn<(notice: PluginNotice) => void>();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  const { sdk } = createTestUiSdk('agistack.bot', {fetch, ui: {publishNotice,withdrawNotice,navigate}});
  return {sdk, publishNotice, withdrawNotice, navigate};
}
const bot = {...draftBot(), id:'host', name:'private-bot'};
const unknown = task({state:'unknown', task_id:'private-id', objective:'private-path'});
const data: BotSnapshot = {revision:1, bots:[bot], rooms:[], messages:[], tasks:[unknown]};

describe('Bot notice lifecycle', () => {
  afterEach(() => { vi.useRealTimers(); });
  it('preserves unread and approval counts through transient failures, then clears one badge', async () => {
    vi.useFakeTimers();
    let offline = false;
    const {sdk, publishNotice, withdrawNotice} = setup(async path => {
      if (offline) throw new Error('private-path');
      return path === '/status' ? {revision:1, unread:1,pending_approvals:3} : {...data,tasks:[]};
    });
    const view = render(<BotHeaderAction sdk={sdk} open={vi.fn()} />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    offline = true;
    await act(() => vi.advanceTimersByTimeAsync(10000));
    expect(screen.getByRole('button')).toHaveAccessibleName(/1 unread.*3 pending approvals/);
    expect(publishNotice).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(publishNotice.mock.calls)).not.toContain('private');
    offline = false;
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(withdrawNotice).toHaveBeenCalledWith(publishNotice.mock.calls[0][0].id,'resolved');
    view.unmount();
  });

  it('reads only lightweight counters before the host grants the signed page lease', async () => {
    const fetch = vi.fn(async (path:string) => path === '/status' ? {revision:1,unread:1,pending_approvals:1} : data);
    const {sdk,publishNotice} = setup(fetch);
    const view = render(<BotHeaderAction sdk={sdk} open={vi.fn()} />);
    await screen.findByRole('button',{name:/1 unread/});
    expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/status']);
    expect(publishNotice).not.toHaveBeenCalled();
    view.unmount();
  });

  it('restores only actionable unknowns, follows the exact task, and retires stale actions', async () => {
    const fetch = vi.fn(async (path:string) => path === '/status' ? {revision:1,unread:1,pending_approvals:1} :
      {...data,tasks:[unknown,task({state:'waiting_approval'}),task({task_id:'old',state:'failed'})]});
    const {sdk, publishNotice, navigate, withdrawNotice} = setup(fetch);
    Object.assign(sdk,{execution:{id:'lease',generation:'first'}});
    const view = render(<BotHeaderAction sdk={sdk} open={vi.fn()} />);
    await waitFor(() => expect(publishNotice).toHaveBeenCalledTimes(1));
    const notice = publishNotice.mock.calls[0][0];
    expect(JSON.stringify(notice)).not.toContain('private');
    notice.action!.run();
    expect(navigate).toHaveBeenCalledWith('agistack.bot:workspace');
    const receive = vi.fn();
    const notices = botNotices(sdk);
    const close = notices.mount(receive);
    expect(receive).toHaveBeenCalledWith(expect.objectContaining({conversation:'bot:host',taskId:'private-id'}));
    notices.visible('bot:host');
    notices.snapshot(data);
    expect(publishNotice.mock.lastCall![0]).toMatchObject({id:notice.id,inline:true});
    close();
    expect(publishNotice.mock.lastCall![0]).toMatchObject({id:notice.id,inline:false});
    notices.snapshot({...data, revision:2, tasks:[{...unknown, tracking_stopped:true}]});
    expect(withdrawNotice).toHaveBeenCalledWith(notice.id,'resolved');
    notice.action!.run();
    expect(navigate).toHaveBeenCalledTimes(1);
    view.unmount();
  });

  it('isolates owner changes, ignores muted tasks and never auto-resolves an uncertain delivery on close', () => {
    const {sdk,publishNotice,withdrawNotice,navigate} = setup();
    const notices = botNotices(sdk);
    notices.snapshot({...data,bots:[{...bot, muted:true}]});
    expect(publishNotice).not.toHaveBeenCalled();
    const close = notices.mount(vi.fn());
    notices.visible('bot:host');
    notices.delivery('bot:host','private-id',true);
    close();
    const notice = publishNotice.mock.lastCall![0];
    expect(notice.inline).toBe(false);
    expect(withdrawNotice).not.toHaveBeenCalled();
    sdk.auth.getPrincipal = () => ({tenant_id:'tenant',project_id:'other',user_id:'user',role:'',email:'',permissions:[],auth_method:''});
    botNotices(sdk);
    expect(withdrawNotice).toHaveBeenCalledWith(notice.id,'removed');
    notice.action!.run();
    expect(navigate).not.toHaveBeenCalled();
  });

  it('groups uncertain messages by chat, closes only the last receipt and localizes summaries', () => {
    const publishNotice = vi.fn<(notice:PluginNotice) => void>();
    const withdrawNotice = vi.fn();
    const {sdk} = createTestUiSdk('agistack.bot',{scope:{locale:'zh-CN'},ui:{publishNotice,withdrawNotice}});
    const notices = botNotices(sdk);
    notices.delivery('bot:host','first',true);
    notices.delivery('bot:host','second',true);
    expect(publishNotice).toHaveBeenCalledTimes(1);
    expect(publishNotice.mock.calls[0][0].title).toBe('Bot 消息投递待确认');
    notices.delivery('bot:host','first',false);
    expect(withdrawNotice).not.toHaveBeenCalled();
    notices.delivery('bot:host','second',false);
    expect(withdrawNotice).toHaveBeenCalledWith(publishNotice.mock.calls[0][0].id,'resolved');
  });

  it('drops stale observer responses across a rapid workspace open and close', async () => {
    let finish!: (value:BotSnapshot) => void;
    const stale = new Promise<BotSnapshot>(resolve => {finish=resolve;});
    const fetch = vi.fn(async (path:string) => path === '/status' ? {revision:1,unread:1,pending_approvals:0} : stale);
    const {sdk,publishNotice} = setup(fetch);
    Object.assign(sdk,{execution:{id:'lease',generation:'first'}});
    const view = render(<BotHeaderAction sdk={sdk} open={vi.fn()} />);
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    const notices = botNotices(sdk);
    const close = notices.mount(vi.fn());
    notices.snapshot({...data, revision:2, tasks:[]});
    close();
    await act(async () => finish(data));
    expect(publishNotice).not.toHaveBeenCalled();
    view.unmount();
  });

  it('never echoes unrecognized diagnostics or offers replay for unknown effects', () => {
    const failure = {domain:'model',severity:'error',effect:'unknown',code:'constructor',diagnostic_id:'private-path',actions:[]} as const;
    const current = task({state:'failed',failure:{...failure,actions:[]},result:'private-path'});
    render(<><FailureNotice failure={current.failure} />
      <RecoveryActions task={current} tasks={[current]} control={vi.fn()} bots={[bot]} settings={vi.fn()} reply={vi.fn()} /></>);
    expect(document.body.textContent).not.toContain('private');
    expect(screen.queryByRole('button',{name:'Retry'})).toBeNull();
  });
});
