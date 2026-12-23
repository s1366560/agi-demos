import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { RecoveryStore } from '@agistack/plugin-ui-sdk';
import type { BotBoardTask } from '@agistack/bot-contracts/generated/BotBoardTask';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotGroupGoal } from '@agistack/bot-contracts/generated/BotGroupGoal';
import type { BotGroupTodo } from '@agistack/bot-contracts/generated/BotGroupTodo';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

import BotWorkspace from './BotWorkspace';
import { draftBot, useBotClient, type BotClient } from './client';
import { DetailsDrawer } from './DetailsDrawer';
import { RoomEditor } from './Editors';
import { HeaderIsland } from './HeaderIsland';
import { task } from './fixtures';
import { RecoveryProvider } from './recovery';
import { groupRequests } from './requests';

afterEach(() => {
  cleanup();
});

function makeBot(overrides: Partial<BotDefinition> = {}): BotDefinition {
  return {
    ...draftBot(),
    id: 'alpha',
    version: 2,
    name: 'Alpha',
    role: 'Staff Engineer',
    instructions: 'Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6\nLine 7',
    workspace: '/repo/app',
    autonomous: false,
    approval_mode: 'ask_before_action',
    provider: 'openai',
    model: 'gpt-5',
    ...overrides,
  };
}

function makeRoom(overrides: Partial<BotRoom> = {}): BotRoom {
  return {
    id: 'eng',
    name: 'Engineering',
    host_id: 'alpha',
    members: ['alpha', 'beta'],
    version: 3,
    archived: false,
    mode: 'admin_first',
    notice: 'Ship carefully',
    ...overrides,
  };
}

function makeGoal(overrides: Partial<BotGroupGoal> = {}): BotGroupGoal {
  return {
    id: 'goal-1',
    title: 'Ship release',
    objective: 'Finish QA and cut release tag',
    acceptance: 'All suites green',
    constraints: ['No regressions'],
    status: 'active',
    waiting_user: false,
    current_stage: 0,
    stages: [
      { title: 'Verify', acceptance: 'CI green', status: 'active', tasks: [] },
      { title: 'Publish', acceptance: 'Tag pushed', status: 'pending', tasks: [] },
    ],
    created_at: 1000,
    updated_at: 1000,
    ...overrides,
  };
}

function makeClient(overrides: Partial<BotClient> = {}): BotClient {
  return {
    notices: { mount: vi.fn(() => () => {}), visible: vi.fn(), sync: vi.fn(), snapshot: vi.fn(), viewed: vi.fn() } as unknown as BotClient['notices'],
    checkControls: vi.fn(),
    unchecked: 0,
    missing: false,
    setMissing: vi.fn(),
    getLocale: vi.fn(() => 'en'),
    memoryUpdatedAt: 0,
    page: vi.fn(async () => []),
    data: null,
    syncing: false,
    offline: '',
    error: '',
    setError: vi.fn(),
    refresh: vi.fn(async () => null),
    control: vi.fn(async () => true),
    operation: vi.fn(),
    reconnected: 0,
    memories: vi.fn(async () => []),
    memoriesByScope: vi.fn(async () => []),
    memoryJournal: vi.fn(async () => []),
    undoMemory: vi.fn(),
    searchMessages: vi.fn(async () => []),
    listSideChats: vi.fn(async () => []),
    askSideChat: vi.fn(),
    deleteSideChat: vi.fn(async () => ({ ok: true })),
    newPart: vi.fn(async () => ({ ok: true })),
    usageReport: vi.fn(),
    batchModels: vi.fn(),
    controlMemory: vi.fn(),
    directories: vi.fn(async () => ({ path: '.', parent: null, directories: ['notes'] })),
    capabilities: vi.fn(async () => ({ root: '/project', system_folders: false, tools: [], targets: [], models: [] })),
    suggest: vi.fn(),
    bootstrap: vi.fn(),
    saveSections: vi.fn(async () => []),
    releasePrivacy: vi.fn(async () => []),
    saveBot: vi.fn(async (bot: BotDefinition) => ({ ...bot, version: bot.version + 1 })),
    saveRoom: vi.fn(async (room: BotRoom) => ({ ...room, version: room.version + 1 })),
    stopRoom: vi.fn(async () => ({ ok: true, stopped: 1 })),
    mutateRoomTodos: vi.fn(async () => []),
    mutateRoomBoardTask: vi.fn(async () => []),
    mutateRoomGoal: vi.fn(async () => null),
    acpFiles: vi.fn(async () => []),
    previewAcp: vi.fn(),
    send: vi.fn(),
    ...overrides,
  } as BotClient;
}

