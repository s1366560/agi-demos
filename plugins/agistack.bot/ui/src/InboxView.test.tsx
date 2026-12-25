import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { UiSurfaceProvider } from '@agistack/plugin-ui-sdk';

import BotWorkspace from './BotWorkspace';
import { ActionSessions } from './ActionSessions';
import { GoalIslandPod } from './GoalIslandPod';
import { HeaderIsland } from './HeaderIsland';
import { InboxView } from './InboxView';
import { deriveFallbackInboxItems } from './inboxModel';
import { draftBot, useBotClient, type BotClient } from './client';
import { message, task } from './fixtures';
import { RecoveryProvider } from './recovery';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotGroupGoal } from '@agistack/bot-contracts/generated/BotGroupGoal';
import type { BotInboxItem } from '@agistack/bot-contracts/generated/BotInboxItem';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

const makeBot = (overrides: Partial<BotDefinition> = {}): BotDefinition => ({
  ...draftBot(),
  id: 'alpha',
  name: 'Alpha',
  version: 1,
  ...overrides,
});

const makeGoal = (overrides: Partial<BotGroupGoal> = {}): BotGroupGoal => ({
  id: 'goal-1',
  title: 'Ship release candidate',
  objective: 'Complete design, build, and QA verification.',
  acceptance: 'All checks pass with evidence.',
  constraints: ['No breaking wire changes'],
  status: 'active',
  waiting_user: true,
  current_stage: 1,
  stages: [
    {
      title: 'Design spec',
      acceptance: 'Spec reviewed by team',
      status: 'passed',
      evidence: 'Signed off in doc v2',
      tasks: [{ id: 'gt-1', member_id: 'alpha', title: 'Draft spec', status: 'done', report: 'Merged spec' }],
    },
    {
      title: 'Implementation',
      acceptance: 'Unit and integration tests green',
      status: 'active',
      rework_note: 'Cover edge case for IME composition',
      tasks: [{ id: 'gt-2', member_id: 'beta', title: 'Implement Inbox', status: 'working' }],
    },
    {
      title: 'Release signoff',
      acceptance: 'Release notes published',
      status: 'pending',
      tasks: [{ id: 'gt-3', member_id: 'alpha', title: 'Tag release', status: 'pending' }],
    },
  ],
  created_at: 1_700_000_000_000,
  updated_at: 1_700_000_010_000,
  ...overrides,
});

const makeRoom = (overrides: Partial<BotRoom> = {}): BotRoom => ({
  id: 'eng',
  name: 'Engineering',
  host_id: 'alpha',
  members: ['alpha', 'beta'],
  version: 2,
  archived: false,
  ...overrides,
});

const makeItem = (overrides: Partial<BotInboxItem> & Pick<BotInboxItem, 'id' | 'group' | 'kind' | 'ref_id' | 'conversation_id' | 'title'>): BotInboxItem => ({
  summary: '',
  created_at: Date.now() - 30_000,
  ...overrides,
});

