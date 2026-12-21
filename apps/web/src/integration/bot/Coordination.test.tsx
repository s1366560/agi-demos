import { render } from '@/integration/render';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { RecoveryProvider } from '@/integration/RecoveryProvider';
import { createPluginUiSdk } from '../../host/PluginUiSdk';
import BotWorkspace from '@agistack/bot-ui';
import { draftBot, errorText } from '@agistack/bot-ui/testing';
import { message, task } from '@agistack/bot-ui/testing';

import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { BotControl } from '@agistack/bot-contracts/generated/BotControl';

const host = { ...draftBot(), autonomous:false, id: 'host', name: 'Host' };
const peer = { ...draftBot(), autonomous:false, id: 'peer', name: 'Peer' };
function mount(tasks: BotTask[], messages: BotEnvelope[], options?: {
  post?: (value: BotControl) => Promise<void>;
  connections?: string[];
  history?: (path: string) => BotEnvelope[];
}) {
  const sdk = createPluginUiSdk('agistack.bot', { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  const data = { tasks, messages, revision: 7, rooms: [], bots: [{...host,targets:options?.connections ?? []}, peer] };
  const fetch = vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    if (path.startsWith('/history?') || path.startsWith('/exchange?')) return options?.history?.(path) ?? [];
    if (path.startsWith('/events?') || path === '/snapshot') return data;
    if (path === '/control') {
      const value = JSON.parse(String(init?.body));
      if (value.action !== 'read') await options?.post?.(value);
      return {ok: true};
    }
    if (path === '/routines') return [];
    if (path.startsWith('/bots')) {
      const bot = JSON.parse(String(init?.body));
      data.bots = data.bots.map(old => old.id === bot.id ? bot : old);
      return bot;
    }
    if (path === '/messages') return {message_id: JSON.parse(String(init?.body)).message_id, task_id:'next'};
    if (path === '/capabilities') return {root:'/project', tools:['read'],targets:[],models:[]};
    if (path === '/directories?path=.') return ['notes'];
    if (path === '/directories?path=notes') return [];
    throw Error('Unexpected path ' + path);
  });
  render(<RecoveryProvider owner={crypto.randomUUID()}><BotWorkspace sdk={sdk} host={{}} /></RecoveryProvider>);
  return fetch;
}

const owner = task({ state: 'reviewing', objective: 'Evaluate changes' });
const child = task({task_id: 'child', target: 'bot:peer', parent_task_id: 'task', state: 'completed', objective: 'Check lines'});
const outgoing: BotEnvelope = {...message, type: 'task.delegate', visible: true, to: 'bot:peer', task_id: 'child',
  parent_task_id: 'task', payload: {...message.payload, text:'Inspect one module'}};
const receipt: BotEnvelope = {...outgoing, type: 'task.result', visible:false, message_id: 'result', seq: 3,
  from:'bot:peer', to:'bot:host', payload:{...message.payload, text:'Confidential assessment'}};

