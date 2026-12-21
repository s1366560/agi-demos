import { render as renderView } from '@/integration/render';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import type { ReactElement } from 'react';
import { describe, expect, it, vi } from 'vitest';

import { createPluginUiSdk } from '../../host/PluginUiSdk';
import { recoveryStore } from '@/host/useRecoveryStore';
import { RecoveryProvider } from '@/integration/RecoveryProvider';
import { localeRuntime } from '../../i18n/localeRuntime';
import { draftBot } from '@agistack/bot-ui/testing';
import { task, message } from '@agistack/bot-ui/testing';
import BotWorkspace from '@agistack/bot-ui';
import { BotHeaderAction } from '@agistack/bot-ui/header';

function render(element: ReactElement) {
  const owner = crypto.randomUUID();
  return renderView(element, { wrapper: ({children}) =>
    <RecoveryProvider owner={owner}>{children}</RecoveryProvider> });
}

import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotControl } from '@agistack/bot-contracts/generated/BotControl';
import type { BotMessage } from '@agistack/bot-contracts/generated/BotMessage';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotModelOption } from '@agistack/bot-contracts/generated/BotModelOption';

const bot = { ...draftBot(), autonomous:false, id: 'host', name: 'Assistant' };
function setup(snapshot: Partial<BotSnapshot>, firstUnconfirmed = false, models?: BotModelOption[]) {
  const data: BotSnapshot = { revision: 12, bots: [bot], rooms: [], tasks: [], messages: [], ...snapshot };
  const commands: BotControl[] = [];
  const sent: BotMessage[] = [];
  const saved: BotDefinition[] = [];
  const sdk = createPluginUiSdk('agistack.bot', { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  const fetch = vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
    const input = init?.body ? JSON.parse(String(init.body)) : null;
    if (path.startsWith('/history?')) return [];
    if (path.startsWith('/events?after=12&page=1&wait_ms=')) return data;
    if (path.startsWith('/operations/')) return { operation_id: path.slice(12), status:'not_found' };
    if (path.startsWith('/exchange?task_id=')) return data.messages.filter(e => e.task_id === 'analysis');
    switch (path) {
      case '/suggest': return { ...draftBot(), name: 'Analyst', role: 'Reviewer', skills: ['Compare rates'],
        tools: ['bash'], targets: ['agent:default'], preapproved: ['bash'], allow_network: true, workspace: '.', memory: 'private' };
      case '/routines': return [];
      case '/snapshot': return {...data};
      case '/messages':
        sent.push(input);
        if (firstUnconfirmed && sent.length === 1) throw new Error('No acknowledgement');
        return {message_id: input.message_id, request_id: 'req', task_id: 'task'};
      case '/control':
        commands.push(input);
        return {ok: true};
      case '/capabilities': return {root: '/project', tools: ['read', 'write', 'bash'], targets: ['agent:default','agent:custom'], models};
      case '/directories?path=.': return ['notes'];
      case '/directories?path=notes': return [];
      case '/bots':
        saved.push(input);
        if (!input.id) data.bots = [...data.bots, {...input, id: 'new'}];
        return {...input, id: input.id || 'new'};
      case '/status': return {revision: 12, pending_approvals: 3, unread: 1};
      default: throw new Error('Unexpected path ' + path);
    }
  });
  return { sdk, commands, sent, saved, fetch };
}

