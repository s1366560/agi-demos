import '@testing-library/jest-dom/vitest';
import { UiSurfaceProvider, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { createRef } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ActionSessions } from './ActionSessions';
import { draftBot, type BotClient } from './client';
import { Conversation } from './Conversation';
import { message, task } from './fixtures';
import { GroupDetails } from './GroupDetails';
import { HeaderIsland } from './HeaderIsland';
import { Inspector } from './Inspector';
import { RecoveryActions } from './RecoveryActions';
import { ThreadRow } from './ThreadRows';

import type { BotControl } from '@agistack/bot-contracts/generated/BotControl';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { Outbox } from './useOutbox';

const chief: BotDefinition = { ...draftBot(), id: 'chief', name: 'Chief', color: 'blue', is_main: true };
const coder: BotDefinition = { ...draftBot(), id: 'coder', name: 'Coder', color: 'green' };
const activeRoom: BotRoom = {
  id: 'eng',
  name: 'Engineering',
  host_id: 'chief',
  members: ['chief', 'coder'],
  version: 2,
  archived: false,
};

function makeClient(overrides: Partial<BotClient> = {}): BotClient {
  const control = vi.fn(async (_cmd: BotControl) => true);
  const stopRoom = vi.fn(async (_roomId: string, _memberId?: string) => ({ ok: true, stopped: 1 }));
  return {
    notices: {} as BotClient['notices'],
    checkControls: vi.fn(),
    unchecked: 0,
    missing: false,
    setMissing: vi.fn(),
    getLocale: () => 'en',
    memoryUpdatedAt: 0,
    page: vi.fn(async () => []),
    data: null,
    syncing: false,
    offline: '',
    error: '',
    setError: vi.fn(),
    refresh: vi.fn(async () => null),
    control,
    stopRoom,
    operation: vi.fn(async () => ({ operation_id: 'op', status: 'completed' })),
    reconnected: 0,
    memories: vi.fn(async () => []),
    controlMemory: vi.fn(async () => ({ id: 'm1', version: 1, status: 'saved' })),
    directories: vi.fn(async () => ({ path: '.', parent: null, directories: [] })),
    capabilities: vi.fn(async () => ({ root: '.', tools: [], targets: [] })),
    suggest: vi.fn(async (b) => b),
    bootstrap: vi.fn(async () => chief),
    saveSections: vi.fn(async () => []),
    releasePrivacy: vi.fn(async () => []),
    saveBot: vi.fn(async (b) => b),
    saveRoom: vi.fn(async (r) => r),
    mutateRoomTodos: vi.fn(async () => []),
    mutateRoomBoardTask: vi.fn(async () => []),
    mutateRoomGoal: vi.fn(async () => null),
    acpFiles: vi.fn(async () => []),
    previewAcp: vi.fn(async () => ({ root: '.', files: [], total_bytes: 0 })),
    send: vi.fn(async () => ({ message_id: 'm1', request_id: 'r1', task_id: 't1' })),
    memoriesByScope: vi.fn(async () => []),
    memoryJournal: vi.fn(async () => []),
    undoMemory: vi.fn(async () => ({
      id: 'j1',
      scope: 'bot',
      scope_id: 'chief',
      action: 'add',
      summary: '',
      created_at: 0,
    })),
    searchMessages: vi.fn(async () => []),
    listSideChats: vi.fn(async () => []),
    askSideChat: vi.fn(async () => ({
      id: 's1',
      bot_id: 'chief',
      question: '',
      answer: '',
      created_at: 0,
    })),
    deleteSideChat: vi.fn(async () => ({ ok: true })),
    newPart: vi.fn(async () => ({ ok: true })),
    usageReport: vi.fn(async () => ({
      range: '7d',
      total_tokens: 0,
      input_tokens: 0,
      output_tokens: 0,
      task_count: 0,
      by_bot: [],
      by_model: [],
      daily: [],
    })),
    batchModels: vi.fn(async () => ({ updated: [], skipped: [] })),
    routines: vi.fn(async () => []),
    saveRoutine: vi.fn(async (r) => r),
    controlRoutine: vi.fn(async (r) => ({
      id: r.routine_id,
      name: '',
      bot_id: 'chief',
      conversation_id: 'bot:chief',
      prompt: '',
      schedule: { kind: 'daily', hour: 9, minute: 0, timezone: 'UTC' },
      enabled: true,
      version: 1,
      created_at: 0,
      updated_at: 0,
    })),
    runs: vi.fn(async () => []),
    ...overrides,
  } as BotClient;
}