describe('Bot collaboration and recovery', () => {
  it('separates the current wait from the receipt of each follow-up', async () => {
    mount([{...owner,state:'running',activity:'peer',steer_receipts:[
      {steer_id:'first',revision:1,status:'accepted'},
      {steer_id:'second',revision:2,status:'unknown'},
    ]}],[]);
    const panel = within(await screen.findByRole('complementary'));
    fireEvent.click(panel.getByText('Evaluate changes'));
    expect(panel.getByText('Awaiting agent response')).toBeVisible();
    expect(panel.getByText(/Follow-up 1 · Received by agent/)).toBeVisible();
    expect(panel.getByText(/Follow-up 2 · Receipt unconfirmed/)).toBeVisible();
  });

  it('counts individual decisions and uses the declared kind, even for a misleading title', async () => {
    const pending = {...child, target:'agent:other', state:'waiting_approval' as const};
    mount([owner, {...pending, approval_id:'a', approval_text:'ask_user\nPermission',
      approval:{kind:'peer',target:pending.target}},
      {...pending, task_id:'second', approval_id:'b', approval_text:'Provide context',
        approval:{kind:'question',target:pending.target}}], []);
    expect(await screen.findByRole('button',{name:'2 pending · 1 request'})).toBeVisible();
    expect(screen.getAllByRole('button',{name:'Approve once'})[0]).toBeEnabled();
    expect(screen.getAllByRole('button',{name:'Send answer'})[0]).toBeDisabled();
  });

  it('leaves an unrecognized operation visible and deniable without enabling approval', async () => {
    mount([owner, {...child, state:'waiting_approval', approval_id:'a', approval_text:'Check scope',
      approval:{kind:'unknown',target:child.target}}], []);
    expect((await screen.findAllByRole('button',{name:'Approve once'}))[0]).toBeDisabled();
    expect(screen.getAllByRole('button',{name:'Deny'})[0]).toBeEnabled();
  });

  it('previews the exact write only in the decision card and names its destination in activity', async () => {
    const args = {path:'reports/current.md',content:'Draft report\nReviewed locally'};
    const raw = JSON.stringify({tool:'write',workspace:'.',arguments:args});
    mount([{...owner,state:'waiting_approval',workspace:'.',approval_id:'check',approval_text:raw,
      approval:{kind:'tool',target:owner.target,tool:'write',workspace:'.',arguments:JSON.stringify(args)}}],[]);
    const panel = within(await screen.findByRole('complementary'));
    expect(panel.getByText('Write file · reports/current.md')).toBeVisible();
    expect(panel.queryByText(/Draft report/)).toBeNull();
    fireEvent.click(panel.getByText(owner.objective));
    expect(panel.getByText('Write file · Default workspace')).toBeVisible();
    expect(panel.getByText(args.path)).toBeVisible();
    expect(panel.getByText(/Draft report/, {selector:'pre.bot-write-preview'})).toBeVisible();
    fireEvent.click(panel.getByText('Full request'));
    expect(panel.getByText(raw)).toBeVisible();
  });

  it('keeps idle questions separate from background work, without a task bar or acknowledgements', async () => {
    const open = {...owner, state:'waiting_input' as const,objective:'Clarify the review'};
    const recent = task({task_id:'quick',root_task_id:'quick',state:'completed',objective:'Two plus two?'});
    const post = mount([open,recent],[
      {...message, type:'task.input_required',payload:{...message.payload,text:'Which files?'}},
      {...message, seq:2,message_id:'question',task_id:'quick',from:'user',type:'message.send',payload:{...message.payload,text:'Two plus two?'}},
      {...message, seq:3,message_id:'answer',task_id:'quick',payload:{...message.payload,text:'Four.'}},
    ]);
    const log = within(await screen.findByRole('log'));
    expect(log.getByText('Four.')).toBeVisible();
    expect(log.getByText('Which files?')).toBeVisible();
    expect(log.queryByText(/Needs input|Delivered|Completed|Add details/)).toBeNull();
    expect(within(screen.getByRole('main')).queryByText('Clarify the review')).toBeNull();
    const draft = screen.getByPlaceholderText('Send a message…');
    fireEvent.change(draft,{target:{value:'A different question'}});
    fireEvent.click(screen.getByRole('button',{name:'Send message'}));
    await waitFor(() => expect(post.mock.calls.some(([p]) => p === '/messages')).toBe(true));
    const body = post.mock.calls.find(([p]) => p === '/messages')?.[1]?.body;
    expect(JSON.parse(String(body)).reply_to).toBeUndefined();
    const ask = log.getByText('Two plus two?').closest('article')!;
    fireEvent.click(within(ask).getByRole('button',{name:'Reply to task'}));
    expect(screen.getByText('Follow up on · Two plus two?')).toBeVisible();
    fireEvent.click(screen.getByRole('button',{name:'Remove reply'}));
    expect(screen.queryByText(/Follow up on/)).toBeNull();
  });

  it('uses only the current user-visible question in Activity and keeps a neutral fallback for private history', async () => {
    mount([task({state:'waiting_input',objective:'Choose a file',progress:'private status'}),
      task({task_id:'other',root_task_id:'other',state:'waiting_input',objective:'Old request'})],
      [{...message,type:'task.input_required',visible:true,payload:{...message.payload,text:'Which report should I open?'}},
       {...message,type:'task.input_required',task_id:'other',message_id:'hidden',seq:2,visible:false,
         payload:{...message.payload,text:'Internal handoff'}}]);
    const panel = within(await screen.findByRole('complementary'));
    expect(panel.getByText('Which report should I open?')).toBeVisible();
    expect(panel.getAllByText('Awaiting your reply')).toHaveLength(1);
    expect(panel.queryByText(/Internal handoff|private status|Needs input/)).toBeNull();
    await act(async () => fireEvent.click(panel.getByText('Choose a file')));
    expect(panel.getByText('Awaiting your reply')).toBeVisible();
    expect(panel.getByText('Which report should I open?')).toBeVisible();
  });

  it('keeps actionable approvals at the original turn, above newer independent answers', async () => {
    const blocked = {...owner,state:'waiting_approval' as const,approval_id:'approval',approval_text:'ask_user\nChoose a project'};
    mount([blocked,task({task_id:'new',state:'completed'})],[
      {...message,type:'task.approval_required',visible:true,payload:{...message.payload,text:'Choose a project'}},
      {...message,task_id:'new',seq:2,message_id:'answer',payload:{...message.payload,text:'Fresh answer'}},
    ]);
    const log = within(await screen.findByRole('log'));
    const action = log.getByRole('button',{name:'Send answer'});
    expect(action.compareDocumentPosition(log.getByText('Fresh answer')) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(log.queryByText(/Approval requested/)).toBeNull();
    expect(log.queryByText('Needs approval')).toBeNull();
  });

  it.each([
    ['TASK_BUDGET_INSUFFICIENT','checkpoint'],
    ['CONTEXT_WINDOW_INSUFFICIENT','context window'],
    ['BILLED_DECISION_BUDGET_INSUFFICIENT','saved result'],
  ])('explains checkpoint rejection %s without asking users for payment or internal settings',(code,hint) => {
    const body = errorText({status:409,failure:{code},message:'private diagnostics'});
    expect(body).toContain(hint);
    expect(body).not.toMatch(/private diagnostics|charge|budget|billed|payment/i);
  });

  it('drops obsolete checkpoint instructions after resume without rewriting user or result text', async () => {
    const body = 'Remaining task budget is insufficient. The checkpoint is saved. Adjust the task budget and confirm to continue.';
    const payload = {...message.payload,text:body};
    mount([task({state:'completed'})],[
      {...message,type:'message.send',from:'user',to:'bot:host',payload},
      {...message,type:'task.input_required',seq:2,message_id:'old',payload},
      {...message,type:'task.result',seq:3,message_id:'reply',payload},
    ]);
    const log = within(await screen.findByRole('log'));
    expect(log.getAllByText(body)).toHaveLength(2);
    expect(log.queryByText('Resume from checkpoint')).toBeNull();
  });

  it('preserves an interrupted legacy run without presenting the retired limit as a requirement', async () => {
    const text = 'Execution budget exhausted';
    mount([task({state:'failed',result:text,failure:{code:'BUDGET_EXHAUSTED',domain:'model',
      severity:'error',actions:['confirm_retry'],effect:'none',diagnostic_id:'diag'}})],
      [{...message,type:'task.failed',payload:{...message.payload,text}}]);
    const panel = within(await screen.findByRole('complementary'));
    expect(panel.queryByText(text)).toBeNull();
    expect(panel.getByText('Failed')).toBeVisible();
    const chat = within(screen.getByRole('log'));
    expect(chat.getByText(/previous run stopped/i)).toBeVisible();
    expect(chat.getByRole('button',{name:'Retry'})).toBeEnabled();
  });

  it('keeps genuine context limits actionable with an editable window and a narrower request', async () => {
    mount([task({state:'waiting_input',budget_block:{reason:'window',limit:16000,input_estimate:18000,reserve:1024,used:61986}})],
      [{...message,type:'task.input_required',payload:{...message.payload,text:'Limit reached'}}]);
    const log = within(await screen.findByRole('log'));
    expect(log.getByText('Context window too small')).toBeVisible();
    expect(log.queryByRole('button',{name:'Resume from checkpoint'})).toBeNull();
    expect(log.getByRole('button',{name:'Reduce scope'})).toBeEnabled();
    expect(log.queryByText(/61986|payment|budget|charge/i)).toBeNull();
    fireEvent.click(log.getByRole('button',{name:'Change context window'}));
    const dialog = within(screen.getByRole('dialog'));
    const windowSize = await dialog.findByLabelText('Context window (tokens)');
    expect(windowSize).toHaveValue(16000);
    fireEvent.change(windowSize, {target:{value:32000}});
    fireEvent.click(dialog.getByRole('button',{name:'Save'}));
    expect(await log.findByRole('button',{name:'Resume from checkpoint'})).toBeVisible();
    const panel = within(screen.getByRole('complementary'));
    await act(async () => fireEvent.click(panel.getByText('Review')));
    expect(panel.queryByText(/61986|payment|budget|charge/i)).toBeNull();
  });

  it('closes a narrow task overlay back to the transcript before returning to chat', async () => {
    vi.stubGlobal('innerWidth',355);
    try {
      mount([owner,child],[outgoing,receipt]);
      const entry = await screen.findByRole('button',{name:/Result from Peer/});
      await act(async () => fireEvent.click(entry));
      const inspect = screen.getByRole('button',{name:'View task'});
      inspect.focus();
      fireEvent.click(inspect);
      const panel = screen.getByRole('complementary');
      expect(panel).toHaveFocus();
      fireEvent.keyDown(panel,{key:'Escape'});
      await waitFor(() => expect(inspect).toHaveFocus());
      fireEvent.keyDown(inspect,{key:'Escape'});
      expect(entry).toHaveFocus();
    } finally { vi.unstubAllGlobals(); }
  });
  it('removes machine references from exchange text but preserves source paths and line numbers', async () => {
    const uuid = '78efcc21-9876-1234-abcd-6543210adefa';
    mount([owner,{...child, objective:'/Users/private/project/crates/example.rs'}],
      [{...outgoing,payload:{...outgoing.payload,text:'Check src/example.rs:32, not /Users/private/app/src. Ref '+uuid}}]);
    const view = await screen.findByRole('button',{name:/View exchange/});
    await act(async () => fireEvent.click(view));
    const region = screen.getByRole('region',{name:'Collaboration transcript'});
    expect(region).toHaveTextContent('src/example.rs:32');
    expect(region).not.toHaveTextContent('/Users/private');
    expect(region).not.toHaveTextContent(uuid);
    expect(region).toHaveTextContent('Return to the conversation to send a message.');
  });

  it('marks only current, acknowledged requirements as forwarded or accepted', async () => {
    const review = {...owner,state:'completed' as const,required_reviews:1,satisfied_reviews:1,requirements_revision:2};
    mount([review,{...child,requirements_revision:2}, {...child,task_id:'stale',requirements_revision:1}],
      [{...message,reply_to:'origin',to:'bot:host',from:'user',type:'message.send',requirements_revision:2},
       {...message,message_id:'accepted',seq:5,requirements_revision:2}]);
    const log = within(await screen.findByRole('log'));
    expect(log.queryByText(/v2|Required reviews/)).toBeNull();
    const panel = within(screen.getByRole('complementary'));
    await act(async () => fireEvent.click(panel.getByText('Evaluate changes')));
    expect(panel.getByText('Shared v2 with Peer')).toBeVisible();
    expect(panel.getByText('Accepted against v2')).toBeVisible();
  });
  it('keeps the selected transcript private to a single delegation for the same pair of Bots', async () => {
    const older = {...child,task_id:'older', objective:'Older request'};
    mount([owner,child,older],[outgoing,receipt], {
      history:path => path.includes('task_id=older') ? [{...receipt, task_id:'older', message_id:'old',
        payload:{...receipt.payload,text:'Older result'}}] : [],
    });
    const log = within(await screen.findByRole('log'));
    const button = log.getByRole('button',{name:/Result from Peer/});
    fireEvent.click(button);
    fireEvent.change(screen.getByLabelText('Exchanges between these participants'), {target:{value:'older'}});
    expect(await screen.findByText('Older result')).toBeVisible();
    expect(screen.queryByText('Confidential assessment')).toBeNull();
    fireEvent.keyDown(document.activeElement!,{altKey:true,key:'ArrowLeft'});
    expect(button).toHaveFocus();
    fireEvent.keyDown(button,{altKey:true,key:'ArrowRight'});
    expect(await screen.findByText('Older result')).toBeVisible();
    fireEvent.keyDown(document.activeElement!,{key:'Escape'});
    expect(button).toHaveFocus();
  });

  it('allows a one-time workspace only on one private message without delegations', async () => {
    const fetch = mount([],[],{connections:['bot:peer']});
    const draft = await screen.findByPlaceholderText('Send a message or @ a Bot…');
    fireEvent.click(screen.getByRole('button',{name:'Choose workspace'}));
    const form = within(screen.getByRole('dialog'));
    await waitFor(() => expect(form.getByText('Choose folder')).toBeEnabled());
    fireEvent.click(form.getByText('Choose folder'));
    fireEvent.click(await form.findByText('notes'));
    await form.findByText('No subfolders');
    fireEvent.click(form.getByText('Use this folder'));
    fireEvent.click(form.getByText('Read only for this request'));
    expect(screen.getByText(/Read only for this request · notes/)).toBeVisible();
    fireEvent.change(draft,{target:{value:'Discuss with @Peer'}});
    const send = screen.getByRole('button',{name:'Send message'});
    expect(send).toBeDisabled();
    function lastMessage() {
      const calls = fetch.mock.calls.filter(([path]) => path === '/messages');
      return JSON.parse(String(calls.at(-1)?.[1]?.body ?? '{}'));
    }
    fireEvent.change(draft,{target:{value:'Check files'}});
    fireEvent.click(send);
    await waitFor(() => expect(lastMessage()).toMatchObject({text:'Check files', workspace_once:'notes'}));
    expect(screen.queryByLabelText('Remove temporary workspace')).toBeNull();
    fireEvent.change(draft,{target:{value:'No files'}});
    fireEvent.click(send);
    await waitFor(() => expect(lastMessage().text).toBe('No files'));
    expect(lastMessage().workspace_once).toBeUndefined();
    expect(fetch.mock.calls.some(([path]) => path === '/bots')).toBe(false);
  });
  it('keeps historical sent and returned facts distinct, targets the clicked event and restores focus and draft', async () => {
    mount([owner, child], [outgoing, receipt, {...receipt, seq:4, message_id:'duplicate'}]);
    const log = within(await screen.findByRole('log'));
    const draft = screen.getByPlaceholderText('Send a message…');
    fireEvent.change(draft, {target: {value: 'Keep my notes'}});
    expect(log.getByText(/Sent to Peer/)).toBeVisible();
    expect(log.queryByText(/Awaiting coordinator review/)).toBeNull();
    expect(log.queryByText('Confidential assessment')).toBeNull();
    const button = log.getByRole('button', {name:/Result from Peer/});
    fireEvent.click(button);
    const transcript = within(await screen.findByRole('region', {name:'Collaboration transcript'}));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(transcript.getAllByText('Confidential assessment')[0].closest('article')).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, {key: 'Escape'});
    expect(button).toHaveFocus();
    expect(draft).toHaveValue('Keep my notes');
    fireEvent.click(log.getByRole('button', {name:/View exchange/}));
    await waitFor(() => expect(screen.getByText('Inspect one module').closest('article')).toHaveFocus());
  });

  it('groups attention by root and submits one approval from both open panels', async () => {
    let finish!: () => void;
    const post = vi.fn((_command: BotControl) => new Promise<void>(resolve => {finish = resolve;}));
    mount([owner, {...child, state:'waiting_approval', approval_id:'ask', revision: 3, approval_text:'ask_user\nWhere?'},
      {...child,task_id:'blocked',state:'waiting_input',objective:'Need scope'}], [], {post});
    const panel = within(await screen.findByRole('complementary'));
    expect(panel.getByText('Needs attention')).toHaveTextContent('1');
    expect(panel.queryByText('In progress')).toBeNull();
    await act(async () => fireEvent.click(panel.getByText('Evaluate changes')));
    fireEvent.change(screen.getAllByPlaceholderText('Enter your answer')[0], {target: {value:'This module'}});
    expect(screen.getAllByDisplayValue('This module')).toHaveLength(2);
    const buttons = screen.getAllByRole('button', {name:'Send answer'});
    fireEvent.click(buttons[0]);
    fireEvent.click(buttons[1]);
    expect(buttons.every(b => b.hasAttribute('disabled'))).toBe(true);
    expect(panel.getByRole('button',{name:'Cancel task'})).toBeDisabled();
    await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
    await act(async () => finish());
    expect(post.mock.calls[0][0]).toMatchObject({approval_id:'ask',expected_revision:3,task_id:'child',text:'This module'});
  });

  it('does not discard a draft or its reply target when preparing a routine', async () => {
    mount([owner], [message]);
    const draft = await screen.findByPlaceholderText('Send a message…');
    fireEvent.change(draft, {target:{value:'My private note'}});
    fireEvent.click(screen.getByRole('button', {name:'Reply to task'}));
    expect(screen.getByText(/Follow up on/)).toBeVisible();
    fireEvent.click(screen.getByRole('button', {name:'Mention or reply'}));
    await act(async () => fireEvent.click(screen.getByRole('button', {name:'Plan a routine'})));
    expect(draft).toHaveValue('My private note');
    expect(screen.getByText(/Follow up on/)).toBeVisible();
  });
});