describe('Bot model selection', () => {
  const models: BotModelOption[] = [
    {provider:'local-provider', model:'fast', name:'Active model', active:true},
    {provider:'deepseek', model:'deepseek-flash', name:'DeepSeek V4.1 Flash', active:false},
  ];

  it('uses the selected provider and model for suggestions and creation without granting permissions', async () => {
    const { sdk, saved, fetch } = setup({bots: []}, false, models);
    render(<BotWorkspace sdk={sdk} host={{}} />);
    await screen.findByText('Create your first Bot');
    fireEvent.click(screen.getAllByRole('button', {name:'Create Bot'})[0]);
    const editor = within(screen.getByRole('dialog'));
    fireEvent.click(editor.getByText('Templates & advanced settings'));
    fireEvent.click(editor.getByText('Model & context'));
    await editor.findByRole('option', {name:/System default.*Active model/, selected:true});
    const select = editor.getByRole('combobox', {name:'Bot model'});
    const option = editor.getByRole('option', {name:/DeepSeek V4.1 Flash.*deepseek/}) as HTMLOptionElement;
    fireEvent.change(select, {target: {value: option.value}});
    fireEvent.click(editor.getByText('Basic info'));
    fireEvent.click(editor.getByText('Data analyst'));
    fireEvent.click(editor.getByRole('button', {name:'Suggest setup'}));
    await editor.findByText('Apply suggestions');
    const payload = fetch.mock.calls.find(([path]) => path === '/suggest')?.[1]?.body;
    expect(JSON.parse(String(payload))).toMatchObject({provider:'deepseek', model:'deepseek-flash'});
    expect(editor.getByText(/DeepSeek V4.1 Flash/)).toBeVisible();
    fireEvent.click(editor.getByRole('button', {name:'Create Bot'}));
    await waitFor(() => expect(saved[0]).toMatchObject({
      model:'deepseek-flash', provider:'deepseek', targets:[], tools:[], allow_network:false,
    }));
    expect(fetch.mock.calls.filter(([path]) => path === '/capabilities')).toHaveLength(1);
  });

  it('allows an existing pinned Bot to follow the active model without freezing its current ID', async () => {
    const { sdk, saved } = setup({bots:[{...bot, provider:'deepseek', model:'deepseek-flash'}]}, false, models);
    render(<BotWorkspace sdk={sdk} host={{}} />);
    fireEvent.click(await screen.findByRole('button', {name:'Bot settings'}));
    const editor = within(screen.getByRole('dialog'));
    fireEvent.click(editor.getByText('Model & context'));
    expect(await editor.findByRole('option', {name:/DeepSeek V4.1 Flash/, selected:true})).toBeVisible();
    fireEvent.change(editor.getByLabelText('Bot model'), {target:{value:''}});
    fireEvent.click(editor.getByText('Basic info'));
    expect(editor.getByText(/System default.*Active model/)).toBeVisible();
    fireEvent.click(editor.getByRole('button', {name:'Save'}));
    await waitFor(() => expect(saved[0]).toMatchObject({provider:'', model:''}));
  });

  it('retains manual provider and model overrides when the Host has no catalog', async () => {
    const { sdk, saved } = setup({bots:[{...bot, provider:'proxy', model:'family/old'}]});
    render(<BotWorkspace sdk={sdk} host={{}} />);
    fireEvent.click(await screen.findByRole('button', {name:'Bot settings'}));
    const editor = within(screen.getByRole('dialog'));
    fireEvent.click(editor.getByText('Model & context'));
    expect(editor.getByLabelText('Provider')).toHaveValue('proxy');
    expect(editor.getByLabelText('Model ID')).toHaveValue('family/old');
    fireEvent.change(editor.getByLabelText('Provider'), {target:{value:' custom '}});
    fireEvent.change(editor.getByLabelText('Model ID'), {target:{value:' family/new:latest '}});
    fireEvent.click(editor.getByRole('button', {name:'Save'}));
    await waitFor(() => expect(saved[0]).toMatchObject({provider:'custom', model:'family/new:latest'}));
  });

  it('discards pending suggestions from a different model and permits a custom ID', async () => {
    const { sdk, saved } = setup({bots:[]}, false, models);
    render(<BotWorkspace sdk={sdk} host={{}} />);
    await screen.findByText('Create your first Bot');
    fireEvent.click(screen.getAllByRole('button', {name:'Create Bot'})[0]);
    const editor = within(screen.getByRole('dialog'));
    fireEvent.click(editor.getByText('Templates & advanced settings'));
    fireEvent.click(editor.getByText('Research assistant'));
    fireEvent.click(editor.getByRole('button', {name:'Suggest setup'}));
    await editor.findByText('Apply suggestions');
    fireEvent.click(editor.getByText('Model & context'));
    fireEvent.change(editor.getByLabelText('Bot model'), {target:{value:'manual'}});
    fireEvent.change(editor.getByLabelText('Provider'), {target:{value:'deepseek'}});
    expect(editor.queryByText('Apply suggestions')).toBeNull();
    fireEvent.change(editor.getByLabelText('Model ID'), {target:{value:'deepseek-flash'}});
    fireEvent.change(editor.getByLabelText('Model ID'), {target:{value:'deepseek-flash-custom'}});
    fireEvent.click(editor.getByRole('button', {name:'Create Bot'}));
    await waitFor(() => expect(saved[0]).toMatchObject({provider:'deepseek', model:'deepseek-flash-custom'}));
  });
});