function makeClient(overrides: Partial<BotClient> = {}): BotClient {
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
    controlMemory: vi.fn(async () => ({ id: 'mem-1', version: 2, status: 'saved' as const })),
    directories: vi.fn(),
    capabilities: vi.fn(),
    suggest: vi.fn(),
    saveBot: vi.fn(),
    saveRoom: vi.fn(),
    stopRoom: vi.fn(async () => ({ ok: true, stopped: 1 })),
    mutateRoomTodos: vi.fn(async () => []),
    mutateRoomBoardTask: vi.fn(async () => []),
    mutateRoomGoal: vi.fn(async () => null),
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

const emptyRecovery = () => () => ({
  load: async () => ({ draft: '', operations: [] }),
  remember: async () => true,
  forget: async () => true,
  saveDraft: async () => {},
  onForget: () => () => {},
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('InboxView unified single-column triage', () => {
  it('groups items under Decide, Fix, Suggest with source eyebrow, filters by source, handles MissingModel/RoomPaused/GoalWaiting/MemoryProposal, and settles quietly on approval', async () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha', color: 'blue' });
    const beta = makeBot({ id: 'beta', name: 'Beta', color: 'green', model_blocked: 'MODEL_UNAVAILABLE' });
    const engRoom = makeRoom({
      idle_paused: true,
      idle_pause_reason: 'Repeated turns paused',
      goal: makeGoal({ waiting_user: true }),
    });
    const approvalTask = task({
      task_id: 't-approve', root_task_id: 't-approve', conversation_id: 'bot:alpha', bot_id: 'alpha',
      target: 'bot:alpha', state: 'waiting_approval', approval_id: 'ap-1', approval_text: 'Run deploy script',
      objective: 'Deploy build', revision: 3,
    });
    const failedTask = task({
      task_id: 't-fail', root_task_id: 't-fail', conversation_id: 'bot:alpha', bot_id: 'alpha',
      target: 'bot:alpha', state: 'failed', objective: 'Sync metrics', result: 'secret-stack-trace', revision: 4,
    });

    const items: BotInboxItem[] = [
      makeItem({ id: 'approval:ap-1', group: 'decide', kind: 'approval', ref_id: 'ap-1', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-approve', title: 'Alpha needs approval', summary: 'Run deploy script' }),
      makeItem({ id: 'goal_waiting:goal-1', group: 'decide', kind: 'goal_waiting', ref_id: 'goal-1', conversation_id: 'room:eng', bot_id: 'alpha', room_id: 'eng', title: 'Ship release candidate', summary: 'Complete design, build, and QA verification.' }),
      makeItem({ id: 'missing_model:beta', group: 'fix', kind: 'missing_model', ref_id: 'beta', conversation_id: 'bot:beta', bot_id: 'beta', title: 'Beta model unavailable', summary: 'MODEL_UNAVAILABLE' }),
      makeItem({ id: 'room_paused:eng', group: 'fix', kind: 'room_paused', ref_id: 'eng', conversation_id: 'room:eng', bot_id: 'alpha', room_id: 'eng', title: 'Engineering paused', summary: 'Repeated turns paused' }),
      makeItem({ id: 'failed:t-fail', group: 'fix', kind: 'failed', ref_id: 't-fail', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-fail', title: 'Alpha failed', summary: 'secret-stack-trace' }),
      makeItem({ id: 'memory_proposal:mem-1', group: 'suggest', kind: 'memory_proposal', ref_id: 'mem-1', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha memory suggestion', summary: 'Prefer concise bullet points' }),
    ];

    const data: BotSnapshot = {
      revision: 10, bots: [alpha, beta], rooms: [engRoom], tasks: [approvalTask, failedTask], messages: [],
      inbox: { count: items.length, decide_count: 2, fix_count: 3, suggest_count: 1, items },
      unread_by_conversation: {},
    };
    const control = vi.fn(async () => true);
    const controlMemory = vi.fn(async () => ({ id: 'mem-1', version: 2, status: 'saved' as const }));
    const mutateRoomGoal = vi.fn(async () => ({ ...makeGoal(), status: 'paused' as const, waiting_user: false }));
    const client = makeClient({ data, control, controlMemory, mutateRoomGoal });
    const onOpenConversation = vi.fn();
    const onJumpToTask = vi.fn();
    const onOpenSettings = vi.fn();
    const { sdk } = createTestUiSdk('agistack.bot');

    const { container, rerender } = render(
      <ActionSessions tasks={data.tasks}>
        <InboxView
          sdk={sdk} data={data} client={client}
          onOpenConversation={onOpenConversation} onJumpToTask={onJumpToTask}
          onClose={vi.fn()} onOpenSettings={onOpenSettings}
        />
      </ActionSessions>,
    );

    // Ordered groups: Decide -> Fix -> Suggest; no raw secret leak; zero nested DeepView boxes
    expect(Array.from(container.querySelectorAll('.bt-inbox-group-head h2')).map((el) => el.textContent))
      .toEqual(['Decide', 'Fix', 'Suggest']);
    expect(container.textContent).not.toContain('secret-stack-trace');
    expect(container.querySelectorAll('.bt-deepview .bt-deepview')).toHaveLength(0);

    // Source filter chips visible when > 1 source and filter items cleanly
    const filterGroup = screen.getByRole('group', { name: 'Filter by source' });
    expect(within(filterGroup).getByRole('button', { name: /All/ })).toHaveAttribute('aria-pressed', 'true');
    const betaChip = within(filterGroup).getByRole('button', { name: /Beta/ });
    fireEvent.click(betaChip);
    expect(betaChip).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByText('Beta model unavailable')).toBeVisible();
    expect(screen.queryByText('Alpha needs approval')).toBeNull();

    // MissingModel opens Bot settings on model section
    fireEvent.click(screen.getByRole('button', { name: 'Configure model' }));
    expect(onOpenSettings).toHaveBeenCalledWith(beta, 'model');
    fireEvent.click(within(filterGroup).getByRole('button', { name: /All/ }));

    // GoalWaiting -> Open group; RoomPaused -> Resume; MemoryProposal -> Remember
    const goalCard = container.querySelector('[data-inbox-id="goal_waiting:goal-1"]') as HTMLElement;
    fireEvent.click(within(goalCard).getByRole('button', { name: 'Open group' }));
    expect(onOpenConversation).toHaveBeenCalledWith('room:eng');

    const pausedCard = container.querySelector('[data-inbox-id="room_paused:eng"]') as HTMLElement;
    fireEvent.click(within(pausedCard).getByRole('button', { name: 'Resume' }));
    await waitFor(() => expect(control).toHaveBeenCalledWith({ action: 'resume_room', task_id: 'eng' }));

    const memCard = container.querySelector('[data-inbox-id="memory_proposal:mem-1"]') as HTMLElement;
    fireEvent.click(within(memCard).getByRole('button', { name: 'Remember' }));
    await waitFor(() => expect(controlMemory).toHaveBeenCalledWith({ bot_id: 'alpha', id: 'mem-1', version: 1, action: 'confirm' }));

    // Quiet 580ms settled badge on approval before collapsing (surviving immediate SSE state transition)
    vi.useFakeTimers();
    const approvalCard = container.querySelector('[data-inbox-id="approval:ap-1"]') as HTMLElement;
    expect(within(approvalCard).getByRole('button', { name: 'View in chat' })).toBeVisible();
    await act(async () => {
      fireEvent.click(within(approvalCard).getByRole('button', { name: 'Approve once' }));
    });
    expect(control).toHaveBeenCalledWith(expect.objectContaining({ action: 'approve', task_id: 't-approve', approval_id: 'ap-1' }));

    const afterSse: BotSnapshot = {
      ...data,
      revision: 11,
      tasks: [{ ...approvalTask, state: 'running', revision: 4 }, failedTask],
      inbox: {
        ...data.inbox!,
        count: data.inbox!.count - 1,
        decide_count: 1,
        items: data.inbox!.items.filter((i) => i.id !== 'approval:ap-1'),
      },
    };
    rerender(
      <ActionSessions tasks={afterSse.tasks}>
        <InboxView
          sdk={sdk} data={afterSse} client={client}
          onOpenConversation={onOpenConversation} onJumpToTask={onJumpToTask}
          onClose={vi.fn()} onOpenSettings={onOpenSettings}
        />
      </ActionSessions>,
    );

    // Settled badge remains visible during 580ms window even after SSE transitions task to running
    const settledCard = container.querySelector('[data-inbox-id="approval:ap-1"]') as HTMLElement;
    expect(settledCard).toBeTruthy();
    expect(within(settledCard).getByText('Approved once')).toBeVisible();
    expect(settledCard.querySelector('.bt-deepview')).toHaveAttribute('data-settled', 'true');

    act(() => { vi.advanceTimersByTime(300); });
    expect(container.querySelector('[data-inbox-id="approval:ap-1"]')).toBeTruthy();

    act(() => { vi.advanceTimersByTime(300); });
    expect(container.querySelector('[data-inbox-id="approval:ap-1"]')).toBeNull();
  });

  it('hides source filter chips when only one source has items', () => {
    const alpha = makeBot();
    const data: BotSnapshot = {
      revision: 2, bots: [alpha], rooms: [], tasks: [], messages: [],
      inbox: {
        count: 1, decide_count: 0, fix_count: 1, suggest_count: 0,
        items: [makeItem({ id: 'missing_model:alpha', group: 'fix', kind: 'missing_model', ref_id: 'alpha', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha model unavailable', summary: 'MODEL_UNAVAILABLE' })],
      },
      unread_by_conversation: {},
    };
    const { sdk } = createTestUiSdk('agistack.bot');
    render(
      <InboxView sdk={sdk} data={data} client={makeClient({ data })}
        onOpenConversation={vi.fn()} onJumpToTask={vi.fn()} onClose={vi.fn()} onOpenSettings={vi.fn()} />,
    );
    expect(screen.queryByRole('group', { name: 'Filter by source' })).toBeNull();
  });

  it('navigates cards with ArrowUp/ArrowDown, respects IME and open modals on Escape, opens chats from Unread tab, and preserves task tree + archive in All tasks', () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const beta = makeBot({ id: 'beta', name: 'Beta' });
    const engRoom = makeRoom();
    const rootTask = task({ task_id: 'root-1', root_task_id: 'root-1', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'waiting_children', objective: 'Audit API surface' });
    const childTask = task({ task_id: 'child-1', root_task_id: 'root-1', parent_task_id: 'root-1', conversation_id: 'bot:alpha', bot_id: 'beta', target: 'bot:beta', state: 'running', objective: 'Check schema contracts' });

    const data: BotSnapshot = {
      revision: 5, bots: [alpha, beta], rooms: [engRoom], tasks: [rootTask, childTask],
      messages: [
        { ...message, message_id: 'm1', conversation_id: 'bot:alpha', from: 'bot:alpha', to: 'user', created_at: Date.now() - 20_000, payload: { ...message.payload, text: 'Latest reply from Alpha' } },
        { ...message, message_id: 'm2', conversation_id: 'room:eng', from: 'bot:beta', to: 'user', created_at: Date.now() - 10_000, payload: { ...message.payload, text: 'Build is ready for review' } },
      ],
      inbox: {
        count: 2, decide_count: 0, fix_count: 2, suggest_count: 0,
        items: [
          makeItem({ id: 'missing_model:alpha', group: 'fix', kind: 'missing_model', ref_id: 'alpha', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha model unavailable', summary: 'MODEL_UNAVAILABLE' }),
          makeItem({ id: 'missing_model:beta', group: 'fix', kind: 'missing_model', ref_id: 'beta', conversation_id: 'bot:beta', bot_id: 'beta', title: 'Beta model unavailable', summary: 'AUTH_ERROR' }),
        ],
      },
      unread_by_conversation: { 'bot:alpha': 2, 'room:eng': 4 },
    };

    const onOpenConversation = vi.fn();
    const onClose = vi.fn();
    const { sdk } = createTestUiSdk('agistack.bot');
    const { container } = render(
      <InboxView sdk={sdk} data={data} client={makeClient({ data })}
        onOpenConversation={onOpenConversation} onJumpToTask={vi.fn()} onClose={onClose} onOpenSettings={vi.fn()} />,
    );

    const card1 = container.querySelector('[data-inbox-id="missing_model:alpha"]') as HTMLElement;
    const card2 = container.querySelector('[data-inbox-id="missing_model:beta"]') as HTMLElement;
    fireEvent.keyDown(document, { key: 'ArrowDown' });
    expect(card1).toHaveFocus();
    fireEvent.keyDown(document, { key: 'ArrowDown' });
    expect(card2).toHaveFocus();
    fireEvent.keyDown(document, { key: 'ArrowUp' });
    expect(card1).toHaveFocus();

    // IME composition, aria-modal dialog, and native <dialog open> all block Escape
    fireEvent.keyDown(document, { key: 'Escape', isComposing: true });
    expect(onClose).not.toHaveBeenCalled();

    const modal = document.createElement('div');
    modal.setAttribute('role', 'dialog');
    modal.setAttribute('aria-modal', 'true');
    document.body.appendChild(modal);
    try {
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(onClose).not.toHaveBeenCalled();
    } finally {
      modal.remove();
    }

    const nativeDialog = document.createElement('dialog');
    nativeDialog.setAttribute('open', '');
    document.body.appendChild(nativeDialog);
    try {
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(onClose).not.toHaveBeenCalled();
    } finally {
      nativeDialog.remove();
    }

    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);

    // Unread tab opens chat
    fireEvent.click(screen.getByRole('button', { name: /Unread/ }));
    expect(screen.getByText('Latest reply from Alpha')).toBeVisible();
    expect(screen.getByText('Build is ready for review')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: /Engineering/ }));
    expect(onOpenConversation).toHaveBeenCalledWith('room:eng');

    // All tasks preserves search + delegation tree + TaskArchive + detail Escape
    fireEvent.click(screen.getByRole('button', { name: /All tasks/ }));
    expect(screen.getByText('Audit API surface')).toBeVisible();
    expect(screen.getByText('Check schema contracts')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Task history' })).toBeVisible();

    const searchInput = screen.getByPlaceholderText('Search tasks or assignees');
    searchInput.focus();
    fireEvent.keyDown(searchInput, { key: 'ArrowDown' });
    expect(searchInput).toHaveFocus();
    fireEvent.keyDown(searchInput, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);

    fireEvent.change(searchInput, { target: { value: 'nonexistent-xyz' } });
    expect(screen.getByText('No matching tasks')).toBeVisible();
    fireEvent.change(searchInput, { target: { value: '' } });
    fireEvent.click(screen.getByText('Audit API surface'));
    expect(screen.getByRole('button', { name: 'Follow up' })).toBeVisible();
    (document.activeElement as HTMLElement | null)?.blur();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.getByPlaceholderText('Search tasks or assignees')).toBeVisible();
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('handles workspace_choice, policy_block, question, unknown, memory rejection, and cleans up settle timers on unmount', async () => {
    const alpha = makeBot();
    const wsTask = task({ task_id: 't-ws', root_task_id: 't-ws', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'waiting_input', objective: 'Pick repo', workspace_choices: [{ id: 'ws-1', label: 'Primary repo' }], revision: 2 });
    const policyTask = task({ task_id: 't-pol', root_task_id: 't-pol', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'waiting_input', objective: 'Run tests', blocked_tool: 'bash', failure: { code: 'BOT_POLICY_DENIED', domain: 'permission', severity: 'error', effect: 'none', actions: [], diagnostic_id: 'd-1' }, revision: 3 });
    const unknownTask = task({ task_id: 't-unk', root_task_id: 't-unk', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'unknown', objective: 'Verify deploy', revision: 4 });
    const questionTask = task({ task_id: 't-q', root_task_id: 't-q', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'waiting_input', objective: 'Clarify scope', revision: 5 });

    const items: BotInboxItem[] = [
      makeItem({ id: 'workspace_choice:t-ws', group: 'decide', kind: 'workspace_choice', ref_id: 't-ws', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-ws', title: 'Alpha needs a workspace', summary: 'Pick repo' }),
      makeItem({ id: 'policy_block:t-pol', group: 'decide', kind: 'policy_block', ref_id: 't-pol', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-pol', title: 'Alpha blocked on bash', summary: 'BOT_POLICY_DENIED' }),
      makeItem({ id: 'question:t-q', group: 'decide', kind: 'question', ref_id: 't-q', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-q', title: 'Alpha has a question', summary: 'Which environment should I target?' }),
      makeItem({ id: 'unknown:t-unk', group: 'fix', kind: 'unknown', ref_id: 't-unk', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-unk', title: 'Alpha outcome needs review', summary: 'Verify deploy' }),
      makeItem({ id: 'memory_proposal:mem-2', group: 'suggest', kind: 'memory_proposal', ref_id: 'mem-2', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha memory suggestion', summary: 'Use TypeScript strict mode' }),
    ];
    const data: BotSnapshot = {
      revision: 8, bots: [alpha], rooms: [], tasks: [wsTask, policyTask, questionTask, unknownTask], messages: [],
      inbox: { count: items.length, decide_count: 3, fix_count: 1, suggest_count: 1, items },
      unread_by_conversation: {},
    };
    const control = vi.fn(async () => true);
    const controlMemory = vi.fn(async () => ({ id: 'mem-2', version: 2, status: 'deleted' as const }));
    const onOpenSettings = vi.fn();
    const onReplyTask = vi.fn();
    const { sdk } = createTestUiSdk('agistack.bot');

    const view = render(
      <ActionSessions tasks={data.tasks}>
        <InboxView
          sdk={sdk} data={data} client={makeClient({ data, control, controlMemory })}
          onOpenConversation={vi.fn()} onJumpToTask={vi.fn()} onClose={vi.fn()}
          onOpenSettings={onOpenSettings} onReplyTask={onReplyTask}
        />
      </ActionSessions>,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Primary repo' }));
    await waitFor(() => expect(control).toHaveBeenCalledWith(expect.objectContaining({ action: 'select_workspace', task_id: 't-ws', text: 'ws-1' })));

    fireEvent.click(screen.getByRole('button', { name: 'Review permissions' }));
    expect(onOpenSettings).toHaveBeenCalledWith(alpha, 'permissions');

    expect(screen.getByText('Which environment should I target?')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Reply in chat' }));
    expect(onReplyTask).toHaveBeenCalledWith(questionTask);
    expect(screen.getByRole('button', { name: 'Confirm outcome' })).toBeDisabled();

    vi.useFakeTimers();
    const memCard = view.container.querySelector('[data-inbox-id="memory_proposal:mem-2"]') as HTMLElement;
    await act(async () => { fireEvent.click(within(memCard).getByRole('button', { name: 'Dismiss' })); });
    expect(controlMemory).toHaveBeenCalledWith({ bot_id: 'alpha', id: 'mem-2', version: 1, action: 'delete' });
    expect(within(memCard).getByText('Rejected')).toBeVisible();
    view.unmount();
    act(() => { vi.advanceTimersByTime(1000); });
  });
});

describe('GoalIslandPod & client room mutations', () => {
  it('renders GoalIslandPod compact pill and expanded step-dot stepper, previews stages, and triggers pause, resume, stop, clear, and stopRoom', async () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const beta = makeBot({ id: 'beta', name: 'Beta' });
    const onMutateGoal = vi.fn(async () => null);
    const onStopRoom = vi.fn(async () => ({ ok: true, stopped: 1 }));

    const { rerender } = render(
      <GoalIslandPod room={makeRoom({ goal: makeGoal({ status: 'active', current_stage: 1 }) })}
        members={[alpha, beta]} onMutateGoal={onMutateGoal} onStopRoom={onStopRoom} />,
    );

    const trigger = screen.getByRole('button', { name: /Ship release candidate/ });
    expect(within(trigger).getByText('2/3')).toBeVisible();
    fireEvent.click(trigger);

    const panel = screen.getByRole('region', { name: 'Group goal' });
    expect(within(panel).getByText(/Stage 2: Implementation/)).toBeVisible();
    expect(within(panel).getByText('Unit and integration tests green')).toBeVisible();
    expect(within(panel).getByText('Cover edge case for IME composition')).toBeVisible();
    expect(within(panel).getByText('Implement Inbox')).toBeVisible();

    const step1 = within(panel).getByRole('button', { name: '1. Design spec' });
    expect(step1).toHaveAttribute('data-stage-status', 'passed');
    fireEvent.click(step1);
    expect(within(panel).getByText(/Stage 1: Design spec/)).toBeVisible();
    expect(within(panel).getByText('Signed off in doc v2')).toBeVisible();

    const pauseBtn = within(panel).getByRole('button', { name: 'Pause' });
    const stopRoomBtn = within(panel).getByRole('button', { name: 'Stop room' });
    fireEvent.click(pauseBtn);
    await waitFor(() => {
      expect(onMutateGoal).toHaveBeenCalledWith({ room_id: 'eng', action: 'pause' });
      expect(stopRoomBtn).toBeEnabled();
    });

    fireEvent.click(stopRoomBtn);
    await waitFor(() => {
      expect(onStopRoom).toHaveBeenCalledWith('eng');
      expect(stopRoomBtn).toBeEnabled();
    });

    rerender(<GoalIslandPod room={makeRoom({ goal: makeGoal({ status: 'paused', waiting_user: false }) })} members={[alpha, beta]} onMutateGoal={onMutateGoal} onStopRoom={onStopRoom} />);
    const resumeBtn = screen.getByRole('button', { name: 'Resume' });
    const stopBtn = screen.getByRole('button', { name: 'Stop' });
    fireEvent.click(resumeBtn);
    await waitFor(() => {
      expect(onMutateGoal).toHaveBeenCalledWith({ room_id: 'eng', action: 'resume' });
      expect(stopBtn).toBeEnabled();
    });

    fireEvent.click(stopBtn);
    await waitFor(() => {
      expect(onMutateGoal).toHaveBeenCalledWith({ room_id: 'eng', action: 'stop' });
      expect(stopBtn).toBeEnabled();
    });

    rerender(<GoalIslandPod room={makeRoom({ goal: makeGoal({ status: 'stopped', waiting_user: false }) })} members={[alpha, beta]} onMutateGoal={onMutateGoal} onStopRoom={onStopRoom} />);
    const clearBtn = screen.getByRole('button', { name: 'Clear' });
    fireEvent.click(clearBtn);
    await waitFor(() => {
      expect(onMutateGoal).toHaveBeenCalledWith({ room_id: 'eng', action: 'clear' });
      expect(clearBtn).toBeEnabled();
    });
  });

  it('hosts GoalIslandPod inside HeaderIsland and routes goal mutation errors to client.setError', async () => {
    const alpha = makeBot();
    const room = makeRoom({ goal: makeGoal({ status: 'active' }) });
    const setError = vi.fn();
    const mutateRoomGoal = vi.fn(async () => { throw Object.assign(new Error('Conflict'), { status: 409 }); });
    render(
      <HeaderIsland
        room={room} members={[alpha]} tasks={[]} client={makeClient({ mutateRoomGoal, setError })}
        detailsOpen={false} onToggleDetails={vi.fn()} onOpenSettings={vi.fn()}
        onInspectTask={vi.fn()} onSelectConversation={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole('button', { name: /Ship release candidate/ }));
    const pauseBtn = screen.getByRole('button', { name: 'Pause' });
    fireEvent.click(pauseBtn);
    await waitFor(() => expect(mutateRoomGoal).toHaveBeenCalledWith({ room_id: 'eng', action: 'pause' }));
    await waitFor(() => {
      expect(setError).toHaveBeenCalledTimes(1);
      expect(pauseBtn).toBeEnabled();
    });
  });

  it('supports client.mutateRoomTodos, mutateRoomBoardTask, and mutateRoomGoal with optimistic room updates', async () => {
    const initial: BotSnapshot = {
      revision: 1, bots: [makeBot()], rooms: [makeRoom()], tasks: [], messages: [],
      inbox: { count: 0, decide_count: 0, fix_count: 0, suggest_count: 0, items: [] },
    };
    const nextGoal = makeGoal({ status: 'paused', waiting_user: false });
    const fetch = vi.fn(async (path: string, init?: RequestInit) => {
      if (path === '/snapshot' || path.startsWith('/events')) return initial;
      if (path === '/rooms/todos' && init?.method === 'POST') return [{ id: 'td-1', text: 'Ship docs', done: false, created_by: 'user', created_at: 1 }];
      if (path === '/rooms/tasks' && init?.method === 'POST') return [{ id: 'bt-1', member_id: 'alpha', objective: 'Run QA', status: 'active', progress: '', result: '', created_at: 1, updated_at: 1 }];
      if (path === '/rooms/goal' && init?.method === 'POST') return nextGoal;
      return [];
    });
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });
    const { result } = renderHook(() => useBotClient(sdk), {
      wrapper: ({ children }) => <RecoveryProvider value={emptyRecovery()}>{children}</RecoveryProvider>,
    });

    await waitFor(() => expect(result.current.data?.rooms).toHaveLength(1));
    await act(async () => { await result.current.mutateRoomTodos({ room_id: 'eng', action: 'add', text: 'Ship docs' }); });
    expect(result.current.data?.rooms[0].todos?.[0].text).toBe('Ship docs');

    await act(async () => { await result.current.mutateRoomBoardTask({ room_id: 'eng', action: 'open', member_id: 'alpha', objective: 'Run QA' }); });
    expect(result.current.data?.rooms[0].board_tasks?.[0].objective).toBe('Run QA');

    await act(async () => { await result.current.mutateRoomGoal({ room_id: 'eng', action: 'pause' }); });
    expect(result.current.data?.rooms[0].goal?.status).toBe('paused');
  });

  it('wires InboxView into BotWorkspace with notificationButton and collapsed sidebar expand button', async () => {
    window.localStorage.clear();
    const alpha = makeBot();
    const snap: BotSnapshot = {
      revision: 1, bots: [alpha], rooms: [], tasks: [], messages: [], sections: [],
      inbox: {
        count: 1, decide_count: 0, fix_count: 1, suggest_count: 0,
        items: [makeItem({ id: 'missing_model:alpha', group: 'fix', kind: 'missing_model', ref_id: 'alpha', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha model unavailable', summary: 'MODEL_UNAVAILABLE' })],
      },
      unread_by_conversation: {},
    };
    const fetch = vi.fn(async (p: string) => (p === '/snapshot' || p.startsWith('/events') ? snap : []));
    const { sdk } = createTestUiSdk('agistack.bot', { fetch });
    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn(), notificationButton: <button type="button">Notifications</button> }} />
      </RecoveryProvider>,
    );

    await screen.findByRole('button', { name: 'Alpha' });
    fireEvent.click(screen.getByRole('button', { name: 'Task center' }));

    const inboxRegion = screen.getByRole('region', { name: 'Task center' });
    expect(within(inboxRegion).getByRole('button', { name: 'Notifications' })).toBeVisible();
    expect(within(inboxRegion).getByRole('button', { name: /Needs you/ })).toHaveAttribute('aria-pressed', 'true');
    expect(within(inboxRegion).getByText('Alpha model unavailable')).toBeVisible();

    fireEvent.click(screen.getByRole('button', { name: 'Switch to compact rail' }));
    fireEvent.click(screen.getByRole('button', { name: 'Hide sidebar' }));
    expect(within(inboxRegion).getByRole('button', { name: 'Expand sidebar' })).toBeVisible();
    fireEvent.click(within(inboxRegion).getByRole('button', { name: 'Expand sidebar' }));
    expect(screen.getByRole('navigation')).toHaveAttribute('data-mode', 'wide');
    window.localStorage.clear();
  });
});

describe('Task 9 review regression guards', () => {
  it('defers /history fetch in InboxAllTasks until Task details <details> is expanded', async () => {
    const alpha = makeBot();
    const runTask = task({ task_id: 't-hist', root_task_id: 't-hist', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'running', objective: 'Trace history' });
    const data: BotSnapshot = {
      revision: 3, bots: [alpha], rooms: [], tasks: [runTask], messages: [],
      inbox: { count: 0, decide_count: 0, fix_count: 0, suggest_count: 0, items: [] },
    };
    const page = vi.fn(async () => []);
    const { sdk } = createTestUiSdk('agistack.bot');
    const { container } = render(
      <InboxView
        sdk={sdk} data={data} client={makeClient({ data, page })}
        onOpenConversation={vi.fn()} onJumpToTask={vi.fn()} onClose={vi.fn()} onOpenSettings={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /All tasks/ }));
    fireEvent.click(screen.getByText('Trace history'));
    expect(screen.getByText('Task details')).toBeVisible();
    expect(page).not.toHaveBeenCalled();

    const details = container.querySelector('details') as HTMLDetailsElement;
    details.open = true;
    fireEvent(details, new Event('toggle'));
    await waitFor(() =>
      expect(page).toHaveBeenCalledWith(
        '/history?conversation_id=bot%3Aalpha&task_id=t-hist',
        undefined,
        expect.any(AbortSignal),
      ),
    );
  });

  it('localizes InboxItemCard headings in zh-CN and omits hardcoded English titles in deriveFallbackInboxItems', () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const beta = makeBot({ id: 'beta', name: 'Beta', model_blocked: 'MODEL_UNAVAILABLE' });
    const room = makeRoom({ idle_paused: false, goal: makeGoal({ title: '发布候选版', waiting_user: true }) });
    const failedTask = task({ task_id: 't-f', root_task_id: 't-f', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'failed', objective: '检查报告', revision: 1 });
    const fallbackItems = deriveFallbackInboxItems({
      revision: 1, bots: [alpha, beta], rooms: [makeRoom({ idle_paused: true, goal: makeGoal({ title: '发布候选版', waiting_user: true }) })],
      tasks: [failedTask], messages: [],
    });
    expect(fallbackItems.find((i) => i.kind === 'failed')?.title).toBe('');
    expect(fallbackItems.find((i) => i.kind === 'missing_model')?.title).toBe('');
    expect(fallbackItems.find((i) => i.kind === 'room_paused')?.title).toBe('');
    expect(fallbackItems.find((i) => i.kind === 'goal_waiting')?.title).toBe('发布候选版');

    const items: BotInboxItem[] = [
      makeItem({ id: 'question:q1', group: 'decide', kind: 'question', ref_id: 'q1', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha has a question', summary: '需要确认方案' }),
      makeItem({ id: 'workspace_choice:w1', group: 'decide', kind: 'workspace_choice', ref_id: 'w1', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha needs a workspace', summary: '选择目录' }),
      makeItem({ id: 'policy_block:p1', group: 'decide', kind: 'policy_block', ref_id: 'p1', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha blocked on bash', summary: 'POLICY_DENIED' }),
      makeItem({ id: 'goal_waiting:goal-1', group: 'decide', kind: 'goal_waiting', ref_id: 'goal-1', conversation_id: 'room:eng', bot_id: 'alpha', room_id: 'eng', title: '发布候选版', summary: '完成发布' }),
      makeItem({ id: 'missing_model:beta', group: 'fix', kind: 'missing_model', ref_id: 'beta', conversation_id: 'bot:beta', bot_id: 'beta', title: 'Beta model unavailable', summary: 'MODEL_UNAVAILABLE' }),
      makeItem({ id: 'room_paused:eng', group: 'fix', kind: 'room_paused', ref_id: 'eng', conversation_id: 'room:eng', bot_id: 'alpha', room_id: 'eng', title: 'Engineering paused', summary: '自动暂停' }),
      makeItem({ id: 'failed:t-f', group: 'fix', kind: 'failed', ref_id: 't-f', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-f', title: 'Alpha failed', summary: '' }),
      makeItem({ id: 'memory_proposal:m1', group: 'suggest', kind: 'memory_proposal', ref_id: 'm1', conversation_id: 'bot:alpha', bot_id: 'alpha', title: 'Alpha memory suggestion', summary: '偏好简洁回复' }),
    ];
    const data: BotSnapshot = {
      revision: 2, bots: [alpha, beta], rooms: [room], tasks: [failedTask], messages: [],
      inbox: { count: items.length, decide_count: 4, fix_count: 3, suggest_count: 1, items },
    };
    const { sdk } = createTestUiSdk('agistack.bot', { scope: { locale: 'zh-CN' } });
    render(
      <UiSurfaceProvider value={{
        i18n: { locale: 'zh-CN', t: (k: string) => k, formatDuration: (ms: number) => `${ms}ms`, formatRelativeTime: (ts: number) => String(ts) },
        Outlet: ({ children, fallback }) => children ?? fallback ?? null,
      }}>
        <InboxView
          sdk={sdk} data={data} client={makeClient({ data })}
          onOpenConversation={vi.fn()} onJumpToTask={vi.fn()} onClose={vi.fn()} onOpenSettings={vi.fn()}
        />
      </UiSurfaceProvider>,
    );

    expect(screen.getByText('Alpha 向你提问')).toBeVisible();
    expect(screen.getByText('请选择本次任务的工作区')).toBeVisible();
    expect(screen.getByText('需要检查工具权限')).toBeVisible();
    expect(screen.getByText('发布候选版')).toBeVisible();
    expect(screen.getByText('Beta 的模型不可用')).toBeVisible();
    expect(screen.getByText('群聊已暂停')).toBeVisible();
    expect(screen.getByText('Alpha 执行失败')).toBeVisible();
    expect(screen.getByText('Alpha 的记忆建议')).toBeVisible();
    expect(screen.queryByText('Alpha has a question')).toBeNull();
    expect(screen.queryByText('Beta model unavailable')).toBeNull();
    expect(screen.queryByText('Engineering paused')).toBeNull();
    expect(screen.queryByText('Alpha failed')).toBeNull();
    expect(screen.queryByText('Alpha memory suggestion')).toBeNull();
  });

  it('ignores Escape when canClose is false while still closing All tasks detail on Escape', () => {
    const alpha = makeBot();
    const runTask = task({ task_id: 't-1', root_task_id: 't-1', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'running', objective: 'Inspect logs' });
    const data: BotSnapshot = {
      revision: 1, bots: [alpha], rooms: [], tasks: [runTask], messages: [],
      inbox: { count: 0, decide_count: 0, fix_count: 0, suggest_count: 0, items: [] },
    };
    const onClose = vi.fn();
    const { sdk } = createTestUiSdk('agistack.bot');
    render(
      <InboxView
        sdk={sdk} data={data} client={makeClient({ data })} canClose={false}
        onOpenConversation={vi.fn()} onJumpToTask={vi.fn()} onClose={onClose} onOpenSettings={vi.fn()}
      />,
    );

    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onClose).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: /All tasks/ }));
    fireEvent.click(screen.getByText('Inspect logs'));
    expect(screen.getByRole('button', { name: 'Follow up' })).toBeVisible();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.getByPlaceholderText('Search tasks or assignees')).toBeVisible();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('never renders orphan eyebrows on transient state skew for room_paused, workspace_choice, policy_block, and question', () => {
    const alpha = makeBot();
    const resumedRoom = makeRoom({ idle_paused: false });
    const staleWs = task({ task_id: 't-ws-stale', root_task_id: 't-ws-stale', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'running', objective: 'Pick repo', workspace_choices: [{ id: 'w1', label: 'Repo' }] });
    const supersededPolicy = task({ task_id: 't-pol-old', root_task_id: 't-pol-old', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'waiting_input', successor_id: 't-next', objective: 'Run cmd', blocked_tool: 'bash' });
    const customPendingQ = task({ task_id: 't-q-custom', root_task_id: 't-q-custom', conversation_id: 'bot:alpha', bot_id: 'alpha', target: 'bot:alpha', state: 'waiting_input', pending_control: 'unknown_mode', objective: 'Clarify' });

    const items: BotInboxItem[] = [
      makeItem({ id: 'room_paused:eng', group: 'fix', kind: 'room_paused', ref_id: 'eng', conversation_id: 'room:eng', bot_id: 'alpha', room_id: 'eng', title: '', summary: 'Paused' }),
      makeItem({ id: 'workspace_choice:t-ws-stale', group: 'decide', kind: 'workspace_choice', ref_id: 't-ws-stale', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-ws-stale', title: '', summary: 'Pick repo' }),
      makeItem({ id: 'policy_block:t-pol-old', group: 'decide', kind: 'policy_block', ref_id: 't-pol-old', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-pol-old', title: '', summary: 'bash' }),
      makeItem({ id: 'question:t-q-custom', group: 'decide', kind: 'question', ref_id: 't-q-custom', conversation_id: 'bot:alpha', bot_id: 'alpha', task_id: 't-q-custom', title: '', summary: 'Clarify?' }),
    ];
    const data: BotSnapshot = {
      revision: 4, bots: [alpha], rooms: [resumedRoom], tasks: [staleWs, supersededPolicy, customPendingQ], messages: [],
      inbox: { count: items.length, decide_count: 3, fix_count: 1, suggest_count: 0, items },
    };
    const { sdk } = createTestUiSdk('agistack.bot');
    const { container } = render(
      <InboxView
        sdk={sdk} data={data} client={makeClient({ data })}
        onOpenConversation={vi.fn()} onJumpToTask={vi.fn()} onClose={vi.fn()} onOpenSettings={vi.fn()}
      />,
    );

    for (const item of items) {
      const article = container.querySelector(`[data-inbox-id="${item.id}"]`) as HTMLElement;
      expect(article).toBeTruthy();
      expect(article.querySelector('.bt-deepview')).toBeTruthy();
    }
  });
});