describe('Bot evidence and recovery controls', () => {
  const wait = {...message, type:'task.input_required' as const};
  const waiting = task({state:'waiting_input',revision:13});
  it('preserves peer receipts when the coordinator stops at a budget check', async () => {
    mount([{...waiting,budget_block:{reason:'task',limit:10,input_estimate:70,reserve:0,used:90}},child],
      [outgoing,receipt,{...wait,message_id:'budget',seq:5}]);
    const view = await screen.findByRole('button',{name:/Result from Peer/});
    await act(async () => fireEvent.click(view));
    expect(screen.getByText('Confidential assessment').closest('article')).toHaveFocus();
    expect(screen.getByText('Review pending')).toBeVisible();
  });
  it('keeps read ranges distinct from user text, adjacent reads, other actors, versions and missing ranges', async () => {
    const r = {call_id:'one',workspace:'Project',path:'lib.rs',version:'A',requested_offset:5,requested_limit:18,
      offset_line:5,returned_lines:10,delivered_lines:7,model_lines:4,truncated:true,failed:false,model_ranges:[[5,8] as [number,number]]};
    mount([{...owner, read_receipts:[
      r,{...r,call_id:'two',offset_line:10,model_ranges:[[10,11]]},
      {...r,call_id:'three',workspace:'Notes'},
      {...r,call_id:'four',version:'B',model_lines:0,model_ranges:undefined},
      {...r,call_id:'five',workspace:'Old',failed:true,path:'/Users/private/notes.md'},
      {...r,call_id:'anon',workspace:'abcdef'+'1'.repeat(58),path:'file.rs',failed:true},
    ]}, {...child, read_receipts:[{...r,call_id:'six'}]}],
    [{...message,payload:{...message.payload,text:'I read 200 files'}}]);
    const chat = within(await screen.findByRole('log'));
    expect(chat.queryByText('Read 2 files')).toBeNull();
    const log = within(screen.getByRole('complementary'));
    await act(async () => fireEvent.click(log.getByText('Evaluate changes')));
    fireEvent.click(log.getByText('Read 2 files'));
    expect(log.getAllByText('lib.rs')).toHaveLength(4);
    expect(log.getByText('5–19')).toBeVisible();
    expect(log.getByText('5–8, 10–11')).toBeVisible();
    expect(log.getByText('Peer · Project')).toBeVisible();
    expect(log.getByText('Host · Workspace · abcdef')).toBeVisible();
    expect(log.getByText('Version B')).toBeVisible();
    expect(log.getAllByText('A read failed')).toHaveLength(2);
    expect(log.queryByText(/Users\/private/)).toBeNull();
  });

  it('allows remeasurement after a recorded supplement, but does not resume automatically', async () => {
    const post = vi.fn(async (_c:BotControl) => {});
    mount([{...waiting,requirements_revision:2,budget_block:{
      reason:'window',limit:16000,input_estimate:18200,reserve:1024,used:61986,
    }}],[{...wait,requirements_revision:1},{...message,from:'user',to:'bot:host',message_id:'update',seq:2,
      type:'message.send',requirements_revision:2,reply_to:'msg',payload:{...message.payload,text:'Read only the conclusion.'}}],{post});
    const chat = within(await screen.findByRole('log'));
    expect(chat.getByText('Read only the conclusion.')).toBeVisible();
    expect(chat.getByRole('button',{name:'Resume from checkpoint'})).toBeEnabled();
    expect(post).not.toHaveBeenCalled();
    const panel = within(screen.getByRole('complementary'));
    await act(async () => fireEvent.click(panel.getByText('Review')));
    expect(panel.getByRole('button',{name:'Resume from checkpoint'})).toBeEnabled();
    expect(post).not.toHaveBeenCalled();
  });

  it.each(['task','billed'])('resumes an old %s checkpoint once without payment or configuration prompts', async reason => {
    const post = vi.fn(async (_c:BotControl) => {});
    const old = {...wait,payload:{...wait.payload,text:'Increase the task budget to proceed.'}};
    mount([{...waiting,budget_block:{reason,limit:2014,input_estimate:3500,reserve:503,used:61986}}],[old],{post});
    const confirm = vi.spyOn(window,'confirm').mockReturnValue(false);
    try {
      const log = within(await screen.findByRole('log'));
      expect(log.queryByText(/61986|increase|budget|charges|billed|payment/i)).toBeNull();
      const resume = log.getByRole('button',{name:'Resume from checkpoint'});
      const panel = within(screen.getByRole('complementary'));
      await act(async () => fireEvent.click(panel.getByText('Review')));
      expect(panel.queryByText(/61986|increase|budget|charges|billed|payment/i)).toBeNull();
      fireEvent.click(resume);
      fireEvent.click(panel.getByRole('button',{name:'Resume from checkpoint'}));
      expect(confirm).not.toHaveBeenCalled();
      await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
      expect(post).toHaveBeenCalledWith(expect.objectContaining({
        operation_id:expect.any(String),expected_revision:13,task_id:'task',action:'resume_budget',
      }));
    } finally { confirm.mockRestore(); }
  });

  it('retries only the selected unresolved obligation and never claims the entire review passed', async () => {
    const post = vi.fn(async (_c:BotControl) => {});
    mount([{...waiting,required_reviews:2,satisfied_reviews:1,requirements_revision:3,pending_reviews:[
      {review_id:'obligation',target:'bot:peer',objective:'Check migration'},
    ]}],[wait],{post});
    const confirm = vi.spyOn(window,'confirm').mockReturnValue(true);
    try {
      const retry = await screen.findByRole('button',{name:'Request review again'});
      expect(within(screen.getByRole('log')).queryByText(/Required reviews|Requirements v3/)).toBeNull();
      const panel = within(screen.getByRole('complementary'));
      await act(async () => fireEvent.click(panel.getByText('Review')));
      expect(panel.getByText('Required reviews satisfied 1/2')).toBeVisible();
      expect(panel.getByText('Requirements v3')).toBeVisible();
      expect(post).not.toHaveBeenCalled();
      fireEvent.click(retry);
      expect(confirm).toHaveBeenCalledWith(expect.stringMatching(/Peer.*Check migration/));
      await waitFor(() => expect(post).toHaveBeenCalledWith(expect.objectContaining({
        task_id:'task', action:'retry_review', expected_revision:13, review_id:'obligation',
      })));
    } finally { confirm.mockRestore(); }
  });

  it('requires a selection for ambiguous controls and excludes stale or unrelated targets', async () => {
    const post = vi.fn(async (_c:BotControl) => {});
    const candidate = task({task_id:'live',root_task_id:'live',objective:'Original review',state:'running'});
    mount([{...waiting,related_candidates:['live','done','private'],pending_control:'status'},candidate,
      {...candidate,task_id:'done',objective:'Old review',state:'completed'},
      {...candidate,task_id:'private',objective:'Secret',conversation_id:'bot:peer'}],[wait],{post});
    const log = within(await screen.findByRole('log'));
    expect(post).not.toHaveBeenCalled();
    expect(log.queryByText('Old review')).toBeNull();
    expect(log.queryByText('Secret')).toBeNull();
    fireEvent.click(log.getByRole('button',{name:/Check progress.*Original review/}));
    await waitFor(() => expect(post).toHaveBeenCalledWith(expect.objectContaining({
      task_id:'task',related_task_id:'live',action:'select_target',expected_revision:13,
    })));
  });

  it('locates an older chat event from task details rather than opening a different exchange', async () => {
    const latest = Array.from({length:50},(_,i) => ({...message,task_id:'different',message_id:'later-'+i,seq:i+2}));
    const fetch = mount([owner],[],{history:path => path.endsWith('&before=2') ? [message] : path.includes('task_id=') ? [] : latest});
    const activity = within(await screen.findByRole('complementary'));
    fireEvent.click(activity.getByText('Evaluate changes'));
    fireEvent.click(activity.getByRole('button',{name:'View in chat'}));
    await waitFor(() => expect(document.activeElement?.id).toBe('bot-event-msg'));
    expect(fetch.mock.calls.some(([path]) => path.startsWith('/exchange'))).toBe(false);
  });
});