describe('Isolated Bot workspace', () => {
  it('defaults to autonomous execution without pinning a folder or copying grants', async () => {
    const {sdk,saved} = setup({bots:[]});
    render(<BotWorkspace sdk={sdk} host={{}} />);
    await screen.findByText('Create your first Bot');
    fireEvent.click(screen.getAllByRole('button', {name:'Create Bot'})[0]);
    const editor = within(screen.getByRole('dialog'));
    expect(editor.queryByLabelText('Bot model')).toBeNull();
    expect(editor.getByRole('checkbox',{name:'Autonomous mode'})).toBeChecked();
    fireEvent.change(editor.getByLabelText('Bot name'), {target:{value:'Brief'}});
    fireEvent.change(editor.getByLabelText('Purpose (optional)'), {target:{value:'Summarize notes'}});
    fireEvent.click(editor.getByRole('button', {name:'Create Bot'}));
    await waitFor(() => expect(saved[0]).toMatchObject({name:'Brief',autonomous:true,description:'Summarize notes',
      model:'',workspace:'',tools:[],targets:[],allow_network:false,approval_mode:'ask_before_action'}));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  });
  it('opens scoped status and exposes unread and approval counts', async () => {
    const { sdk } = setup({});
    const open = vi.fn();
    render(<BotHeaderAction sdk={sdk} open={open} />);
    fireEvent.click(await screen.findByLabelText(/1 unread · 3 pending approvals/));
    expect(open).toHaveBeenCalledOnce();
  });

  it('keeps drafts per conversation and reuses the nonce after a lost acknowledgement', async () => {
    const { sdk, sent, fetch } = setup({
      bots: [bot, { ...draftBot(), name: 'Research', id: 'research' }],
      rooms: [{id: 'board', name: 'Board', host_id: 'host', members: ['host', 'research'], archived: false, version: 1}],
    }, true);
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const draft = await screen.findByRole('textbox');
    fireEvent.change(draft, { target: { value: 'Later' } });
    fireEvent.click(screen.getByRole('button', { name: 'Board' }));
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '@Research Review notes' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('No acknowledgement');
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await waitFor(() => expect(screen.getByRole('textbox')).toHaveValue(''));
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[0]).toEqual(sent[1]);
    expect(sent[0]).toMatchObject({conversation_id: 'room:board', mentions: ['research']});
    expect(fetch.mock.calls.some(([path]) => path.startsWith('/events?after=12&page=1'))).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: 'Assistant' }));
    await waitFor(() => expect(screen.getByRole('textbox')).toHaveValue('Later'));
  });

  it('keeps input available while delegated work awaits approval, using exact ids and no resource loads', async () => {
    const { sdk, commands, sent } = setup({
      tasks: [task({state: 'waiting_approval', approval_id: 'grant', approval_text: 'ask_user\nPlease choose', target: 'agent:default'})],
      messages: [{...message, payload: {...message.payload, text:'[image:att-1] ![external](https://example.com/test.png)'}}],
    });
    const { container } = render(<BotWorkspace sdk={sdk} host={{}} />);
    const approval = await screen.findByText('Send answer');
    expect(approval).toBeDisabled();
    expect(container.querySelector('img')).toBeNull();
    fireEvent.change(screen.getByPlaceholderText('Send a message…'), { target: { value: 'Parallel' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await waitFor(() => expect(sent).toHaveLength(1));
    fireEvent.change(screen.getByPlaceholderText('Enter your answer'), {target: {value: 'Option A'}});
    fireEvent.click(approval);
    await waitFor(() => expect(commands).toContainEqual({
      action: 'approve', operation_id:expect.any(String), task_id:'task', approval_id: 'grant', text:'Option A',
    }));
  });

  it('keeps coordination and per-request context settings without legacy spend or duration limits', async () => {
    expect(draftBot()).toMatchObject({timeout_seconds:0,token_budget:0});
    const {sdk,saved} = setup({bots:[{...bot,token_budget:64000,timeout_seconds:90,concurrency:2,max_depth:2}]});
    render(<BotWorkspace sdk={sdk} host={{}} />);
    fireEvent.click(await screen.findByRole('button',{name:'Bot settings'}));
    const form = within(screen.getByRole('dialog'));
    fireEvent.click(form.getByRole('button',{name:'Advanced'}));
    expect(form.queryByText(/Execution limits|Timeout in seconds|Task token budget|Max steps/)).toBeNull();
    expect(form.getByLabelText('Parallel tasks')).toHaveValue(2);
    expect(form.getByLabelText('Delegation depth')).toHaveValue(2);
    fireEvent.click(form.getByText('Model & context'));
    const context = form.getByLabelText('Context window (tokens)');
    fireEvent.change(context,{target:{value:32000}});
    fireEvent.click(form.getByRole('button',{name:'Save'}));
    await waitFor(() => expect(saved[0]).toMatchObject({
      timeout_seconds:0,token_budget:0,concurrency:2,max_depth:2,context_tokens:32000,
    }));
  });

  it('exposes only a workspace and approval mode, deriving tool grants on the server', async () => {
    const { sdk, saved } = setup({ bots: [] });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    await screen.findByText('Create your first Bot');
    fireEvent.click(screen.getAllByRole('button', {name:'Create Bot'})[0]);
    const editor = within(screen.getByRole('dialog'));
    fireEvent.click(editor.getByText('Templates & advanced settings'));
    fireEvent.change(editor.getByLabelText('Bot name'), { target: { value: 'Research' } });
    fireEvent.click(editor.getByText('Workspace & permissions'));
    expect(editor.getByText('Workspace & permissions')).toHaveAttribute('aria-pressed','true');
    fireEvent.click(editor.getByRole('checkbox',{name:'Autonomous mode'}));
    expect(editor.getByLabelText('Ask before action')).toBeChecked();
    expect(editor.getByLabelText('Automatic')).toBeDisabled();
    expect(editor.getAllByRole('radio')).toHaveLength(3);
    expect(editor.getByRole('checkbox',{name:'Autonomous mode'})).not.toBeChecked();
    expect(editor.queryByRole('searchbox')).toBeNull();
    await waitFor(() => expect(editor.getByText('Choose folder')).toBeEnabled());
    fireEvent.click(editor.getByText('Choose folder'));
    fireEvent.click(await editor.findByText('notes'));
    await editor.findByText('No subfolders');
    fireEvent.click(editor.getByText('Use this folder'));
    expect(editor.getByLabelText('Workspace')).toHaveTextContent('/project/notes');
    expect(editor.getByLabelText('Ask before action')).toBeChecked();
    fireEvent.click(editor.getByLabelText('Automatic'));
    fireEvent.click(editor.getByRole('button',{name:'Create Bot'}));
    expect(editor.getByText('Automatic')).toBeVisible();
    expect(editor.queryByText(/bash|agent:default|write/)).toBeNull();
    fireEvent.click(editor.getByRole('button',{name:'Confirm and save'}));
    await waitFor(() => expect(saved[0]).toMatchObject({
      workspace:'notes', approval_mode:'auto', tools:[], preapproved:[], allow_network:false,
    }));
  });
});

describe('Bot timeline and management', () => {
  it('separates visible updates, internal records, read cursors and read-only delegation exchanges', async () => {
    const child = task({ task_id: 'analysis', parent_task_id: 'task', target: 'acp:review', state: 'running' });
    const update = { ...message, type: 'task.progress' as const, visible: true,
      payload: { ...message.payload, text: 'I will check the figures.' } };
    const delegate = { ...message, seq: 2, type: 'task.delegate' as const, message_id: 'delegate',
      parent_task_id: 'task', task_id: 'analysis', to: child.target, visible: true,
      payload: { ...message.payload, text: 'Check figures' } };
    const internal = { ...update, seq: 3, task_id: 'analysis', message_id: 'progress', visible: false,
      payload: { ...message.payload, text: 'Checking input in background' } };
    const { sdk, commands } = setup({ tasks: [task(), child], messages: [update, delegate, internal] });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const log = within(await screen.findByRole('log'));
    expect(log.getByText('I will check the figures.')).toBeVisible();
    expect(log.queryByText('Checking input in background')).toBeNull();
    await waitFor(() => expect(commands).toContainEqual({
      task_id: '', action: 'read', text: 'bot:host', through_seq: 2,
    }));
    expect(commands.some(c => c.through_seq === 3)).toBe(false);
    fireEvent.click(log.getByRole('button', { name: /View exchange/ }));
    const chat = within(await screen.findByRole('region', { name: 'Collaboration transcript' }));
    expect(await chat.findByText('Checking input in background')).toBeVisible();
    expect(chat.getByText('Read-only')).toBeVisible();
    expect(chat.queryByRole('textbox')).toBeNull();
    fireEvent.click(chat.getByRole('button', { name: 'Back to conversation' }));
    expect(screen.queryByRole('region', { name: 'Collaboration transcript' })).toBeNull();
  });

  it('shows each outgoing message immediately, permits sending another before receipt and retries independently', async () => {
    const { sdk, sent } = setup({}, true);
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const draft = await screen.findByPlaceholderText('Send a message…');
    const send = screen.getByRole('button', { name: 'Send message' });
    fireEvent.change(draft, { target: { value: 'First' } });
    fireEvent.click(send);
    expect(within(screen.getByRole('log')).getByText('First')).toBeInTheDocument();
    fireEvent.change(draft, { target: { value: 'Second' } });
    fireEvent.click(send);
    await waitFor(() => expect(sent).toHaveLength(2));
    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(sent).toHaveLength(3));
    expect(sent[0]).toEqual(sent[2]);
    expect(sent[1].message_id).not.toBe(sent[0].message_id);
    expect(sent[1].text).toBe('Second');
  });

  it('describes the scope of each setup field and the private data excluded from introductions', async () => {
    const { sdk } = setup({bots: []});
    render(<BotWorkspace sdk={sdk} host={{}} />);
    await screen.findByText('Create your first Bot');
    fireEvent.click(screen.getAllByRole('button', {name:'Create Bot'})[0]);
    const editor = within(screen.getByRole('dialog'));
    fireEvent.click(editor.getByText('Templates & advanced settings'));
    expect(await editor.findByLabelText('Purpose')).toHaveAccessibleDescription(/suggest a role, skills and connections/);
    expect(editor.getByLabelText('Role')).toHaveAccessibleDescription(/introduces itself.*responsibilities/);
    expect(editor.getByLabelText('Behavior instructions')).toHaveAccessibleDescription(
      /handle tasks and review results.*Platform rules.*Agent and ACP connections require separate permission/);
    fireEvent.click(editor.getByText('Data analyst'));
    fireEvent.click(editor.getByText('Advanced'));
    expect(editor.getByLabelText('Introduce this Bot after creation')).toHaveAccessibleDescription(
      /purpose, role, behavior instructions and greeting.*excludes long-term memory and skill content/);
  });

  it('explains the scope of edits and immediate permission restrictions in Chinese', async () => {
    const original = localeRuntime.getSnapshot().active;
    const { sdk } = setup({});
    localeRuntime.setLocale('zh-CN');
    const view = render(<BotWorkspace sdk={sdk} host={{}} />);
    try {
      fireEvent.click(await screen.findByRole('button', {name:'Bot 设置'}));
      const editor = within(screen.getByRole('dialog'));
      expect(await editor.findByLabelText('用途')).toHaveAccessibleDescription(/建议角色、技能和连接/);
      expect(editor.getByLabelText('角色')).toHaveAccessibleDescription(/首次介绍.*职责/);
      expect(editor.getByLabelText('行为指令')).toHaveAccessibleDescription(
        /处理任务和验收结果.*平台规则.*单独授权.*新任务.*收紧权限立即生效/);
    } finally {
      view.unmount();
      localeRuntime.setLocale(original);
    }
  });

  it('keeps suggested permissions and memory out of a new Bot until explicitly granted', async () => {
    const { sdk, saved } = setup({ bots: [] });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    await screen.findByText('Create your first Bot');
    fireEvent.click(screen.getAllByRole('button', {name:'Create Bot'})[0]);
    const editor = within(screen.getByRole('dialog'));
    fireEvent.click(editor.getByText('Templates & advanced settings'));
    fireEvent.change(editor.getByLabelText('Purpose'), { target: { value: 'Review weekly figures' } });
    fireEvent.click(editor.getByRole('button', { name: 'Suggest setup' }));
    fireEvent.click(await editor.findByRole('button', { name: 'Apply suggestions' }));
    expect(editor.queryByText(/agent:default|bash/)).toBeNull();
    expect(editor.getByLabelText('Bot name')).toHaveValue('Analyst');
    expect(editor.getByLabelText('Role')).toHaveValue('Reviewer');
    fireEvent.click(editor.getByText('Workspace & permissions'));
    expect(editor.queryByText(/agent:default|bash/)).toBeNull();
    expect(editor.getByRole('checkbox',{name:'Autonomous mode'})).toBeChecked();
    fireEvent.click(editor.getByText('Advanced'));
    fireEvent.click(editor.getByLabelText('Mute notifications'));
    fireEvent.click(editor.getByRole('button', {name:'Create Bot'}));
    await waitFor(() => expect(saved[0]).toMatchObject({
      name: 'Analyst', description: 'Review weekly figures', role: 'Reviewer', skills: ['Compare rates'],
      muted: true, introduce: true, targets: [], tools: [], workspace: '', approval_mode: 'ask_before_action', preapproved: [], memory: '', allow_network: false,
    }));
    fireEvent.click(await screen.findByRole('button', {name:'Connections'}));
    const connections = within(screen.getByRole('dialog', {name:'Bot settings'}));
    expect(await connections.findByText('Suggested')).toBeVisible();
    expect(connections.getByRole('checkbox', {name:'agent:default'})).toBeChecked();
    expect(connections.getByRole('checkbox', {name:'agent:default'})).toBeDisabled();
    expect(connections.getByRole('checkbox', {name:'agent:custom'})).not.toBeChecked();
    expect(connections.queryByRole('radio')).toBeNull();
  });

  it('does not mark messages beyond the viewport or behind a modal as read', async () => {
    const observed = new Set<Element>();
    let show: ((row: Element) => void) | undefined;
    vi.stubGlobal('IntersectionObserver', class {
      constructor(callback: (records: Partial<IntersectionObserverEntry>[]) => void) {
        show = row => callback([{ isIntersecting: true, target: row }]);
      }
      observe(target: Element) { observed.add(target); }
      disconnect() { observed.clear(); }
    });
    try {
      const { sdk, commands } = setup({
        messages: [message, { ...message, seq: 11, message_id: 'later' }],
      });
      render(<BotWorkspace sdk={sdk} host={{}} />);
      await waitFor(() => expect(observed.size).toBe(2));
      expect(commands).toHaveLength(0);
      await act(async () => { show?.([...observed][0]); });
      expect(commands).toHaveLength(1);
      expect(commands[0].through_seq).toBe(1);
      fireEvent.click(screen.getByRole('button', { name: /^Routines/ }));
      await screen.findByRole('dialog');
      await act(async () => { show?.(document.getElementById('bot-event-later')!); });
      expect(commands).toHaveLength(1);
      fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', {name:'Close'}));
      await waitFor(() => expect(observed.size).toBe(2));
      await act(async () => { show?.([...observed][1]); });
      expect(commands.at(-1)?.through_seq).toBe(11);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('paginates the selected history without duplicating a live message, and excludes control replies from tasks', async () => {
    const rows: BotEnvelope[] = Array.from({length: 50}, (_, i) => ({
      ...message, message_id: 'row-' + i, seq: i + 2, payload: { ...message.payload, text: 'Response #' + i },
    }));
    const { sdk, fetch } = setup({
      tasks: [task({task_id: 'control', objective: 'Status request', control: true, state: 'completed'}),
        task({ state: 'running', objective: 'Work to keep' })],
      messages: [rows[49]],
    });
    const original = fetch.getMockImplementation()!;
    fetch.mockImplementation(async (path, init) => {
      if (path === '/history?conversation_id=bot%3Ahost') return rows;
      if (path === '/history?conversation_id=bot%3Ahost&before=2') return [message];
      return original(path, init);
    });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Show earlier messages' }));
    const chat = within(screen.getByRole('log'));
    await chat.findByText('Reviewed');
    expect(chat.getAllByText('Response #49')).toHaveLength(1);
    fireEvent.click(screen.getByRole('button', { name: /^Tasks/ }));
    const pane = within(screen.getByRole('complementary'));
    expect(pane.queryByText('Status request')).toBeNull();
    expect(pane.getByText('Work to keep')).toBeVisible();
  });

  it('distinguishes cancellation requests from confirmations and avoids a second cancel action', async () => {
    const { sdk } = setup({
      tasks: [task({state: 'cancelling'})],
      messages: [{ ...message, visible: true, type: 'task.cancel' }],
    });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const log = within(await screen.findByRole('log'));
    expect(log.getByText('Cancellation requested. Awaiting confirmation.')).toBeVisible();
    expect(log.queryByText('Cancelled')).toBeNull();
    expect(log.queryByRole('button', { name: 'Cancelling' })).toBeNull();
    fireEvent.click(within(screen.getByRole('complementary')).getByText('Review'));
    await screen.findByText('Task details');
    expect(screen.queryByText('Cancel task')).toBeNull();
  });

  it('does not restore an older failed draft after a later turn', async () => {
    const { sdk, fetch } = setup({});
    const original = fetch.getMockImplementation()!;
    let rejectFirst!: (e: Error) => void;
    const first = new Promise<never>((_, reject) => { rejectFirst = reject; });
    let sent = 0;
    fetch.mockImplementation(async (path, init) => {
      if (path === '/messages' && sent++ === 0) return first;
      return original(path, init);
    });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const draft = await screen.findByPlaceholderText('Send a message…');
    const send = screen.getByRole('button', { name: 'Send message' });
    fireEvent.change(draft, { target: { value: 'First' } });
    fireEvent.click(send);
    expect(draft).toHaveValue('');
    fireEvent.change(draft, { target: { value: 'Second' } });
    fireEvent.click(send);
    await waitFor(() => expect(sent).toBe(2));
    await act(async () => rejectFirst(new Error('Old request interrupted')));
    expect(await screen.findByRole('alert')).toHaveTextContent('No acknowledgement');
    expect(draft).toHaveValue('');
  });

  it('renders one receipt for a direct delegated result without leaking internal text or advancing read through it', async () => {
    const internal: BotEnvelope = {
      ...message, from:'acp:review', to:'bot:host', visible:false, audience:'agent',
      task_id:'analysis', parent_task_id:'task', message_id:'reply', seq:2,
      payload:{text:'Internal calculation note',objective:'',deliverables:['Internal calculation note']},
    };
    const { sdk, commands } = setup({
      tasks: [task(), task({task_id:'analysis', parent_task_id:'task', target:'acp:review', state:'completed'})],
      messages: [message, internal, {...internal, message_id:'replay', seq:3}],
    });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const log = within(await screen.findByRole('log'));
    expect(log.queryByText('Internal calculation note')).toBeNull();
    const receipt = log.getByRole('button', { name:/Result from acp:review/ });
    await waitFor(() => expect(commands.map(c => c.through_seq)).toEqual([1]));
    fireEvent.click(receipt);
    const view = within(await screen.findByRole('region', {name: 'Collaboration transcript'}));
    expect(view.getByText('Read-only')).toBeVisible();
    expect(view.getAllByText('Internal calculation note')[0]).toBeVisible();
  });
});

describe('Bot operation recovery', () => {
  it('requires an explicit outcome and evidence and fences a manual resolution', async () => {
    const { sdk, commands } = setup({
      tasks:[task({revision:33,state:'unknown',target:'acp:checker',result:'No response'})],
    });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const button = await screen.findByRole('button', {name:'Confirm outcome'});
    fireEvent.change(screen.getByPlaceholderText('Evidence'), {target:{value:'未执行'}});
    expect(button).toBeDisabled();
    fireEvent.click(screen.getByRole('radio', {name:'Confirmed not executed'}));
    fireEvent.click(button);
    await waitFor(() => expect(commands).toContainEqual({
      action:'resolve',operation_id:expect.any(String),expected_revision:33,task_id:'task',outcome:'not_executed',text:'未执行',
    }));
  });

  it('recovers acknowledged requests by operation ID without issuing another POST', async () => {
    const { sdk, sent, fetch } = setup({}, true);
    const original = fetch.getMockImplementation()!;
    fetch.mockImplementation(async (path, init) => {
      if (path.startsWith('/operations/')) return {
        operation_id:sent[0].message_id, message_id:sent[0].message_id,
        session_id:'bot:host', task_id:'t', status:'running',
      };
      return original(path,init);
    });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    fireEvent.change(await screen.findByPlaceholderText('Send a message…'), {target:{value:'One request'}});
    fireEvent.click(screen.getByRole('button', {name:'Send message'}));
    await waitFor(() => expect(fetch.mock.calls.some(([path]) => path === '/operations/' + sent[0]?.message_id)).toBe(true));
    await waitFor(() => expect(screen.queryByText('Checking delivery…')).toBeNull());
    expect(screen.queryByText('Delivered')).toBeNull();
    expect(sent).toHaveLength(1);
    expect(fetch.mock.calls.some(([path]) => path === '/operations/' + sent[0].message_id)).toBe(true);
    expect(screen.queryByRole('button', {name:'Retry'})).toBeNull();
  });

  it('withholds resend while an acknowledgement cannot be checked', async () => {
    const { sdk, sent, fetch } = setup({}, true);
    const original = fetch.getMockImplementation()!;
    let lookupStarted!: () => void;
    const firstLookup = new Promise<void>(resolve => { lookupStarted = resolve; });
    const lookups: string[] = [];
    fetch.mockImplementation(async (path, init) => {
      if (path.startsWith('/operations/')) {
        lookups.push(path);
        lookupStarted();
        throw new Error('private response data');
      }
      return original(path,init);
    });
    render(<BotWorkspace sdk={sdk} host={{}} />);
    fireEvent.change(await screen.findByPlaceholderText('Send a message…'), {target:{value:'One request'}});
    // The outbox persists the message before transport. Wait for the actual
    // receipt lookup before querying the rendered recovery action.
    await act(async () => {
      fireEvent.click(screen.getByRole('button', {name:'Send message'}));
      await firstLookup;
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('button',{name:'Check delivery'}));
    });
    expect(lookups).toHaveLength(2);
    expect(lookups[1]).toBe(lookups[0]);
    expect(await screen.findByText(/Delivery unknown/)).toBeVisible();
    expect(sent).toHaveLength(1);
    expect(screen.queryByText(/private response data/)).toBeNull();
    expect(screen.queryByRole('button', {name:'Retry'})).toBeNull();
  });

  it('offers network diagnostics through the global network settings view', async () => {
    const { sdk } = setup({
      tasks:[task({state:'failed',failure:{domain:'model',code:'SSRF_DENIED',severity:'error',effect:'none',diagnostic_id:'diag1',actions:['open_settings']}})],
      messages:[{...message,type:'task.failed',payload:{...message.payload,text:'internal diagnostic'}}],
    });
    const open=vi.fn();
    render(<BotWorkspace sdk={sdk} host={{onOpenSettings:open}} />);
    fireEvent.click(await screen.findByRole('button',{name:'Check network settings'}));
    expect(open).toHaveBeenCalledWith('network');
    expect(screen.queryByText('internal diagnostic')).toBeNull();
  });
});

describe('Bot recovery scopes', () => {
  it('archives each sent draft atomically and keeps identical messages distinct', async () => {
    const { sdk, sent } = setup({});
    const store = recoveryStore('scope-duplicate', 'agistack.bot', 'bot:host');
    render(<RecoveryProvider owner="scope-duplicate">
      <BotWorkspace sdk={sdk} host={{}} />
    </RecoveryProvider>);
    const draft = await screen.findByPlaceholderText('Send a message…');
    const send = screen.getByRole('button', { name: 'Send message' });
    for (let i = 1; i <= 2; i++) {
      fireEvent.change(draft, {target: {value:'Same request'}});
      fireEvent.click(send);
      await waitFor(() => expect(sent).toHaveLength(i));
    }
    expect(sent[0].message_id).not.toBe(sent[1].message_id);
    expect(await store.load()).toEqual({draft:'', operations:[]});
  });

  it('checks a restored operation without replay and isolates drafts when the account changes', async () => {
    const { sdk, fetch, sent } = setup({});
    const store = recoveryStore('scope-first', 'agistack.bot', 'bot:host');
    const second = recoveryStore('scope-second', 'agistack.bot', 'bot:host');
    await store.remember({id:'restored', kind:'message', text:'Waiting for receipt'});
    await store.saveDraft('Unsent private draft');
    await second.saveDraft('Second account draft');
    const mount = (owner: string) => <RecoveryProvider key={owner} owner={owner}>
      <BotWorkspace sdk={sdk} host={{}} />
    </RecoveryProvider>;
    const { rerender, unmount } = render(mount('scope-first'));
    await screen.findByDisplayValue('Unsent private draft');
    await screen.findByRole('button', {name: 'Retry'});
    expect(fetch.mock.calls.some(([path]) => path === '/operations/restored')).toBe(true);
    expect(sent).toEqual([]);
    rerender(mount('scope-second'));
    await screen.findByDisplayValue('Second account draft');
    expect(screen.getByRole('button', {name:'Bot settings'})).toBeVisible();
    expect(screen.queryByDisplayValue('Unsent private draft')).toBeNull();
    expect(screen.queryByText('Waiting for receipt')).toBeNull();
    expect(sent).toEqual([]);
    unmount();
    await store.forget('restored');
    await store.saveDraft('');
    await second.saveDraft('');
  });
});

describe('Bot memory consent', () => {
  it('keeps a private selection in the composer and blocks both send paths while a Bot is mentioned', async () => {
    const { sdk, sent } = setup({bots: [
      {...bot, targets: ['bot:review']},
      {...bot, id: 'review', name: 'Reviewer'},
    ]});
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const draft = await screen.findByPlaceholderText('Send a message or @ a Bot…') as HTMLTextAreaElement;
    const text = 'Short titles. @Reviewer';
    fireEvent.change(draft, {target: {value:text}});
    draft.setSelectionRange(0, 12);
    fireEvent.click(screen.getByRole('button', {name:'Mention or reply'}));
    fireEvent.click(screen.getByRole('button', {name:'Remember selected text privately'}));
    expect(screen.getByRole('alert')).toHaveTextContent('Send private memories separately from @mentions.');
    const send = screen.getByRole('button', {name:'Send message'});
    expect(send).toBeDisabled();
    fireEvent.click(send);
    fireEvent.keyDown(draft, {key: 'Enter'});
    expect(draft).toHaveValue(text);
    expect(screen.getByText('Remember on send · Short titles')).toBeVisible();
    expect(sent).toEqual([]);
    fireEvent.click(screen.getByRole('button', {name:'Remove memory selection'}));
    expect(screen.queryByRole('alert')).toBeNull();
    expect(send).toBeEnabled();
    fireEvent.click(send);
    await waitFor(() => expect(sent).toHaveLength(1));
    expect(sent[0].mentions).toEqual(['review']);
    expect(sent[0].remember).toBeUndefined();
  });

  it('sends only the selected excerpt, then clears consent on a draft edit', async () => {
    const { sdk, sent } = setup({});
    render(<BotWorkspace sdk={sdk} host={{}} />);
    const draft = await screen.findByPlaceholderText('Send a message…') as HTMLTextAreaElement;
    const select = () => {
      fireEvent.change(draft, {target: {value:'Short titles. Order 42.'}});
      draft.setSelectionRange(0,12);
      fireEvent.click(screen.getByRole('button', {name:'Mention or reply'}));
      fireEvent.click(screen.getByRole('button', {name:'Remember selected text privately'}));
    };
    select();
    expect(screen.getByText('Remember on send · Short titles')).toBeVisible();
    fireEvent.click(screen.getByRole('button',{name:'Send message'}));
    await waitFor(() => expect(sent[0]?.remember).toBe('Short titles'));
    select();
    fireEvent.change(draft, {target: {value:'Only this turn.'}});
    expect(screen.queryByText('Remember on send · Short titles')).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'Send message'}));
    await waitFor(() => expect(sent).toHaveLength(2));
    expect(sent[1].remember).toBeUndefined();
  });
});