function emptyRecovery(): (scope: string) => RecoveryStore {
  return () => ({
    load: async () => ({ draft: '', operations: [] }),
    remember: async () => true,
    forget: async () => true,
    saveDraft: async () => {},
    onForget: () => () => {},
  });
}

describe('DetailsDrawer & BotDetails', () => {
  it('allows inline rename, role, and instructions editing with IME-safe Enter/Escape, folds instructions, opens full BotEditor, triggers Memory/Routines callbacks, and renders sideChatSlot', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const fetchSpy = vi.spyOn(sdk.routes, 'fetch');
    const bot = makeBot();
    const saveBot = vi.fn(async (next: BotDefinition) => ({ ...next, version: next.version + 1 }));
    const client = makeClient({ saveBot });
    const onOpenEditor = vi.fn();
    const onOpenMemoryModal = vi.fn();
    const onOpenRoutines = vi.fn();
    const onChangeMode = vi.fn();
    const onClose = vi.fn();
    const parentEscape = vi.fn();
    const data: BotSnapshot = { revision: 1, bots: [bot], rooms: [], tasks: [], messages: [] };

    const { rerender } = render(
      <div onKeyDown={(e) => { if (e.key === 'Escape') parentEscape(); }}>
        <DetailsDrawer
          sdk={sdk}
          conversation="bot:alpha"
          client={client}
          data={data}
          bot={bot}
          members={[]}
          tasks={[]}
          messages={[]}
          groups={[]}
          mode="details"
          detail=""
          onChangeMode={onChangeMode}
          onSetDetail={vi.fn()}
          onOpenEditor={onOpenEditor}
          onOpenMemoryModal={onOpenMemoryModal}
          onOpenRoutines={onOpenRoutines}
          onReply={vi.fn()}
          onExchange={vi.fn()}
          onJumpToMessage={vi.fn()}
          onClose={onClose}
          sideChatSlot={<div data-testid="side-chat-slot">Private side chat content</div>}
        />
      </div>,
    );

    // Zero mount fetches to usage/capabilities/memories/side/routines
    expect(fetchSpy).not.toHaveBeenCalled();

    // Details is the first tab and active by default; Bot has all 5 tabs
    const tabButtons = screen.getAllByRole('button').filter((el) => el.hasAttribute('aria-pressed'));
    expect(tabButtons.map((el) => el.textContent?.trim())).toEqual([
      'Details',
      'Activity',
      'Tasks',
      'Library',
      'Side Chat',
    ]);
    expect(tabButtons[0]).toHaveAttribute('aria-pressed', 'true');

    // Inline rename: Escape cancels without propagating to parent drawer
    fireEvent.click(screen.getByRole('button', { name: /Rename Alpha/ }));
    const nameInput = screen.getByLabelText('Bot name');
    fireEvent.change(nameInput, { target: { value: 'Temp Name' } });
    // IME composition Enter must be ignored
    fireEvent.keyDown(nameInput, { key: 'Enter', isComposing: true });
    expect(saveBot).not.toHaveBeenCalled();
    // Escape during IME must be ignored (does not close inline edit)
    fireEvent.keyDown(nameInput, { key: 'Escape', isComposing: true });
    expect(screen.getByLabelText('Bot name')).toHaveValue('Temp Name');
    // Real Escape cancels inline edit and does NOT propagate to parent
    parentEscape.mockClear();
    fireEvent.keyDown(nameInput, { key: 'Escape' });
    expect(screen.queryByLabelText('Bot name')).toBeNull();
    expect(parentEscape).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();

    // Inline rename: Enter saves via client.saveBot
    fireEvent.click(screen.getByRole('button', { name: /Rename Alpha/ }));
    const nameInput2 = screen.getByLabelText('Bot name');
    fireEvent.change(nameInput2, { target: { value: 'Alpha Prime' } });
    fireEvent.keyDown(nameInput2, { key: 'Enter' });
    await waitFor(() => expect(saveBot).toHaveBeenCalledWith(expect.objectContaining({ id: 'alpha', name: 'Alpha Prime' })));

    // Inline role edit
    fireEvent.click(screen.getByRole('button', { name: /Edit role/ }));
    const roleInput = screen.getByLabelText('Role');
    fireEvent.change(roleInput, { target: { value: 'Principal Engineer' } });
    fireEvent.keyDown(roleInput, { key: 'Enter' });
    await waitFor(() => expect(saveBot).toHaveBeenCalledWith(expect.objectContaining({ id: 'alpha', role: 'Principal Engineer' })));

    // 5-line instructions fold + Show more / Show less toggle
    const showMoreBtn = screen.getByRole('button', { name: 'Show more' });
    expect(showMoreBtn).toBeVisible();
    fireEvent.click(showMoreBtn);
    expect(screen.getByRole('button', { name: 'Show less' })).toBeVisible();

    // Inline instructions edit + save
    fireEvent.click(screen.getByRole('button', { name: 'Edit instructions' }));
    const instrInput = screen.getByLabelText('Behavior instructions');
    fireEvent.change(instrInput, { target: { value: 'Always verify with tests.' } });
    fireEvent.keyDown(instrInput, { key: 'Enter', ctrlKey: true });
    await waitFor(() =>
      expect(saveBot).toHaveBeenCalledWith(expect.objectContaining({ id: 'alpha', instructions: 'Always verify with tests.' })),
    );

    // Gear button opens full BotEditor
    fireEvent.click(screen.getByRole('button', { name: 'Full settings' }));
    expect(onOpenEditor).toHaveBeenCalledOnce();

    // Memory & Routines rows trigger callbacks
    fireEvent.click(screen.getByRole('button', { name: /Memory/ }));
    expect(onOpenMemoryModal).toHaveBeenCalledOnce();
    fireEvent.click(screen.getByRole('button', { name: /^Routines/ }));
    expect(onOpenRoutines).toHaveBeenCalledOnce();

    // Switch to Side Chat tab renders sideChatSlot
    fireEvent.click(screen.getByRole('button', { name: 'Side Chat' }));
    expect(onChangeMode).toHaveBeenCalledWith('side');

    rerender(
      <DetailsDrawer
        sdk={sdk}
        conversation="bot:alpha"
        client={client}
        data={data}
        bot={bot}
        members={[]}
        tasks={[]}
        messages={[]}
        groups={[]}
        mode="side"
        detail=""
        onChangeMode={onChangeMode}
        onSetDetail={vi.fn()}
        onOpenEditor={onOpenEditor}
        onOpenMemoryModal={onOpenMemoryModal}
        onOpenRoutines={onOpenRoutines}
        onReply={vi.fn()}
        onExchange={vi.fn()}
        onJumpToMessage={vi.fn()}
        onClose={onClose}
        sideChatSlot={<div data-testid="side-chat-slot">Private side chat content</div>}
      />,
    );
    expect(screen.getByTestId('side-chat-slot')).toHaveTextContent('Private side chat content');
  });

  it('reports inline saveBot errors via client.setError instead of rejecting unhandled', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const bot = makeBot();
    const setError = vi.fn();
    const saveBot = vi.fn(async () => {
      throw { status: 409 };
    });
    const client = makeClient({ saveBot, setError });
    const data: BotSnapshot = { revision: 1, bots: [bot], rooms: [], tasks: [], messages: [] };

    render(
      <DetailsDrawer
        sdk={sdk}
        conversation="bot:alpha"
        client={client}
        data={data}
        bot={bot}
        members={[]}
        tasks={[]}
        messages={[]}
        groups={[]}
        mode="details"
        detail=""
        onChangeMode={vi.fn()}
        onSetDetail={vi.fn()}
        onOpenEditor={vi.fn()}
        onReply={vi.fn()}
        onExchange={vi.fn()}
        onJumpToMessage={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Rename Alpha/ }));
    const input = screen.getByLabelText('Bot name');
    fireEvent.change(input, { target: { value: 'Conflict Name' } });
    fireEvent.keyDown(input, { key: 'Enter' });

    await waitFor(() => expect(setError).toHaveBeenCalled());
  });
});