it('offers a single policy recheck across chat, task details and the global center', async () => {
  const post = vi.fn(async (_command: BotControl) => {});
  mount([task({state:'waiting_input',revision:9,blocked_tool:'list',workspace:'/src/portal',
    failure:{domain:'permission',code:'POLICY_UNAVAILABLE',severity:'error',effect:'none',diagnostic_id:'trace',actions:[]}})],
    [{...message,type:'task.input_required',visible:true}], {post});
  const chat = within(await screen.findByRole('log'));
  expect(chat.getByText(/POLICY_UNAVAILABLE/)).toBeVisible();
  fireEvent.click(chat.getByRole('button',{name:'Task details'}));
  const panel = within(await screen.findByRole('complementary'));
  fireEvent.click(panel.getByRole('button',{name:'Review permissions'}));
  expect(await screen.findByRole('button',{name:'Workspace & permissions'})).toHaveAttribute('aria-pressed','true');
  await act(async () => fireEvent.click(within(screen.getByRole('dialog')).getByRole('button',{name:'Cancel'})));
  const recheck = {name:'Recheck and continue'};
  fireEvent.click(chat.getByRole('button',recheck));
  expect(panel.getByRole('button',recheck)).toBeDisabled();
  fireEvent.click(screen.getByRole('button',{name:'Task center'}));
  const center = within(screen.getByRole('region',{name:'Task center'}));
  fireEvent.click(center.getByText('Review'));
  expect(center.getByRole('button',recheck)).toBeDisabled();
  await waitFor(() => expect(post).toHaveBeenCalledTimes(1));
  expect(post).toHaveBeenCalledWith(expect.objectContaining({action:'recheck_policy',task_id:'task',expected_revision:9,operation_id:expect.any(String)}));
});
