import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';

import BotWorkspace from './BotWorkspace';
import { ActionSessions } from './ActionSessions';
import { HeaderIsland } from './HeaderIsland';
import { TeamSidebar } from './TeamSidebar';
import { draftBot, useBotClient, type BotClient } from './client';
import { message, task } from './fixtures';
import { RecoveryProvider } from './recovery';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSection } from '@agistack/bot-contracts/generated/BotSection';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

function makeBot(overrides: Partial<BotDefinition> = {}): BotDefinition {
  return {
    ...draftBot(),
    id: 'bot-1',
    name: 'Assistant',
    version: 1,
    ...overrides,
  };
}

function makeRoom(overrides: Partial<BotRoom> = {}): BotRoom {
  return {
    id: 'room-1',
    name: 'Design Room',
    host_id: 'chief',
    members: ['chief', 'coder'],
    version: 1,
    archived: false,
    ...overrides,
  };
}

function mockClient(overrides: Partial<BotClient> = {}): BotClient {
  return {
    data: { revision: 1, bots: [], rooms: [], tasks: [], messages: [] },
    syncing: false,
    offline: '',
    error: '',
    unchecked: 0,
    missing: false,
    reconnected: 0,
    setError: vi.fn(),
    setMissing: vi.fn(),
    refresh: vi.fn(async () => undefined),
    checkControls: vi.fn(),
    control: vi.fn(async () => true),
    operation: vi.fn(),
    page: vi.fn(async () => []),
    getLocale: () => 'en',
    notices: {} as BotClient['notices'],
    memories: vi.fn(async () => []),
    controlMemory: vi.fn(),
    directories: vi.fn(),
    capabilities: vi.fn(),
    suggest: vi.fn(),
    saveBot: vi.fn(),
    saveRoom: vi.fn(),
    bootstrap: vi.fn(),
    saveSections: vi.fn(),
    releasePrivacy: vi.fn(),
    acpFiles: vi.fn(async () => []),
    previewAcp: vi.fn(),
    send: vi.fn(),
    memoryUpdatedAt: 0,
    ...overrides,
  } as unknown as BotClient;
}

function emptyRecovery() {
  return () => ({
    load: async () => ({ draft: '', operations: [] }),
    remember: async () => true,
    forget: async () => true,
    saveDraft: async () => {},
    onForget: () => () => {},
  });
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('Empty-mount isolation and 1-click Chief bootstrap', () => {
  it('does not issue bootstrap, usage, side, or capabilities fetches on empty snapshot mount and preserves Create your first Bot CTA', async () => {
    const emptySnapshot: BotSnapshot = {
      revision: 1,
      bots: [],
      rooms: [],
      tasks: [],
      messages: [],
      sections: [],
    };
    const fetch = vi.fn(async (path: string) => {
      if (path === '/snapshot' || path.startsWith('/events')) return emptySnapshot;
      throw new Error('Unexpected fetch: ' + path);
    });
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });

    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    expect(await screen.findByText('Create your first Bot')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Create Bot' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Start with Chief' })).toBeVisible();

    const calledPaths = fetch.mock.calls.map(([path]) => String(path));
    expect(calledPaths.some((p) => p.startsWith('/bootstrap'))).toBe(false);
    expect(calledPaths.some((p) => p.startsWith('/usage'))).toBe(false);
    expect(calledPaths.some((p) => p.startsWith('/side'))).toBe(false);
    expect(calledPaths.some((p) => p.startsWith('/capabilities'))).toBe(false);
  });

  it('calls POST /bootstrap when clicking Start with Chief and selects returned Main Bot', async () => {
    const chief = makeBot({
      id: 'chief-1',
      name: 'Chief',
      role: 'Chief of Staff',
      is_main: true,
      color: 'blue',
      greeting: 'I am Chief, your Main Bot.',
    });
    let currentSnapshot: BotSnapshot = {
      revision: 1,
      bots: [],
      rooms: [],
      tasks: [],
      messages: [],
      sections: [],
    };
    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/bootstrap' && init?.method === 'POST') {
        currentSnapshot = { ...currentSnapshot, revision: 2, bots: [chief] };
        return chief;
      }
      if (path === '/snapshot' || path.startsWith('/events')) return currentSnapshot;
      if (path.startsWith('/history?')) return [];
      if (path === '/control') return { ok: true };
      throw new Error('Unexpected fetch: ' + path);
    });
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });

    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Start with Chief' }));

    await waitFor(() => {
      expect(fetch).toHaveBeenCalledWith(
        '/bootstrap',
        expect.objectContaining({ method: 'POST' }),
      );
    });

    const chiefTile = await screen.findByRole('button', { name: 'Chief' });
    expect(chiefTile).toHaveAttribute('aria-current', 'true');
    expect(chiefTile.closest('[data-featured-main="true"]')).not.toBeNull();
    expect(await screen.findByRole('textbox')).toBeVisible();
  });
});