describe('DetailsDrawer & GroupDetails', () => {
  it('manages GroupTodos add/check/remove/clear, GroupTaskBoard user note/cancel/history, Members stop & Stop all, Goal Show/Set, and inline notice edit', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const beta = makeBot({ id: 'beta', name: 'Beta' });
    const todos: BotGroupTodo[] = [
      { id: 'td-done', text: 'Run linter', done: true, created_by: 'user', created_at: 1, done_by: 'user', done_at: 2 },
      { id: 'td-open', text: 'Write release notes', done: false, created_by: 'user', created_at: 2 },
    ];
    const boardTasks: BotBoardTask[] = [
      { id: 'bt-1', member_id: 'beta', objective: 'Benchmark API', status: 'active', progress: 'Halfway', result: '', created_at: 10, updated_at: 11 },
      { id: 'bt-old', member_id: 'alpha', objective: 'Setup CI', status: 'done', progress: '', result: 'Merged', created_at: 1, updated_at: 5 },
    ];
    const room = makeRoom({ todos, board_tasks: boardTasks, goal: makeGoal() });
    const activeTask: BotTask = task({
      task_id: 't-beta',
      root_task_id: 't-beta',
      conversation_id: 'room:eng',
      bot_id: 'beta',
      target: 'bot:beta',
      state: 'running',
      objective: 'Benchmark API',
      progress: 'Running suite',
    });

    const saveRoom = vi.fn(async (next: BotRoom) => ({ ...next, version: next.version + 1 }));
    const mutateRoomTodos = vi.fn(async () => todos);
    const mutateRoomBoardTask = vi.fn(async () => boardTasks);
    const mutateRoomGoal = vi.fn(async () => null);
    const stopRoom = vi.fn(async () => ({ ok: true, stopped: 1 }));
    const onShowGoal = vi.fn();
    const onOpenMemoryModal = vi.fn();

    const client = makeClient({ saveRoom, mutateRoomTodos, mutateRoomBoardTask, mutateRoomGoal, stopRoom });
    const data: BotSnapshot = {
      revision: 1,
      bots: [alpha, beta],
      rooms: [room],
      tasks: [activeTask],
      messages: [],
    };

    const { rerender } = render(
      <DetailsDrawer
        sdk={sdk}
        conversation="room:eng"
        client={client}
        data={data}
        bot={alpha}
        room={room}
        members={[alpha, beta]}
        tasks={[activeTask]}
        messages={[]}
        groups={groupRequests([activeTask])}
        mode="details"
        detail=""
        onChangeMode={vi.fn()}
        onSetDetail={vi.fn()}
        onOpenEditor={vi.fn()}
        onOpenMemoryModal={onOpenMemoryModal}
        onShowGoal={onShowGoal}
        onReply={vi.fn()}
        onExchange={vi.fn()}
        onJumpToMessage={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    // Group exposes only Details | Activity | Tasks tabs
    const tabButtons = screen.getAllByRole('button').filter((el) => el.hasAttribute('aria-pressed') && ['Details', 'Activity', 'Tasks', 'Library', 'Side Chat'].includes(el.textContent?.replace(/\d+$/, '').trim() ?? ''));
    expect(tabButtons.map((el) => el.textContent?.replace(/\d+$/, '').trim())).toEqual(['Details', 'Activity', 'Tasks']);

    // Inline notice edit
    fireEvent.click(screen.getByRole('button', { name: 'Edit notice' }));
    const noticeArea = screen.getByLabelText('Group notice');
    fireEvent.change(noticeArea, { target: { value: 'Freeze main branch at 5pm' } });
    fireEvent.keyDown(noticeArea, { key: 'Enter', ctrlKey: true });
    await waitFor(() =>
      expect(saveRoom).toHaveBeenCalledWith(expect.objectContaining({ id: 'eng', notice: 'Freeze main branch at 5pm' })),
    );

    // GroupTodos: unchecked item renders before checked item
    const todoList = screen.getByRole('list', { name: 'Group todos' });
    const todoItems = within(todoList).getAllByRole('listitem');
    expect(todoItems[0]).toHaveTextContent('Write release notes');
    expect(todoItems[1]).toHaveTextContent('Run linter');

    // Add todo (click Add button to reveal inline input)
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));
    const addTodoInput = screen.getByPlaceholderText('Add a todo…');
    fireEvent.change(addTodoInput, { target: { value: 'Verify changelog' } });
    fireEvent.keyDown(addTodoInput, { key: 'Enter' });
    await waitFor(() =>
      expect(mutateRoomTodos).toHaveBeenCalledWith({ room_id: 'eng', action: 'add', text: 'Verify changelog' }),
    );

    // Check todo
    fireEvent.click(within(todoItems[0]).getByRole('checkbox'));
    await waitFor(() =>
      expect(mutateRoomTodos).toHaveBeenCalledWith({ room_id: 'eng', action: 'check', todo_id: 'td-open', done: true }),
    );

    // Remove single todo
    fireEvent.click(within(todoItems[0]).getByRole('button', { name: /Remove.*Write release notes/ }));
    await waitFor(() =>
      expect(mutateRoomTodos).toHaveBeenCalledWith({ room_id: 'eng', action: 'remove', todo_id: 'td-open' }),
    );

    // Clear completed
    fireEvent.click(screen.getByRole('button', { name: 'Clear completed' }));
    await waitFor(() =>
      expect(mutateRoomTodos).toHaveBeenCalledWith({ room_id: 'eng', action: 'clear' }),
    );

    // Members list: live status + per-member Stop + Stop all
    fireEvent.click(screen.getByRole('button', { name: /Stop Beta/ }));
    await waitFor(() => expect(stopRoom).toHaveBeenCalledWith('eng', 'beta'));

    fireEvent.click(screen.getByRole('button', { name: 'Stop all' }));
    await waitFor(() => expect(stopRoom).toHaveBeenCalledWith('eng'));

    // GroupTaskBoard: add user note -> mutateRoomBoardTask
    fireEvent.click(screen.getByRole('button', { name: /Add note/ }));
    const noteInput = screen.getByPlaceholderText(/Note for @Beta/);
    fireEvent.change(noteInput, { target: { value: 'Focus on p99 latency' } });
    fireEvent.keyDown(noteInput, { key: 'Enter' });
    await waitFor(() =>
      expect(mutateRoomBoardTask).toHaveBeenCalledWith({
        room_id: 'eng',
        action: 'note',
        task_id: 'bt-1',
        note: 'Focus on p99 latency',
      }),
    );

    // GroupTaskBoard: cancel active board task
    fireEvent.click(screen.getByRole('button', { name: /Cancel task/ }));
    await waitFor(() =>
      expect(mutateRoomBoardTask).toHaveBeenCalledWith({ room_id: 'eng', action: 'cancel', task_id: 'bt-1' }),
    );

    // GroupTaskBoard: collapsible history starts collapsed and reveals completed item on toggle
    const historyToggle = screen.getByText(/History.*1/);
    expect(screen.queryByText('Setup CI')).toBeNull();
    fireEvent.click(historyToggle);
    expect(screen.getByText('Setup CI')).toBeVisible();

    // Goal row: Show button triggers onShowGoal
    fireEvent.click(screen.getByRole('button', { name: 'Show' }));
    expect(onShowGoal).toHaveBeenCalledOnce();

    // Goal row without active goal: Set a goal drafts a goal via mutateRoomGoal
    const roomNoGoal = { ...room, goal: undefined };
    rerender(
      <DetailsDrawer
        sdk={sdk}
        conversation="room:eng"
        client={client}
        data={{ ...data, rooms: [roomNoGoal] }}
        bot={alpha}
        room={roomNoGoal}
        members={[alpha, beta]}
        tasks={[activeTask]}
        messages={[]}
        groups={groupRequests([activeTask])}
        mode="details"
        detail=""
        onChangeMode={vi.fn()}
        onSetDetail={vi.fn()}
        onOpenEditor={vi.fn()}
        onOpenMemoryModal={onOpenMemoryModal}
        onShowGoal={onShowGoal}
        onReply={vi.fn()}
        onExchange={vi.fn()}
        onJumpToMessage={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Set a goal' }));
    const goalTitle = screen.getByLabelText('Goal title');
    fireEvent.change(goalTitle, { target: { value: 'Audit permissions' } });
    fireEvent.click(screen.getByRole('button', { name: 'Create goal' }));
    await waitFor(() =>
      expect(mutateRoomGoal).toHaveBeenCalledWith(expect.objectContaining({
        room_id: 'eng',
        action: 'draft',
        title: 'Audit permissions',
      })),
    );

    // Group memory row callback
    fireEvent.click(screen.getByRole('button', { name: /Group memory/ }));
    expect(onOpenMemoryModal).toHaveBeenCalledOnce();
  });
});

describe('RoomEditor unified workspace & Auto confirmation', () => {
  it('supports notice, mode, disables approval_mode without workspace, and requires explicit confirmation before enabling Auto with confirm_auto=true', async () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const beta = makeBot({ id: 'beta', name: 'Beta' });
    const room = makeRoom({ workspace: undefined, approval_mode: undefined, notice: '', mode: 'admin_first' });
    const saveRoom = vi.fn(async (next: BotRoom, _confirmAuto?: boolean) => ({ ...next, version: next.version + 1 }));
    const select = vi.fn();
    const close = vi.fn();
    const client = makeClient({ saveRoom });

    render(<RoomEditor initial={room} bots={[alpha, beta]} client={client} select={select} close={close} />);

    // Notice and mode inputs
    const noticeInput = screen.getByLabelText('Group notice');
    expect(noticeInput).toHaveAttribute('maxlength', '2000');
    fireEvent.change(noticeInput, { target: { value: 'Use release checklist' } });

    fireEvent.click(screen.getByRole('button', { name: 'Everyone' }));

    // Approval mode radios are disabled when no unified workspace is set
    expect(screen.getByLabelText('Automatic')).toBeDisabled();
    expect(screen.getByLabelText('Ask before action')).toBeDisabled();

    // Pick unified workspace via WorkspaceFolder
    await waitFor(() => expect(screen.getByRole('button', { name: 'Choose folder' })).toBeEnabled());
    fireEvent.click(screen.getByRole('button', { name: 'Choose folder' }));
    await screen.findByText('notes');
    fireEvent.click(screen.getByRole('button', { name: 'Use this folder' }));

    // Now approval_mode is enabled and defaults to Ask before action
    expect(screen.getByLabelText('Ask before action')).toBeEnabled();
    expect(screen.getByLabelText('Ask before action')).toBeChecked();

    // Select Automatic -> red danger warning + explicit confirmation required
    fireEvent.click(screen.getByLabelText('Automatic'));
    expect(screen.getByRole('alert')).toHaveTextContent(/automatic/i);
    const saveBtn = screen.getByRole('button', { name: 'Save group' });
    expect(saveBtn).toBeDisabled();

    // Confirm explicitly
    fireEvent.click(screen.getByRole('checkbox', { name: /confirm automatic execution/i }));
    expect(saveBtn).toBeEnabled();
    fireEvent.click(saveBtn);

    await waitFor(() => expect(saveRoom).toHaveBeenCalledTimes(1));
    expect(saveRoom).toHaveBeenCalledWith(
      expect.objectContaining({
        id: 'eng',
        notice: 'Use release checklist',
        mode: 'everyone',
        workspace: '.',
        approval_mode: 'auto',
      }),
      true,
    );
    expect(select).toHaveBeenCalledWith('room:eng');
  });

  it('sends ?confirm_auto=true from client.saveRoom only when confirmAuto is true', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const paths: string[] = [];
    const room = makeRoom({ workspace: '/repo', approval_mode: 'auto' });
    const snap: BotSnapshot = { revision: 1, bots: [makeBot()], rooms: [room], tasks: [], messages: [] };
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      if (path === '/snapshot' || path.startsWith('/events')) return snap;
      if (path.startsWith('/rooms')) {
        paths.push(path);
        return JSON.parse(String(init?.body));
      }
      return [];
    });

    const { result, unmount } = renderHook(() => useBotClient(sdk));
    await waitFor(() => expect(result.current.data).not.toBeNull());

    await act(async () => {
      await result.current.saveRoom(room);
      await result.current.saveRoom(room, true);
    });
    expect(paths).toEqual(['/rooms', '/rooms?confirm_auto=true']);
    unmount();
  });
});