function makeOutbox(): Outbox {
  return {
    draft: { text: '' },
    setDraft: vi.fn(),
    items: [],
    send: vi.fn(),
    retry: vi.fn(),
    discard: vi.fn(),
    requiresWorkspace: false,
    requiresAcp: false,
  } as unknown as Outbox;
}

describe('LT-03 ordinary Bot UI stop, cancelled, and recovery receipt display', () => {
  afterEach(() => {
    cleanup();
    document.documentElement.lang = 'en';
    vi.restoreAllMocks();
  });

  it('keeps Stopping indicator visible while cancelling and collapses stale task.cancel once cancelled', async () => {
    const cancelEvent: BotEnvelope = {
      ...message,
      message_id: 'ev-cancel-req',
      seq: 2,
      type: 'task.cancel',
      from: 'user',
      to: 'bot:chief',
      conversation_id: 'bot:chief',
      task_id: 'dm-1',
      root_task_id: 'dm-1',
      visible: true,
      payload: { text: '', objective: '', deliverables: [] },
    };
    const cancelledEvent: BotEnvelope = {
      ...message,
      message_id: 'ev-cancelled',
      seq: 3,
      type: 'task.cancelled',
      from: 'bot:chief',
      to: 'user',
      conversation_id: 'bot:chief',
      task_id: 'dm-1',
      root_task_id: 'dm-1',
      visible: true,
      payload: { text: '', objective: '', deliverables: [] },
    };

    const cancellingTask = task({
      task_id: 'dm-1',
      root_task_id: 'dm-1',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'cancelling',
      revision: 5,
    });
    const control = vi.fn(async () => true);
    const client = makeClient({ control });

    const cancellingSnap: BotSnapshot = {
      revision: 2,
      bots: [chief, coder],
      rooms: [],
      tasks: [cancellingTask],
      messages: [cancelEvent],
    };

    const { rerender } = render(
      <Conversation
        data={cancellingSnap}
        conversation="bot:chief"
        bot={chief}
        tasks={cancellingSnap.tasks}
        messages={cancellingSnap.messages}
        authorized={[coder]}
        mentions={[]}
        client={client}
        input={createRef<HTMLTextAreaElement>()}
        outbox={makeOutbox()}
        foreground
        exchange={vi.fn()}
        select={vi.fn()}
        settings={vi.fn()}
        bookmarks={new Map()}
        workspace={vi.fn()}
        clearOnce={vi.fn()}
        library={vi.fn()}
        inspect={vi.fn()}
        reply={vi.fn()}
        edit={vi.fn()}
        connections={vi.fn()}
      />,
    );

    const log = within(screen.getByRole('log'));
    expect(log.getByText('Cancellation requested. Awaiting confirmation.')).toBeVisible();
    const stopBtn = log.getByRole('button', { name: 'Stop' });
    expect(stopBtn).toBeDisabled();
    expect(stopBtn).toHaveTextContent('Stopping…');
    fireEvent.click(stopBtn);
    expect(control).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'cancel' }));

    const cancelledTask = task({
      ...cancellingTask,
      state: 'cancelled',
      revision: 6,
    });
    const cancelledSnap: BotSnapshot = {
      revision: 3,
      bots: [chief, coder],
      rooms: [],
      tasks: [cancelledTask],
      messages: [cancelEvent, cancelledEvent],
    };

    rerender(
      <Conversation
        data={cancelledSnap}
        conversation="bot:chief"
        bot={chief}
        tasks={cancelledSnap.tasks}
        messages={cancelledSnap.messages}
        authorized={[coder]}
        mentions={[]}
        client={client}
        input={createRef<HTMLTextAreaElement>()}
        outbox={makeOutbox()}
        foreground
        exchange={vi.fn()}
        select={vi.fn()}
        settings={vi.fn()}
        bookmarks={new Map()}
        workspace={vi.fn()}
        clearOnce={vi.fn()}
        library={vi.fn()}
        inspect={vi.fn()}
        reply={vi.fn()}
        edit={vi.fn()}
        connections={vi.fn()}
      />,
    );

    expect(log.queryByText('Cancellation requested. Awaiting confirmation.')).toBeNull();
    expect(log.getByText('Cancelled')).toBeVisible();
    expect(log.queryByRole('button', { name: 'Stop' })).toBeNull();
  });

  it('localizes Stopped text on room task.cancelled rows for Chinese locale', () => {
    const stoppedEvent: BotEnvelope = {
      ...message,
      message_id: 'ev-room-stop',
      type: 'task.cancelled',
      from: 'bot:chief',
      to: 'user',
      conversation_id: 'room:eng',
      visible: true,
      payload: { text: 'Stopped', objective: '', deliverables: [] },
    };

    render(
      <UiSurfaceProvider
        value={{
          i18n: {
            locale: 'zh-CN',
            t: (key) => key,
            formatDuration: (ms) => `${ms}ms`,
            formatRelativeTime: (ts) => new Date(ts).toLocaleString(),
          },
          Outlet: ({ children, fallback }) => children ?? fallback ?? null,
        }}
      >
        <ThreadRow
          event={stoppedEvent}
          bots={[chief, coder]}
          room={activeRoom}
          reply={vi.fn()}
          exchange={vi.fn()}
        />
      </UiSurfaceProvider>,
    );

    expect(screen.getByText('已停止')).toBeVisible();
    expect(screen.queryByText('Stopped')).toBeNull();
  });

  it('disables HeaderIsland Stop while in-flight or cancelling and preserves exact cancel payload', async () => {
    let resolveCancel!: (ok: boolean) => void;
    const control = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveCancel = resolve;
        }),
    );
    const client = makeClient({ control });
    const runningTask = task({
      task_id: 'dm-run',
      root_task_id: 'dm-run',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'running',
      revision: 8,
    });

    const { rerender } = render(
      <HeaderIsland
        bot={chief}
        members={[]}
        tasks={[runningTask]}
        client={client}
        detailsOpen={false}
        onToggleDetails={vi.fn()}
        onOpenSettings={vi.fn()}
        onInspectTask={vi.fn()}
        onSelectConversation={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /1 task running/i }));
    const stopBtn = screen.getByRole('button', { name: 'Stop' });
    fireEvent.click(stopBtn);
    fireEvent.click(stopBtn);

    expect(control).toHaveBeenCalledTimes(1);
    expect(control).toHaveBeenCalledWith({
      action: 'cancel',
      task_id: 'dm-run',
      expected_revision: 8,
    });
    expect(stopBtn).toBeDisabled();
    expect(stopBtn).toHaveTextContent('Stopping…');

    resolveCancel(true);
    await waitFor(() => expect(stopBtn).toBeEnabled());

    rerender(
      <HeaderIsland
        bot={chief}
        members={[]}
        tasks={[{ ...runningTask, state: 'cancelling', revision: 9 }]}
        client={client}
        detailsOpen={false}
        onToggleDetails={vi.fn()}
        onOpenSettings={vi.fn()}
        onInspectTask={vi.fn()}
        onSelectConversation={vi.fn()}
      />,
    );

    expect(screen.getByRole('button', { name: 'Stop' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Stop' })).toHaveTextContent('Stopping…');
  });

  it('disables GroupDetails Stop all and per-member Stop while tasks are cancelling', () => {
    const stopRoom = vi.fn(async () => ({ ok: true, stopped: 0 }));
    const client = makeClient({ stopRoom });
    const cancellingMemberTask = task({
      task_id: 'room-cancelling',
      root_task_id: 'room-cancelling',
      conversation_id: 'room:eng',
      bot_id: 'coder',
      target: 'bot:coder',
      state: 'cancelling',
      revision: 4,
    });

    render(
      <GroupDetails
        room={activeRoom}
        members={[chief, coder]}
        allBots={[chief, coder]}
        tasks={[cancellingMemberTask]}
        client={client}
        onOpenEditor={vi.fn()}
      />,
    );

    const stopAllBtn = screen.getByRole('button', { name: 'Stop all' });
    const stopMemberBtn = screen.getByRole('button', { name: 'Stop Coder' });
    expect(stopAllBtn).toBeDisabled();
    expect(stopAllBtn).toHaveTextContent('Stopping…');
    expect(stopMemberBtn).toBeDisabled();
    expect(stopMemberBtn).toHaveTextContent('Stopping…');
    fireEvent.click(stopAllBtn);
    fireEvent.click(stopMemberBtn);
    expect(stopRoom).not.toHaveBeenCalled();
  });

  it('shows clear in-flight checking vs acknowledged Resumed / Stopping recovery receipts without auto-resuming', async () => {
    let resolveResume!: (ok: boolean) => void;
    const resumeControl = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveResume = resolve;
        }),
    );
    const checkpointTask = task({
      task_id: 'budget-1',
      root_task_id: 'budget-1',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'waiting_input',
      revision: 3,
      budget_block: {
        reason: 'token_limit',
        limit: 16000,
        input_estimate: 12000,
        reserve: 1000,
        used: 16000,
      },
    });

    const { unmount } = render(
      <RecoveryActions
        task={checkpointTask}
        tasks={[checkpointTask]}
        control={resumeControl}
        bots={[chief]}
        settings={vi.fn()}
        reply={vi.fn()}
      />,
    );

    expect(resumeControl).not.toHaveBeenCalled();
    const resumeBtn = screen.getByRole('button', { name: 'Resume from checkpoint' });
    fireEvent.click(resumeBtn);

    expect(screen.getByRole('status')).toHaveTextContent('Checking the operation receipt…');
    expect(resumeBtn).toBeDisabled();

    resolveResume(true);
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Resumed'));
    expect(resumeBtn).toBeDisabled();
    expect(resumeControl).toHaveBeenCalledTimes(1);
    expect(resumeControl).toHaveBeenCalledWith(
      expect.objectContaining({ action: 'resume_budget', task_id: 'budget-1', expected_revision: 3 }),
    );
    unmount();

    const cancelControl = vi.fn(async () => true);
    const blockedTask = task({
      task_id: 'blocked-1',
      root_task_id: 'blocked-1',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'waiting_input',
      revision: 5,
      blocked_tool: 'bash',
      failure: {
        code: 'BOT_POLICY_DENIED',
        domain: 'permission',
        severity: 'error',
        diagnostic_id: 'diag-1',
        actions: [],
        effect: 'none',
      },
    });

    render(
      <RecoveryActions
        task={blockedTask}
        tasks={[blockedTask]}
        control={cancelControl}
        bots={[chief]}
        settings={vi.fn()}
        reply={vi.fn()}
      />,
    );

    const cancelBtn = screen.getByRole('button', { name: 'Cancel task' });
    fireEvent.click(cancelBtn);
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Stopping…'));
    expect(cancelBtn).toBeDisabled();
  });

  it('matches LiveActivityRow actor name and avatar to the selected non-cancelling primary task', async () => {
    const cancellingChief = task({
      task_id: 'room-cancel-1',
      root_task_id: 'room-cancel-1',
      conversation_id: 'room:eng',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'cancelling',
      revision: 4,
    });
    const runningCoder = task({
      task_id: 'room-run-2',
      root_task_id: 'room-run-2',
      conversation_id: 'room:eng',
      bot_id: 'coder',
      target: 'bot:coder',
      state: 'running',
      activity: 'tool',
      blocked_tool: 'read',
      revision: 5,
    });
    const stopRoom = vi.fn(async () => ({ ok: true, stopped: 1 }));
    const control = vi.fn(async () => true);
    const client = makeClient({ stopRoom, control });
    const snap: BotSnapshot = {
      revision: 4,
      bots: [chief, coder],
      rooms: [activeRoom],
      tasks: [cancellingChief, runningCoder],
      messages: [],
    };

    const { unmount } = render(
      <Conversation
        data={snap}
        conversation="room:eng"
        bot={chief}
        room={activeRoom}
        tasks={snap.tasks}
        messages={snap.messages}
        authorized={[chief, coder]}
        mentions={[]}
        client={client}
        input={createRef<HTMLTextAreaElement>()}
        outbox={makeOutbox()}
        foreground
        exchange={vi.fn()}
        select={vi.fn()}
        settings={vi.fn()}
        bookmarks={new Map()}
        workspace={vi.fn()}
        clearOnce={vi.fn()}
        library={vi.fn()}
        inspect={vi.fn()}
        reply={vi.fn()}
        edit={vi.fn()}
        connections={vi.fn()}
      />,
    );

    const log = within(screen.getByRole('log'));
    const activity = within(log.getByRole('status'));
    expect(activity.getByText('Coder')).toBeVisible();
    expect(activity.getByText('Running read…')).toBeVisible();
    expect(activity.queryByText('Chief')).toBeNull();
    const stopBtn = activity.getByRole('button', { name: 'Stop' });
    expect(stopBtn).toBeEnabled();
    expect(stopBtn).toHaveTextContent('Stop');
    fireEvent.click(stopBtn);
    await waitFor(() => expect(stopBtn).toBeEnabled());
    expect(stopRoom).toHaveBeenCalledTimes(1);
    expect(stopRoom).toHaveBeenCalledWith('eng');
    unmount();

    const dmCancelling = task({
      task_id: 'dm-cancel-1',
      root_task_id: 'dm-cancel-1',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'cancelling',
      revision: 4,
    });
    const dmRunning = task({
      task_id: 'dm-run-2',
      root_task_id: 'dm-run-2',
      conversation_id: 'bot:chief',
      bot_id: 'coder',
      target: 'bot:coder',
      state: 'running',
      activity: 'tool',
      progress: 'grep',
      revision: 5,
    });
    const dmSnap: BotSnapshot = {
      revision: 5,
      bots: [chief, coder],
      rooms: [],
      tasks: [dmCancelling, dmRunning],
      messages: [],
    };

    render(
      <Conversation
        data={dmSnap}
        conversation="bot:chief"
        bot={chief}
        tasks={dmSnap.tasks}
        messages={dmSnap.messages}
        authorized={[coder]}
        mentions={[]}
        client={client}
        input={createRef<HTMLTextAreaElement>()}
        outbox={makeOutbox()}
        foreground
        exchange={vi.fn()}
        select={vi.fn()}
        settings={vi.fn()}
        bookmarks={new Map()}
        workspace={vi.fn()}
        clearOnce={vi.fn()}
        library={vi.fn()}
        inspect={vi.fn()}
        reply={vi.fn()}
        edit={vi.fn()}
        connections={vi.fn()}
      />,
    );

    const dmActivity = within(within(screen.getByRole('log')).getByRole('status'));
    expect(dmActivity.getByText('Coder')).toBeVisible();
    expect(dmActivity.getByText('Running grep…')).toBeVisible();
    const dmStopBtn = dmActivity.getByRole('button', { name: 'Stop' });
    expect(dmStopBtn).toBeEnabled();
    fireEvent.click(dmStopBtn);
    await waitFor(() => expect(dmStopBtn).toBeEnabled());
    expect(control).toHaveBeenCalledWith({
      action: 'cancel',
      task_id: 'dm-run-2',
      expected_revision: 5,
    });
    expect(control).not.toHaveBeenCalledWith(expect.objectContaining({ task_id: 'dm-cancel-1' }));
  });

  it('distinguishes status selection receipts (Handled) from task resumption and cancel target confirmation', async () => {
    const statusTarget = task({
      task_id: 'target-1',
      root_task_id: 'target-1',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'waiting_input',
      objective: 'Inspect build log',
      revision: 3,
    });
    const statusRoute = task({
      task_id: 'route-status',
      root_task_id: 'route-status',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'waiting_input',
      pending_control: 'status',
      related_candidates: ['target-1'],
      revision: 2,
    });
    const statusControl = vi.fn(async () => true);

    const { unmount } = render(
      <RecoveryActions
        task={statusRoute}
        tasks={[statusRoute, statusTarget]}
        control={statusControl}
        bots={[chief]}
        settings={vi.fn()}
        reply={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Inspect build log/i }));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Handled'));
    expect(screen.queryByText('Resumed')).toBeNull();
    expect(statusControl).toHaveBeenCalledTimes(1);
    expect(statusControl).toHaveBeenCalledWith(
      expect.objectContaining({
        action: 'select_target',
        task_id: 'route-status',
        expected_revision: 2,
        related_task_id: 'target-1',
      }),
    );
    unmount();

    const cancelTarget = task({
      task_id: 'target-2',
      root_task_id: 'target-2',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'running',
      objective: 'Deploy staging',
      revision: 7,
    });
    const cancelRoute = task({
      task_id: 'route-cancel',
      root_task_id: 'route-cancel',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'waiting_input',
      pending_control: 'cancel',
      related_candidates: ['target-2'],
      revision: 4,
    });
    const cancelControl = vi.fn(async () => true);

    render(
      <RecoveryActions
        task={cancelRoute}
        tasks={[cancelRoute, cancelTarget]}
        control={cancelControl}
        bots={[chief]}
        settings={vi.fn()}
        reply={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Deploy staging/i }));
    expect(cancelControl).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Send cancellation' }));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Stopping…'));
    expect(screen.queryByText('Resumed')).toBeNull();
    expect(cancelControl).toHaveBeenCalledTimes(1);
    expect(cancelControl).toHaveBeenCalledWith(
      expect.objectContaining({
        action: 'select_target',
        task_id: 'route-cancel',
        expected_revision: 4,
        related_task_id: 'target-2',
      }),
    );
  });

  it('keeps Cancel task label unchanged while resuming the same task inside shared ActionSessions', async () => {
    const budgetTask = task({
      task_id: 'shared-budget',
      root_task_id: 'shared-budget',
      conversation_id: 'bot:chief',
      bot_id: 'chief',
      target: 'bot:chief',
      state: 'waiting_input',
      revision: 3,
      budget_block: { reason: 'token_limit', limit: 16000, input_estimate: 12000, reserve: 1000, used: 16000 },
    });
    const control = vi.fn(async () => true);
    const client = makeClient({ control });
    const snap: BotSnapshot = { revision: 4, bots: [chief], rooms: [], tasks: [budgetTask], messages: [] };

    render(
      <ActionSessions tasks={snap.tasks}>
        <Inspector
          sdk={{} as PluginUiSdk}
          conversation="bot:chief"
          client={client}
          exchange={vi.fn()}
          settings={vi.fn()}
          groups={[]}
          jumpToMessage={vi.fn()}
          data={snap}
          bot={chief}
          members={[chief]}
          tasks={snap.tasks}
          messages={[]}
          control={control}
          mode="tasks"
          change={vi.fn()}
          edit={vi.fn()}
          close={vi.fn()}
          detail="shared-budget"
          setDetail={vi.fn()}
          reply={vi.fn()}
        />
      </ActionSessions>,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Resume from checkpoint' }));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Resumed'));
    expect(screen.getAllByText('Resumed')).toHaveLength(1);
    const cancelBtn = screen.getByRole('button', { name: 'Cancel task' });
    expect(cancelBtn).toBeDisabled();
    expect(cancelBtn).toHaveTextContent('Cancel task');
  });
});