describe('TeamSidebar grouped layout, sections, drag-and-drop, context menu, and rail snap', () => {
  const chief = makeBot({
    id: 'chief',
    name: 'Chief',
    role: 'Chief of Staff',
    is_main: true,
    color: 'blue',
  });
  const pinnedRunner = makeBot({
    id: 'coder',
    name: 'Coder',
    role: 'Engineer',
    pinned: true,
    pin_order: 1,
    color: 'green',
  });
  const ungroupedIdle = makeBot({
    id: 'writer',
    name: 'Writer',
    role: 'Editor',
    color: 'violet',
  });
  const secWork: BotSection = { id: 'sec-work', name: 'Work', collapsed: false, color: 'green', order: 0 };
  const secOps: BotSection = { id: 'sec-ops', name: 'Ops', collapsed: true, color: 'orange', order: 1 };
  const workBot = makeBot({ id: 'analyst', name: 'Analyst', section_id: 'sec-work', color: 'cyan' });
  const workRoom = makeRoom({ id: 'room-plan', name: 'Launch Plan', section_id: 'sec-work', members: ['chief', 'coder', 'analyst'] });
  const opsBots = [
    makeBot({ id: 'ops-1', name: 'Ops One', section_id: 'sec-ops', color: 'orange' }),
    makeBot({ id: 'ops-2', name: 'Ops Two', section_id: 'sec-ops', color: 'red' }),
    makeBot({ id: 'ops-3', name: 'Ops Three', section_id: 'sec-ops', color: 'yellow' }),
    makeBot({ id: 'ops-4', name: 'Ops Four', section_id: 'sec-ops', color: 'magenta' }),
  ];

  const snapshot: BotSnapshot = {
    revision: 10,
    bots: [chief, ungroupedIdle, pinnedRunner, workBot, ...opsBots],
    rooms: [workRoom],
    sections: [secWork, secOps],
    unread_by_conversation: { 'bot:coder': 3, 'bot:ops-2': 2 },
    inbox: { count: 4, decide_count: 2, fix_count: 1, suggest_count: 1, items: [] },
    tasks: [
      task({
        task_id: 'run-coder',
        root_task_id: 'run-coder',
        conversation_id: 'bot:coder',
        bot_id: 'coder',
        state: 'running',
        activity: 'tool',
        progress: 'Running bash tests',
        updated_at: 200,
      }),
      task({
        task_id: 'wait-ops',
        root_task_id: 'wait-ops',
        conversation_id: 'bot:ops-1',
        bot_id: 'ops-1',
        state: 'waiting_approval',
        approval_id: 'app-ops',
        updated_at: 300,
      }),
    ],
    messages: [
      { ...message, conversation_id: 'bot:writer', message_id: 'm-w', seq: 1, created_at: 500, payload: { ...message.payload, text: 'Draft ready for review' } },
    ],
  };

  function renderSidebar(overrides: Partial<React.ComponentProps<typeof TeamSidebar>> = {}) {
    const props: React.ComponentProps<typeof TeamSidebar> = {
      data: snapshot,
      selectedKey: 'bot:chief',
      inboxOpen: false,
      width: 280,
      mode: 'wide',
      onWidthChange: vi.fn(),
      onSelect: vi.fn(),
      onOpenInbox: vi.fn(),
      onOpenSearch: vi.fn(),
      onOpenConsole: vi.fn(),
      onCreateBot: vi.fn(),
      onCreateRoom: vi.fn(),
      onSectionAction: vi.fn(),
      onContextAction: vi.fn(),
      onBack: vi.fn(),
      ...overrides,
    };
    return { ...render(<TeamSidebar {...props} />), props };
  }

  it('renders featured Main Bot tile, collapsible sections with 3-avatar clusters, per-row unread pill, and running shimmer', () => {
    const { container, props } = renderSidebar();

    // Featured Main Bot tile with 60px avatar, role chip, and star badge (not duplicated below)
    const chiefButtons = screen.getAllByRole('button', { name: 'Chief' });
    expect(chiefButtons).toHaveLength(1);
    const featuredCard = chiefButtons[0].closest('[data-featured-main="true"]');
    expect(featuredCard).not.toBeNull();
    expect(within(featuredCard as HTMLElement).getByText('Chief of Staff')).toBeVisible();
    expect(featuredCard?.querySelector('[data-badge="main"]')).toBeInTheDocument();
    expect((featuredCard?.querySelector('.bt-avatar') as HTMLElement | null)?.style.width).toBe('60px');

    // Inbox count badge shows server inbox count
    const inboxBtn = screen.getByRole('button', { name: 'Task center' });
    expect(within(inboxBtn).getByText('4')).toBeVisible();

    // Ungrouped ordering: pinned Coder appears before unpinned Writer even though Writer has newer message
    const coderBtn = screen.getByRole('button', { name: 'Coder' });
    const writerBtn = screen.getByRole('button', { name: 'Writer' });
    expect(coderBtn.compareDocumentPosition(writerBtn) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // Per-row unread pill & running shimmer on Coder
    expect(within(coderBtn).getByText('3')).toBeVisible();
    expect(coderBtn.querySelector('[data-shimmer="true"]')).not.toBeNull();

    // Expanded Work section shows Analyst and Launch Plan
    expect(screen.getByRole('button', { name: 'Analyst' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Launch Plan' })).toBeVisible();

    // Collapsed Ops section hides its rows and renders 3-avatar cluster + overflow (+1) + waiting badge
    expect(screen.queryByRole('button', { name: 'Ops One' })).toBeNull();
    const opsSection = container.querySelector('[data-section-id="sec-ops"]') as HTMLElement;
    expect(opsSection).not.toBeNull();
    expect(opsSection.querySelectorAll('.bt-sb-cluster .bt-avatar')).toHaveLength(3);
    expect(within(opsSection).getByText('+1')).toBeVisible();
    expect(opsSection.querySelector('[data-cluster-badge="waiting"]')).toBeInTheDocument();

    // Clicking collapsed section header dispatches collapse toggle
    const opsToggle = within(opsSection).getByRole('button', { name: /^Ops\b/ });
    fireEvent.click(opsToggle);
    expect(props.onSectionAction).toHaveBeenCalledWith({
      action: 'collapse',
      id: 'sec-ops',
      collapsed: false,
    });
  });

  it('supports drag-and-drop row-to-section moves, section reordering, and right-click context menu actions', () => {
    const { container, props } = renderSidebar();

    // Right-click context menu on Writer row
    const writerBtn = screen.getByRole('button', { name: 'Writer' });
    fireEvent.contextMenu(writerBtn, { clientX: 120, clientY: 160 });
    const menu = screen.getByRole('menu');
    expect(within(menu).getByRole('menuitem', { name: 'Pin' })).toBeVisible();
    expect(within(menu).getByRole('menuitem', { name: 'Rename' })).toBeVisible();
    expect(within(menu).getByRole('menuitem', { name: 'Mute' })).toBeVisible();
    expect(within(menu).getByRole('menuitem', { name: 'Settings' })).toBeVisible();

    fireEvent.click(within(menu).getByRole('menuitem', { name: 'Pin' }));
    expect(props.onContextAction).toHaveBeenCalledWith({ kind: 'pin', key: 'bot:writer' });

    // Reopen context menu and move to section Work
    fireEvent.contextMenu(writerBtn, { clientX: 120, clientY: 160 });
    fireEvent.click(within(screen.getByRole('menu')).getByRole('menuitem', { name: /Move to.*Work/i }));
    expect(props.onContextAction).toHaveBeenCalledWith({
      kind: 'move_section',
      key: 'bot:writer',
      sectionId: 'sec-work',
    });

    // Section ... menu allows dissolving a section
    fireEvent.click(screen.getByRole('button', { name: 'Actions for Work' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'Dissolve section' }));
    expect(props.onSectionAction).toHaveBeenCalledWith({ action: 'dissolve', id: 'sec-work' });

    // Drag-and-drop Writer row onto Ops section
    const dataTransfer = {
      data: {} as Record<string, string>,
      setData(type: string, val: string) { this.data[type] = val; },
      getData(type: string) { return this.data[type] ?? ''; },
      effectAllowed: 'move',
      dropEffect: 'move',
    };
    const writerDraggable = writerBtn.closest('[draggable="true"]')!;
    const opsSection = container.querySelector('[data-section-id="sec-ops"]')!;
    fireEvent.dragStart(writerDraggable, { dataTransfer });
    fireEvent.dragOver(opsSection, { dataTransfer });
    fireEvent.drop(opsSection, { dataTransfer });
    expect(props.onContextAction).toHaveBeenCalledWith({
      kind: 'move_section',
      key: 'bot:writer',
      sectionId: 'sec-ops',
    });

    // Drag-and-drop section Ops header onto section Work header to reorder
    const opsHead = container.querySelector('[data-section-drag="sec-ops"]')!;
    const workHead = container.querySelector('[data-section-drag="sec-work"]')!;
    fireEvent.dragStart(opsHead, { dataTransfer });
    fireEvent.dragOver(workHead, { dataTransfer });
    fireEvent.drop(workHead, { dataTransfer });
    expect(props.onSectionAction).toHaveBeenCalledWith({
      action: 'reorder',
      section_ids: ['sec-ops', 'sec-work'],
    });

    // Drag-and-drop Analyst out of Work section into ungrouped drop zone
    const analystDraggable = screen.getByRole('button', { name: 'Analyst' }).closest('[draggable="true"]')!;
    const ungroupedZone = container.querySelector('[data-drop-zone="ungrouped"]')!;
    fireEvent.dragStart(analystDraggable, { dataTransfer });
    fireEvent.dragOver(ungroupedZone, { dataTransfer });
    fireEvent.drop(ungroupedZone, { dataTransfer });
    expect(props.onContextAction).toHaveBeenCalledWith({
      kind: 'move_section',
      key: 'bot:analyst',
      sectionId: '',
    });

    // Create a new section through the + popover dialog
    fireEvent.click(screen.getByRole('button', { name: 'New Bot, group or section' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'New Section' }));
    const dlg = within(screen.getByRole('dialog'));
    fireEvent.change(dlg.getByLabelText('Section name'), { target: { value: 'Research' } });
    fireEvent.click(dlg.getByRole('button', { name: 'Save' }));
    expect(props.onSectionAction).toHaveBeenCalledWith({
      action: 'create',
      name: 'Research',
      color: 'blue',
    });
  });

  it('resizes smoothly within 264-420px and snaps to 88px rail when dragged below 176px', () => {
    const onWidthChange = vi.fn();
    const { rerender, container } = renderSidebar({ width: 280, mode: 'wide', onWidthChange });

    const handle = screen.getByRole('separator', { name: 'Resize sidebar' });
    const pointer = (type: string, clientX: number) =>
      new MouseEvent(type, { bubbles: true, cancelable: true, clientX });

    fireEvent(handle, pointer('pointerdown', 280));
    fireEvent(handle, pointer('pointermove', 340));
    expect(onWidthChange).toHaveBeenLastCalledWith(340, 'wide');

    // Drag past max clamps to 420
    fireEvent(handle, pointer('pointermove', 500));
    expect(onWidthChange).toHaveBeenLastCalledWith(420, 'wide');

    // Drag below 176px threshold snaps to 88px rail; below 44px collapses completely
    fireEvent(handle, pointer('pointermove', 160));
    expect(onWidthChange).toHaveBeenLastCalledWith(88, 'rail');
    fireEvent(handle, pointer('pointermove', 30));
    expect(onWidthChange).toHaveBeenLastCalledWith(0, 'collapsed');
    fireEvent(handle, pointer('pointerup', 30));

    // Verify keyboard resize works cleanly
    fireEvent.keyDown(handle, { key: 'ArrowRight' });
    expect(onWidthChange).toHaveBeenLastCalledWith(296, 'wide');

    // Verify rail mode renders compact rail, preserves last wide width on expand, and collapses on ArrowLeft
    rerender(
      <TeamSidebar
        data={snapshot}
        selectedKey="bot:chief"
        inboxOpen={false}
        width={360}
        mode="rail"
        onWidthChange={onWidthChange}
        onSelect={vi.fn()}
        onOpenInbox={vi.fn()}
        onOpenSearch={vi.fn()}
        onOpenConsole={vi.fn()}
        onCreateBot={vi.fn()}
        onCreateRoom={vi.fn()}
        onSectionAction={vi.fn()}
        onContextAction={vi.fn()}
        onBack={vi.fn()}
      />,
    );
    expect(container.querySelector('.bt-sidebar')).toHaveAttribute('data-mode', 'rail');
    expect(screen.getByRole('button', { name: 'Chief' })).toBeVisible();
    const railHandle = screen.getByRole('separator', { name: 'Resize sidebar' });
    fireEvent.keyDown(railHandle, { key: 'ArrowRight' });
    expect(onWidthChange).toHaveBeenLastCalledWith(360, 'wide');
    fireEvent.keyDown(railHandle, { key: 'ArrowLeft' });
    expect(onWidthChange).toHaveBeenLastCalledWith(0, 'collapsed');
  });
});

describe('HeaderIsland connection, approval, member work, and memory notice pods', () => {
  const chief = makeBot({ id: 'chief', name: 'Chief', is_main: true, color: 'blue' });
  const coder = makeBot({ id: 'coder', name: 'Coder', color: 'green' });
  const room = makeRoom({ id: 'room-1', name: 'Build Crew', host_id: 'chief', members: ['chief', 'coder'] });

  it('hosts offline/syncing, receipt checks, paged approval controls, member work, and transient Memory updated notice inside HeaderIsland', () => {
    vi.useFakeTimers();
    const control = vi.fn(async () => true);
    const refresh = vi.fn(async () => undefined);
    const checkControls = vi.fn();
    const onToggleDetails = vi.fn();
    const onOpenSettings = vi.fn();
    const onInspectTask = vi.fn();
    const onSelectConversation = vi.fn();

    const pendingOne: BotTask = task({
      task_id: 'app-1',
      root_task_id: 'root-1',
      conversation_id: 'room:room-1',
      bot_id: 'coder',
      target: 'bot:coder',
      state: 'waiting_approval',
      objective: 'Run build script',
      approval_id: 'grant-1',
      approval_text: 'Approve bash run',
    });
    const pendingTwo: BotTask = task({
      task_id: 'app-2',
      root_task_id: 'root-2',
      conversation_id: 'room:room-1',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'waiting_approval',
      objective: 'Write release notes',
      approval_id: 'grant-2',
      approval_text: 'Approve write notes',
    });
    const runningTask: BotTask = task({
      task_id: 'work-1',
      root_task_id: 'work-1',
      conversation_id: 'room:room-1',
      bot_id: 'coder',
      target: 'bot:coder',
      state: 'running',
      revision: 5,
      objective: 'Indexing workspace',
    });

    const client = mockClient({
      offline: 'reconnecting',
      unchecked: 1,
      control,
      refresh,
      checkControls,
    });

    const now = Date.now();
    const { rerender } = render(
      <ActionSessions tasks={[pendingOne, pendingTwo, runningTask]}>
        <HeaderIsland
          bot={chief}
          room={room}
          members={[chief, coder]}
          tasks={[pendingOne, pendingTwo, runningTask]}
          client={client}
          detailsOpen={false}
          memoryUpdatedAt={now}
          onToggleDetails={onToggleDetails}
          onOpenSettings={onOpenSettings}
          onInspectTask={onInspectTask}
          onSelectConversation={onSelectConversation}
          notificationButton={<button type="button">Notifications</button>}
        />
      </ActionSessions>,
    );

    // Offline ConnectionPod & Retry button
    expect(screen.getByText('Connection lost. Reconnecting.')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(refresh).toHaveBeenCalledWith(true);

    // Unchecked control receipts pod
    fireEvent.click(screen.getByRole('button', { name: 'Check receipts' }));
    expect(checkControls).toHaveBeenCalledOnce();

    // Transient "Memory updated" IslandNotice shows then auto-hides after 3.2s
    const notice = screen.getByText('Memory updated').closest('.bt-island-notice');
    expect(notice).toHaveAttribute('data-shown', 'true');
    act(() => {
      vi.advanceTimersByTime(3300);
    });
    expect(notice).not.toHaveAttribute('data-shown', 'true');

    // Pending ApprovalPod with paged approval controls
    const approvalBtn = screen.getByRole('button', { name: '2 pending · 2 requests' });
    fireEvent.click(approvalBtn);
    expect(screen.getByText('1/2')).toBeVisible();
    expect(screen.getByText(/Run build script/)).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.getByText('2/2')).toBeVisible();
    expect(screen.getByText(/Write release notes/)).toBeVisible();

    // MemberWorkPod lists active work and exposes Stop control
    fireEvent.click(screen.getByRole('button', { name: /1 member working/i }));
    expect(screen.getByText('Indexing workspace')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
    expect(control).toHaveBeenCalledWith({
      action: 'cancel',
      task_id: 'work-1',
      expected_revision: 5,
    });

    // Identity details toggle, settings, and notification button
    fireEvent.click(screen.getByRole('button', { name: 'Show activity, tasks and library' }));
    expect(onToggleDetails).toHaveBeenCalledOnce();
    fireEvent.click(screen.getByRole('button', { name: 'Group settings' }));
    expect(onOpenSettings).toHaveBeenCalledOnce();
    expect(screen.getByRole('button', { name: 'Notifications' })).toBeVisible();

    // Syncing state when online
    rerender(
      <ActionSessions tasks={[]}>
        <HeaderIsland
          bot={chief}
          room={undefined}
          members={[]}
          tasks={[]}
          client={mockClient({ syncing: true, offline: '' })}
          detailsOpen={true}
          memoryUpdatedAt={0}
          onToggleDetails={onToggleDetails}
          onOpenSettings={onOpenSettings}
          onInspectTask={onInspectTask}
          onSelectConversation={onSelectConversation}
          notificationButton={null}
        />
      </ActionSessions>,
    );
    expect(screen.getByText('Syncing messages and tasks…')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Bot settings' })).toBeVisible();
  });
});

describe('useBotClient Task 5 mutations', () => {
  it('merges bootstrap, saveSections (including dissolve cleanup), and releasePrivacy cleanly', async () => {
    const chief = makeBot({ id: 'chief', name: 'Chief', is_main: true, color: 'blue' });
    const secA: BotSection = { id: 'sec-a', name: 'Alpha', collapsed: false, order: 0 };
    const initial: BotSnapshot = {
      revision: 1,
      bots: [],
      rooms: [],
      tasks: [],
      messages: [],
      sections: [],
      private_archives: [{ bot_id: 'priv-1', bot_name: 'Vault', workspace: '/secret', archived_at: 10 }],
    };

    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/snapshot' || path.startsWith('/events')) return initial;
      if (path === '/bootstrap') return chief;
      if (path === '/sections') {
        const body = JSON.parse(String(init?.body));
        return body.action === 'dissolve' ? [] : [secA];
      }
      if (path === '/privacy/release') {
        expect(JSON.parse(String(init?.body))).toEqual({ bot_id: 'priv-1' });
        return [];
      }
      throw new Error('Unexpected fetch ' + path);
    });
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });
    const hook = renderHook(() => useBotClient(sdk));

    await waitFor(() => expect(hook.result.current.data?.revision).toBe(1));

    await act(async () => {
      const created = await hook.result.current.bootstrap();
      expect(created.id).toBe('chief');
    });
    expect(hook.result.current.data?.bots.map((b) => b.id)).toEqual(['chief']);

    await act(async () => {
      const secs = await hook.result.current.saveSections({ action: 'create', name: 'Alpha' });
      expect(secs).toEqual([secA]);
    });
    expect(hook.result.current.data?.sections).toEqual([secA]);

    await act(async () => {
      const remaining = await hook.result.current.releasePrivacy('priv-1');
      expect(remaining).toEqual([]);
    });
    expect(hook.result.current.data?.private_archives).toEqual([]);
    hook.unmount();
  });
});

describe('Task 5 review regressions', () => {
  it('blocks Ctrl+K over open TeamSidebarDialogs, enforces section maxLength 48, and isolates dialog Escape from Inspector', async () => {
    const snap: BotSnapshot = {
      revision: 1, bots: [makeBot({ id: 'a', name: 'Alpha' })], rooms: [], tasks: [], messages: [], sections: [],
    };
    const fetch = vi.fn(async (p: string) => (p === '/snapshot' || p.startsWith('/events') ? snap : []));
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });
    render(<RecoveryProvider value={emptyRecovery()}><BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} /></RecoveryProvider>);
    await screen.findByRole('button', { name: 'Alpha' });

    fireEvent.click(screen.getByRole('button', { name: 'New Bot, group or section' }));
    fireEvent.click(screen.getByRole('menuitem', { name: 'New Section' }));
    const input = screen.getByLabelText('Section name');
    expect(input).toHaveAttribute('maxlength', '48');

    fireEvent.keyDown(input, { key: 'k', ctrlKey: true });
    expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();
    expect(screen.getByRole('dialog', { name: 'Create section' })).toBeVisible();

    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.queryByRole('dialog', { name: 'Create section' })).toBeNull();
    expect(screen.getByRole('complementary')).toBeVisible();
  });

  it('matches sidebarModel pin sort order, excludes featuredMain, and persists pin_order on pinned drag reorder', async () => {
    const chief = makeBot({ id: 'chief', name: 'Chief', is_main: true, pinned: true, pin_order: 0 });
    const pinOne = makeBot({ id: 'p1', name: 'Pin One', pinned: true, pin_order: 1 });
    const pinTwo = makeBot({ id: 'p2', name: 'Pin Two', pinned: true, pin_order: undefined });
    const saved: BotDefinition[] = [];
    const snap: BotSnapshot = { revision: 1, bots: [chief, pinTwo, pinOne], rooms: [], tasks: [], messages: [], sections: [] };
    const fetch = vi.fn(async (p: string, init?: RequestInit) => {
      if (p === '/snapshot' || p.startsWith('/events')) return snap;
      if (p === '/bots') {
        const body = JSON.parse(String(init?.body)) as BotDefinition;
        saved.push(body);
        return { ...body, version: body.version + 1 };
      }
      return [];
    });
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });
    render(<RecoveryProvider value={emptyRecovery()}><BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} /></RecoveryProvider>);

    const p1Btn = await screen.findByRole('button', { name: 'Pin One' });
    const p2Btn = screen.getByRole('button', { name: 'Pin Two' });
    expect(p1Btn.compareDocumentPosition(p2Btn) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    const dt = { d: {} as Record<string, string>, setData(k: string, v: string) { this.d[k] = v; }, getData(k: string) { return this.d[k] ?? ''; }, effectAllowed: 'move' };
    fireEvent.dragStart(p2Btn.closest('[draggable="true"]')!, { dataTransfer: dt });
    fireEvent.dragOver(p1Btn.closest('[draggable="true"]')!, { dataTransfer: dt });
    fireEvent.drop(p1Btn.closest('[draggable="true"]')!, { dataTransfer: dt });

    await waitFor(() => expect(saved).toHaveLength(2));
    expect(saved.map((b) => [b.id, b.pin_order])).toEqual([['p2', 1], ['p1', 2]]);
    expect(saved.some((b) => b.id === 'chief')).toBe(false);
  });

  it('supports complete collapse and restores persisted custom wide width even from Task Center', async () => {
    window.localStorage.clear();
    const snap: BotSnapshot = { revision: 1, bots: [makeBot({ id: 'a', name: 'Alpha' })], rooms: [], tasks: [], messages: [], sections: [] };
    const fetch = vi.fn(async (p: string) => (p === '/snapshot' || p.startsWith('/events') ? snap : []));
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });
    const { container } = render(
      <RecoveryProvider value={emptyRecovery()}><BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} /></RecoveryProvider>,
    );
    await screen.findByRole('button', { name: 'Alpha' });

    const handle = screen.getByRole('separator', { name: 'Resize sidebar' });
    const ptr = (t: string, clientX: number) => new MouseEvent(t, { bubbles: true, cancelable: true, clientX });
    fireEvent(handle, ptr('pointerdown', 280));
    fireEvent(handle, ptr('pointermove', 360));
    fireEvent(handle, ptr('pointerup', 360));
    const appEl = container.querySelector('.bot-app') as HTMLElement;
    expect(appEl).toHaveAttribute('data-sidebar-mode', 'wide');
    expect(appEl).not.toHaveClass('bot-sidebar-collapsed');
    expect(appEl.style.getPropertyValue('--bot-sidebar-width')).toBe('360px');

    fireEvent.click(screen.getByRole('button', { name: 'Task center' }));
    fireEvent.click(screen.getByRole('button', { name: 'Switch to compact rail' }));
    fireEvent.click(screen.getByRole('button', { name: 'Hide sidebar' }));
    expect(screen.queryByRole('navigation')).toBeNull();
    expect(appEl).toHaveClass('bot-sidebar-collapsed');
    expect(appEl).toHaveAttribute('data-sidebar-mode', 'collapsed');
    expect(appEl.style.getPropertyValue('--bot-sidebar-width')).toBe('0px');

    fireEvent.click(screen.getByRole('button', { name: 'Expand sidebar' }));
    expect(screen.getByRole('navigation')).toHaveAttribute('data-mode', 'wide');
    expect(appEl).not.toHaveClass('bot-sidebar-collapsed');
    expect(appEl).toHaveAttribute('data-sidebar-mode', 'wide');
    expect(appEl.style.getPropertyValue('--bot-sidebar-width')).toBe('360px');
    window.localStorage.clear();
  });

  it('resets HeaderIsland openPod and approval page index when switching conversations', () => {
    const botA = makeBot({ id: 'a', name: 'Bot A' });
    const botB = makeBot({ id: 'b', name: 'Bot B' });
    const makePending = (id: string, botId: string, objective: string) => task({
      task_id: id, root_task_id: id, conversation_id: 'bot:' + botId, bot_id: botId, target: 'bot:' + botId,
      state: 'waiting_approval', approval_id: 'g-' + id, approval_text: 'Approve ' + id, objective,
    });
    const tasksA = [makePending('a1', 'a', 'Task A1'), makePending('a2', 'a', 'Task A2')];
    const tasksB = [makePending('b1', 'b', 'Task B1'), makePending('b2', 'b', 'Task B2')];
    const client = mockClient();
    const common = {
      room: undefined, members: [], client, detailsOpen: false, memoryUpdatedAt: 0,
      onToggleDetails: vi.fn(), onOpenSettings: vi.fn(), onInspectTask: vi.fn(), onSelectConversation: vi.fn(),
    };
    const { rerender } = render(
      <ActionSessions tasks={[...tasksA, ...tasksB]}><HeaderIsland {...common} bot={botA} tasks={tasksA} /></ActionSessions>,
    );
    fireEvent.click(screen.getByRole('button', { name: '2 pending · 2 requests' }));
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.getByText('2/2')).toBeVisible();

    rerender(
      <ActionSessions tasks={[...tasksA, ...tasksB]}><HeaderIsland {...common} bot={botB} tasks={tasksB} /></ActionSessions>,
    );
    expect(screen.queryByText('2/2')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: '2 pending · 2 requests' }));
    expect(screen.getByText('1/2')).toBeVisible();
    expect(screen.getByText(/Task B1/)).toBeVisible();
  });
});