describe('BotWorkspace Details-first wiring', () => {
  it('defaults to Details tab on modern snapshots and resets to Details when reopening via header toggle', async () => {
    const bot = makeBot();
    const snap: BotSnapshot = {
      revision: 1,
      bots: [bot],
      rooms: [],
      tasks: [task({ conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'running', objective: 'Active job' })],
      messages: [],
      sections: [],
      inbox: { count: 0, decide_count: 0, fix_count: 0, suggest_count: 0, items: [] },
      unread_by_conversation: {},
    };
    const fetch = vi.fn(async (path: string) => (path === '/snapshot' || path.startsWith('/events') ? snap : []));
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });

    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    const drawer = within(await screen.findByRole('complementary'));
    expect(drawer.getByRole('button', { name: 'Details' })).toHaveAttribute('aria-pressed', 'true');

    // Switch to Tasks tab, close drawer, then reopen via header toggle -> defaults back to Details
    fireEvent.click(drawer.getByRole('button', { name: /^Tasks/ }));
    expect(drawer.getByRole('button', { name: /^Tasks/ })).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(drawer.getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('complementary')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Show activity, tasks and library' }));
    const reopened = within(await screen.findByRole('complementary'));
    expect(reopened.getByRole('button', { name: 'Details' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('fetches capabilities strictly once across RoomEditor rerenders and re-requires Auto confirmation when adding a member', async () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const beta = makeBot({ id: 'beta', name: 'Beta' });
    const autoRoom = makeRoom({ members: ['alpha'], workspace: '/repo', approval_mode: 'auto' });
    const capabilities = vi.fn(async () => ({ root: '/project', system_folders: false, tools: [], targets: [], models: [] }));
    const saveRoom = vi.fn(async (next: BotRoom, _confirmAuto?: boolean) => ({ ...next, version: next.version + 1 }));

    const { rerender } = render(
      <RoomEditor
        initial={autoRoom}
        bots={[alpha, beta]}
        client={makeClient({ capabilities, saveRoom })}
        select={vi.fn()}
        close={vi.fn()}
      />,
    );

    await waitFor(() => expect(capabilities).toHaveBeenCalledTimes(1));

    // Re-render with fresh client & close references (simulating SSE tick in BotWorkspace)
    rerender(
      <RoomEditor
        initial={autoRoom}
        bots={[alpha, beta]}
        client={makeClient({ capabilities, saveRoom })}
        select={vi.fn()}
        close={vi.fn()}
      />,
    );
    expect(capabilities).toHaveBeenCalledTimes(1);

    // Existing auto room without membership/workspace changes does not require re-confirmation
    const saveBtn = screen.getByRole('button', { name: 'Save group' });
    expect(saveBtn).toBeEnabled();

    // Adding a member to an Auto room MUST require explicit re-confirmation
    fireEvent.click(screen.getByRole('checkbox', { name: 'Beta' }));
    expect(saveBtn).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox', { name: /confirm automatic execution/i }));
    expect(saveBtn).toBeEnabled();
    fireEvent.click(saveBtn);

    await waitFor(() => expect(saveRoom).toHaveBeenCalledWith(expect.objectContaining({ members: ['alpha', 'beta'], approval_mode: 'auto' }), true));
  });

  it('opens GoalIslandPod only on openGoalSignal increments and stays closed across SSE goal refreshes and room switches', () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const beta = makeBot({ id: 'beta', name: 'Beta' });
    const room1 = makeRoom({ id: 'eng', name: 'Engineering', goal: makeGoal({ id: 'g1', title: 'Ship release' }) });
    const room2 = makeRoom({ id: 'ops', name: 'Operations', goal: makeGoal({ id: 'g2', title: 'Rotate keys' }) });
    const client = makeClient();

    const baseProps = {
      bot: alpha,
      members: [alpha, beta],
      tasks: [] as BotTask[],
      client,
      detailsOpen: true,
      onToggleDetails: vi.fn(),
      onOpenSettings: vi.fn(),
      onInspectTask: vi.fn(),
      onSelectConversation: vi.fn(),
    };

    const { rerender } = render(<HeaderIsland {...baseProps} room={room1} openGoalSignal={0} />);
    expect(screen.queryByRole('region', { name: 'Group goal' })).toBeNull();

    // Incrementing openGoalSignal opens GoalIslandPod
    rerender(<HeaderIsland {...baseProps} room={room1} openGoalSignal={1} />);
    expect(screen.getByRole('region', { name: 'Group goal' })).toBeVisible();

    // Dismiss GoalIslandPod by clicking its trigger
    fireEvent.click(screen.getByRole('button', { name: /Ship release/ }));
    expect(screen.queryByRole('region', { name: 'Group goal' })).toBeNull();

    // Re-rendering with a fresh room.goal reference (SSE snapshot update) must NOT reopen GoalIslandPod
    const refreshedRoom1 = { ...room1, version: room1.version + 1, goal: makeGoal({ id: 'g1', title: 'Ship release', updated_at: 2000 }) };
    rerender(<HeaderIsland {...baseProps} room={refreshedRoom1} openGoalSignal={1} />);
    expect(screen.queryByRole('region', { name: 'Group goal' })).toBeNull();

    // Switching to another room that also has a goal must NOT reopen GoalIslandPod
    rerender(<HeaderIsland {...baseProps} room={room2} openGoalSignal={1} />);
    expect(screen.queryByRole('region', { name: 'Group goal' })).toBeNull();

    // Entering Inbox (statusOnly omits openGoalSignal -> defaults to 0) and returning must NOT rewind or reopen GoalIslandPod
    rerender(<HeaderIsland {...baseProps} statusOnly room={room2} />);
    rerender(<HeaderIsland {...baseProps} room={room2} openGoalSignal={1} />);
    expect(screen.queryByRole('region', { name: 'Group goal' })).toBeNull();

    // Incrementing openGoalSignal again DOES open GoalIslandPod for the active room
    rerender(<HeaderIsland {...baseProps} room={room2} openGoalSignal={2} />);
    expect(screen.getByRole('region', { name: 'Group goal' })).toBeVisible();
  });
});