describe('Account task center', () => {
  it('previews a formatted outcome on the next page and opens its full result', async () => {
    const {sdk}=setup({tasks:Array.from({length:6},(_,index)=>task({
      state:'completed',task_id:'closed-'+index,root_task_id:'closed-'+index,
      objective:'Result '+index,updated_at:100-index,
      result:index===5 ? 'Registration **14%**\n\n175 / 1250' : '',
    }))});
    render(<BotWorkspace sdk={sdk} host={{}}/>);
    fireEvent.click(await screen.findByRole('button',{name:'Task center'}));
    const center=within(screen.getByRole('region',{name:'Task center'}));
    await center.findByText('Result 0');
    expect(center.queryByText('Result 5')).toBeNull();
    fireEvent.click(center.getByRole('button',{name:'Show more'}));
    expect(center.getByText('Result 5')).toBeVisible();
    expect(center.getByText('Registration 14%')).toBeVisible();
    expect(center.queryByText(/175 \/ 1250/)).toBeNull();
    fireEvent.click(center.getByText('Result 5'));
    expect(await center.findByText('175 / 1250')).toBeVisible();
  });

  it('shows recent milestones without publishing raw payloads and restores the active tab on Escape', async () => {
    const {sdk}=setup({tasks:[task({state:'running'})],messages:[
      {...message,type:'task.accepted',audience:'activity'},
      {...message,message_id:'internal',seq:2,type:'task.progress',audience:'agent',visible:false,
        payload:{...message.payload,text:'Private assignment transcript'}},
      {...message,message_id:'progress',seq:3,type:'task.progress',audience:'activity',visible:false},
    ]});
    render(<BotWorkspace sdk={sdk} host={{}}/>);
    fireEvent.click(await screen.findByRole('button',{name:'Task center'}));
    const center=within(screen.getByRole('region',{name:'Task center'}));
    fireEvent.click(await center.findByText('Review'));
    const timeline=within(center.getByRole('list',{name:'Recent activity'}));
    expect(timeline.getAllByRole('listitem')).toHaveLength(2);
    expect(timeline.getByText('Accepted')).toBeVisible();
    expect(timeline.getByText('Progress')).toBeVisible();
    expect(center.queryByText('Private assignment transcript')).toBeNull();
    fireEvent.keyDown(document.activeElement!,{key:'Escape'});
    expect(center.getByRole('button',{name:'Activity'})).toHaveFocus();
  });

  it('keeps activity reads separate from chat, preserves the draft and opens the originating conversation', async () => {
    const source = task({task_id:'other', root_task_id:'other', bot_id:'research', target:'bot:research',
      conversation_id:'bot:research', state:'waiting_input', revision:7, objective:'Check the portal', workspace:'/src/portal'});
    const {sdk,commands,fetch} = setup({activity_reads:{}, tasks:[source],
      bots:[bot,{...bot,id:'research',name:'Research'}]});
    render(<BotWorkspace sdk={sdk} host={{}}/>);
    const draft = await screen.findByRole('textbox');
    fireEvent.change(draft,{target:{value:'My local draft'}});
    expect(screen.queryByText('Check the portal')).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'Task center'}));
    const center = within(await screen.findByRole('region',{name:'Task center'}));
    expect(center.getByText('Check the portal')).toBeVisible();
    expect(center.getByText(/portal/, {selector:'small'})).toBeVisible();
    fireEvent.click(center.getByRole('button',{name:'Mark as read'}));
    await waitFor(() => expect(commands).toEqual([{action:'read_activity',task_id:'other',expected_revision:7}]));
    fireEvent.click(center.getByText('Check the portal'));
    await act(async () => fireEvent.click(center.getByRole('button',{name:'View in chat'})));
    expect(screen.getByRole('button',{name:'Research'})).toHaveAttribute('aria-current','true');
    await act(async () => fireEvent.click(screen.getByRole('button',{name:'Assistant'})));
    expect(screen.getByRole('textbox')).toHaveValue('My local draft');
    expect(fetch.mock.calls.filter(([path]) => path === '/messages')).toHaveLength(0);
  });

  it('routes a follow-up to the owning Bot and only presents one root for a delegation', async () => {
    const source = task({task_id:'other',root_task_id:'other',bot_id:'research',target:'bot:research',
      conversation_id:'bot:research',state:'waiting_children',objective:'Review portal'});
    const {sdk,sent} = setup({tasks:[source,{...source,parent_task_id:'other',task_id:'child',target:'bot:host',
      bot_id:'host',state:'running',objective:'Inspect interface'}], bots:[bot,{...bot,id:'research',name:'Research'}]});
    render(<BotWorkspace sdk={sdk} host={{}}/>);
    fireEvent.click(await screen.findByRole('button',{name:'Task center'}));
    const center = within(await screen.findByRole('region',{name:'Task center'}));
    expect(await center.findAllByText('Review portal')).toHaveLength(1);
    fireEvent.click(center.getByText('Review portal'));
    fireEvent.click(center.getByRole('button',{name:'Follow up'}));
    const input = await screen.findByRole('textbox');
    fireEvent.change(input,{target:{value:'Update docs too'}});
    fireEvent.click(screen.getByRole('button',{name:'Send message'}));
    await waitFor(() => expect(sent[0]).toMatchObject({conversation_id:'bot:research',reply_to:'other'}));
  });
});

it('shows the current mode in Manage and gives copies the same defaults as new Bots', async () => {
  const {sdk,saved}=setup({bots:[{...bot,workspace:'legacy',memory:'Private note'},
    {...draftBot(),id:'research',name:'Research'}]});
  render(<BotWorkspace sdk={sdk} host={{}}/>);
  fireEvent.click(await screen.findByRole('button',{name:'Manage Bots and groups'}));
  const manager=within(screen.getByRole('dialog'));
  expect(manager.getByRole('button',{name:/Research.*Autonomous mode/})).toBeVisible();
  fireEvent.click(manager.getByRole('button',{name:/Assistant.*Custom permissions/}));
  fireEvent.click(screen.getByRole('button',{name:'Duplicate'}));
  const editor=within(screen.getByRole('dialog'));
  expect(editor.getByRole('checkbox',{name:'Autonomous mode'})).toBeChecked();
  fireEvent.click(editor.getByRole('button',{name:'Create Bot'}));
  await waitFor(()=>expect(saved[0]).toMatchObject({name:'Assistant copy',autonomous:true,
    workspace:'',memory:'',tools:[],targets:[],acp_grants:[]}));
});

it('discovers active peers dynamically without adding self, disabled or archived Bots or granting external agents', async () => {
  const {sdk,sent} = setup({bots:[
    {...bot, autonomous:true,targets:[]},
    {...bot,id:'author',name:'Writer'},
    {...bot,id:'stopped',name:'Unavailable',disabled:true},
    {...bot,id:'old',name:'Archived',archived:true},
  ]});
  render(<BotWorkspace sdk={sdk} host={{}}/>);
  fireEvent.click(await screen.findByRole('button',{name:'Connections'}));
  const editor = within(screen.getByRole('dialog'));
  expect(await editor.findByRole('checkbox',{name:'Writer'})).toBeChecked();
  expect(editor.getByRole('checkbox',{name:'Writer'})).toBeDisabled();
  expect(editor.queryByRole('checkbox',{name:/Unavailable|Archived|Assistant/})).toBeNull();
  expect(await editor.findByRole('checkbox',{name:'agent:default'})).toBeChecked();
  expect(editor.getByRole('checkbox',{name:'agent:default'})).toBeDisabled();
  expect(editor.getByRole('checkbox',{name:'agent:custom'})).not.toBeChecked();
  fireEvent.click(editor.getByRole('button',{name:'Cancel'}));
  fireEvent.change(screen.getByRole('textbox'),{target:{value:'@Writer revise the outline'}});
  fireEvent.click(screen.getByRole('button',{name:'Send message'}));
  await waitFor(() => expect(sent[0]).toMatchObject({conversation_id:'bot:host',mentions:['author']}));
});
