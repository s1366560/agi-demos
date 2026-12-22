import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { createRef } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ActionCard } from '../ActionCard';
import { draftBot, type BotClient } from '../client';
import { Conversation } from '../Conversation';
import { message, task } from '../fixtures';
import { RecoveryActions, RoomPausedCard } from '../RecoveryActions';
import { ThreadRow } from '../ThreadRows';
import { DeepView, DeepViewRow } from './DeepView';
import { DeepViewDiff } from './DeepViewDiff';
import { computeLineDiff, parseUnifiedDiffToBeforeAfter, toSplitRows } from './diff';

import type { BotControl } from '@agistack/bot-contracts/generated/BotControl';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { Outbox } from '../useOutbox';

const chief: BotDefinition = { ...draftBot(), id: 'chief', name: 'Chief', color: 'blue', is_main: true };
const coder: BotDefinition = { ...draftBot(), id: 'coder', name: 'Coder', color: 'green' };
const reviewer: BotDefinition = { ...draftBot(), id: 'reviewer', name: 'Reviewer', color: 'violet' };
const activeRoom: BotRoom = {
  id: 'eng',
  name: 'Engineering',
  host_id: 'chief',
  members: ['chief', 'coder', 'reviewer'],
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
    acpFiles: vi.fn(async () => []),
    previewAcp: vi.fn(async () => ({
      request: { bot_id: 'chief', target: 'acp:x', paths: [], editable: [], create: [] },
      bot_version: 1,
      binding: 'img',
      workspace: 'changes',
      allow_network: false,
      files: [],
    })),
    send: vi.fn(async () => ({ message_id: 'm1', request_id: 'r1', task_id: 't1' })),
    ...overrides,
  } as unknown as BotClient;
}

function makeOutbox(text = ''): Outbox {
  const draft = { text };
  return {
    draft,
    setDraft: vi.fn(),
    items: [],
    send: vi.fn(),
    retry: vi.fn(),
    discard: vi.fn(),
    requiresWorkspace: false,
    requiresAcp: false,
  } as unknown as Outbox;
}

describe('computeLineDiff and DeepViewDiff', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('computes unified and split line diffs with collapsed unchanged context hunks', () => {
    const beforeLines = Array.from({ length: 16 }, (_, i) => `line-${i + 1}`);
    const afterLines = [...beforeLines];
    afterLines[1] = 'line-2-edited';
    afterLines[14] = 'line-15-edited';
    afterLines.splice(15, 0, 'line-15b-added');

    const hunks = computeLineDiff(beforeLines.join('\n'), afterLines.join('\n'), 2);
    const collapsed = hunks.filter((h) => h.kind === 'collapsed');
    const changed = hunks.filter((h) => h.kind === 'changes');

    expect(changed.length).toBe(2);
    expect(collapsed.length).toBe(1);
    expect(collapsed[0].hiddenCount).toBe(8);
    expect(collapsed[0].lines).toHaveLength(8);

    const splitFirst = toSplitRows(changed[0].lines);
    const editRow = splitFirst.find((row) => row.left?.kind === 'del' && row.right?.kind === 'add');
    expect(editRow?.left?.text).toBe('line-2');
    expect(editRow?.right?.text).toBe('line-2-edited');

    render(
      <DeepViewDiff
        path="src/example.ts"
        before={beforeLines.join('\n')}
        content={afterLines.join('\n')}
        contextLines={2}
      />,
    );

    expect(screen.getByText('src/example.ts')).toBeVisible();
    expect(screen.getByText('line-2')).toBeVisible();
    expect(screen.getByText('line-2-edited')).toBeVisible();
    expect(screen.queryByText('line-8')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: /Show 8 unchanged lines/i }));
    expect(screen.getByText('line-8')).toBeVisible();

    fireEvent.click(screen.getByRole('button', { name: 'Split' }));
    expect(screen.getByRole('button', { name: 'Split' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByText('line-15b-added')).toBeVisible();
  });

  it('falls back cleanly to a whole-file summary for files over 2,000 lines', () => {
    const bigBefore = Array.from({ length: 2050 }, (_, i) => `old-${i}`).join('\n');
    const bigAfter = Array.from({ length: 2065 }, (_, i) => `new-${i}`).join('\n');

    const hunks = computeLineDiff(bigBefore, bigAfter);
    expect(hunks).toHaveLength(1);
    expect(hunks[0].truncated).toBe(true);
    expect(hunks[0].oldCount).toBe(2050);
    expect(hunks[0].newCount).toBe(2065);
    expect(hunks[0].lines).toEqual([]);

    render(<DeepViewDiff path="big.txt" before={bigBefore} content={bigAfter} />);
    expect(screen.getByText(/2050.*2065/)).toBeVisible();
  });

  it('parses unified diff hunks for patch tool previews', () => {
    const patch = '@@ -1,3 +1,3 @@\n fn main() {\n-    old();\n+    new_call();\n }\n';
    const parsed = parseUnifiedDiffToBeforeAfter(patch);
    expect(parsed).toEqual({
      before: 'fn main() {\n    old();\n}',
      after: 'fn main() {\n    new_call();\n}',
    });
  });
});

describe('DeepView cards: approvals, write/edit/patch previews, recovery and room pause', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('renders DeepView settled badge and hides actions once settled', () => {
    const onRow = vi.fn();
    const { rerender } = render(
      <DeepView
        title="Approval needed"
        detail="Chief · Edit config"
        dotTone="warn"
        actions={<button type="button">Approve once</button>}
      >
        <DeepViewRow label="Workspace" value="Default workspace" onClick={onRow} />
      </DeepView>,
    );

    expect(screen.getByRole('button', { name: 'Approve once' })).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: /Workspace/ }));
    expect(onRow).toHaveBeenCalledOnce();

    rerender(
      <DeepView
        title="Approval needed"
        detail="Chief · Edit config"
        dotTone="warn"
        settled
        settledLabel="Approved once"
        actions={<button type="button">Approve once</button>}
      >
        <DeepViewRow label="Workspace" value="Default workspace" />
      </DeepView>,
    );

    expect(screen.getByText('Approved once')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Approve once' })).toBeNull();
  });

  it('renders tool/file approvals and local edit/patch previews inside canonical DeepView with line diff', async () => {
    const control = vi.fn(async (_cmd: BotControl) => true);

    const editArgs = { path: 'src/app.ts', old_text: 'const mode = 1;\n', new_text: 'const mode = 2;\n' };
    const editTask = task({
      state: 'waiting_approval',
      approval_id: 'ap-edit',
      approval_text: JSON.stringify({ tool: 'edit', workspace: '.', arguments: editArgs }),
      approval: {
        kind: 'tool',
        target: 'bot:host',
        tool: 'edit',
        workspace: '.',
        arguments: JSON.stringify(editArgs),
      },
    });
    const { container, unmount } = render(<ActionCard task={editTask} bots={[chief]} control={control} />);
    expect(container.querySelector('.bt-deepview')).not.toBeNull();
    expect(screen.getByText('const mode = 1;')).toBeVisible();
    expect(screen.getByText('const mode = 2;')).toBeVisible();
    unmount();

    const patchArgs = {
      path: 'src/lib.rs',
      unified_diff: '@@ -1,2 +1,2 @@\n-let x = 1;\n+let x = 42;\n keep();\n',
    };
    const patchTask = task({
      state: 'waiting_approval',
      approval_id: 'ap-patch',
      approval_text: JSON.stringify({ tool: 'patch', workspace: '.', arguments: patchArgs }),
      approval: {
        kind: 'tool',
        target: 'bot:host',
        tool: 'patch',
        workspace: '.',
        arguments: JSON.stringify(patchArgs),
      },
    });
    render(<ActionCard task={patchTask} bots={[chief]} control={control} />);
    expect(screen.getByText('src/lib.rs')).toBeVisible();
    expect(screen.getByText('let x = 1;')).toBeVisible();
    expect(screen.getByText('let x = 42;')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Approve once' }));
    await waitFor(() =>
      expect(control).toHaveBeenCalledWith(expect.objectContaining({ action: 'approve', approval_id: 'ap-patch' })),
    );
  });

  it('renders recovery cards and room-pause Resume card inside DeepView', async () => {
    const control = vi.fn(async (_cmd: BotControl) => true);
    const blockedTask = task({
      state: 'waiting_input',
      revision: 5,
      blocked_tool: 'bash',
      workspace: '/repo',
      failure: {
        code: 'BOT_POLICY_DENIED',
        domain: 'permission',
        severity: 'error',
        diagnostic_id: 'diag-9',
        actions: [],
        effect: 'none',
      },
    });

    const { container } = render(
      <>
        <RecoveryActions
          task={blockedTask}
          tasks={[blockedTask]}
          control={control}
          bots={[chief]}
          settings={vi.fn()}
          reply={vi.fn()}
        />
        <RoomPausedCard
          room={{ ...activeRoom, idle_paused: true, idle_pause_reason: 'Stagnation limit reached' }}
          control={control}
        />
      </>,
    );

    expect(container.querySelectorAll('.bt-deepview').length).toBe(2);
    expect(screen.getByText('Stagnation limit reached')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Resume' }));
    await waitFor(() =>
      expect(control).toHaveBeenCalledWith(expect.objectContaining({ action: 'resume_room', task_id: 'eng' })),
    );
  });
});

describe('ThreadRows Bot header, @mention pills, and inline live activity + Stop', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('renders BotAvatar (22px), sender name, Admin tag, and colored @Name mention pills on Bot rows', () => {
    const botEvent: BotEnvelope = {
      ...message,
      from: 'bot:chief',
      to: 'user',
      conversation_id: 'room:eng',
      payload: {
        text: '@Coder please inspect the patch and ignore `@Reviewer` in code.',
        objective: '',
        deliverables: [],
      },
    };

    const { container } = render(
      <ThreadRow
        event={botEvent}
        bots={[chief, coder, reviewer]}
        room={activeRoom}
        reply={vi.fn()}
        exchange={vi.fn()}
      />,
    );

    const avatar = container.querySelector('.bt-avatar') as HTMLElement | null;
    expect(avatar).not.toBeNull();
    expect(avatar?.style.width).toBe('22px');
    expect(screen.getByText('Chief')).toBeVisible();
    expect(screen.getByText('Admin')).toBeVisible();

    const pills = container.querySelectorAll('.bt-mention-pill');
    expect(pills).toHaveLength(1);
    expect(pills[0]).toHaveTextContent('@Coder');
    expect(pills[0]).toHaveAttribute('data-ink', 'green');
  });

  it('shows inline live activity row (Thinking / Running tool / Waiting on peer) and stops via cancel in DM and stopRoom in rooms', async () => {
    const dmControl = vi.fn(async (_cmd: BotControl) => true);
    const dmClient = makeClient({ control: dmControl });
    const dmData: BotSnapshot = {
      revision: 1,
      bots: [chief, coder],
      rooms: [],
      tasks: [
        task({
          task_id: 'dm-run',
          root_task_id: 'dm-run',
          conversation_id: 'bot:chief',
          bot_id: 'chief',
          target: 'bot:chief',
          state: 'running',
          activity: 'tool',
          blocked_tool: 'bash',
          revision: 4,
        }),
      ],
      messages: [{ ...message, from: 'bot:chief', conversation_id: 'bot:chief' }],
    };

    const { unmount } = render(
      <Conversation
        data={dmData}
        conversation="bot:chief"
        bot={chief}
        tasks={dmData.tasks}
        messages={dmData.messages}
        authorized={[coder]}
        mentions={[]}
        client={dmClient}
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
    expect(log.getByText(/Running bash/)).toBeVisible();
    fireEvent.click(log.getByRole('button', { name: 'Stop' }));
    await waitFor(() =>
      expect(dmControl).toHaveBeenCalledWith(
        expect.objectContaining({ action: 'cancel', task_id: 'dm-run', expected_revision: 4 }),
      ),
    );
    unmount();

    const roomStop = vi.fn(async () => ({ ok: true, stopped: 2 }));
    const roomClient = makeClient({ stopRoom: roomStop });
    const roomData: BotSnapshot = {
      revision: 2,
      bots: [chief, coder, reviewer],
      rooms: [activeRoom],
      tasks: [
        task({
          task_id: 'room-run',
          root_task_id: 'room-run',
          conversation_id: 'room:eng',
          bot_id: 'chief',
          target: 'bot:coder',
          state: 'running',
          activity: 'peer',
          revision: 7,
        }),
      ],
      messages: [{ ...message, from: 'bot:chief', conversation_id: 'room:eng' }],
    };

    render(
      <Conversation
        data={roomData}
        conversation="room:eng"
        bot={chief}
        room={activeRoom}
        tasks={roomData.tasks}
        messages={roomData.messages}
        authorized={[coder, reviewer]}
        mentions={[]}
        client={roomClient}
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

    const roomLog = within(screen.getByRole('log'));
    expect(roomLog.getByText(/Waiting on Coder/)).toBeVisible();
    fireEvent.click(roomLog.getByRole('button', { name: 'Stop' }));
    await waitFor(() => expect(roomStop).toHaveBeenCalledWith('eng'));
  });

  it('inserts @mention cleanly from + popover on plain text and trailing @ without missing spaces or double @@', async () => {
    const setDraftHello = vi.fn();
    const outboxHello = { ...makeOutbox('Hello'), setDraft: setDraftHello } as unknown as Outbox;
    const dmData: BotSnapshot = {
      revision: 1,
      bots: [chief, coder],
      rooms: [],
      tasks: [],
      messages: [{ ...message, from: 'bot:chief', conversation_id: 'bot:chief' }],
    };
    const clientHello = makeClient();
    const { unmount } = render(
      <Conversation
        data={dmData}
        conversation="bot:chief"
        bot={chief}
        tasks={[]}
        messages={dmData.messages}
        authorized={[coder]}
        mentions={[]}
        client={clientHello}
        input={createRef<HTMLTextAreaElement>()}
        outbox={outboxHello}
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
    await waitFor(() => expect(clientHello.page).toHaveBeenCalled());

    fireEvent.click(screen.getByRole('button', { name: 'Mention or reply' }));
    fireEvent.click(screen.getByRole('button', { name: 'Coder' }));
    expect(setDraftHello).toHaveBeenCalledWith({ text: 'Hello @Coder ' });
    unmount();

    const setDraftAt = vi.fn();
    const outboxAt = { ...makeOutbox('Ask @'), setDraft: setDraftAt } as unknown as Outbox;
    const clientAt = makeClient();
    const { rerender } = render(
      <Conversation
        data={dmData}
        conversation="bot:chief"
        bot={chief}
        tasks={[]}
        messages={dmData.messages}
        authorized={[coder]}
        mentions={[]}
        client={clientAt}
        input={createRef<HTMLTextAreaElement>()}
        outbox={outboxAt}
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
    await waitFor(() => expect(clientAt.page).toHaveBeenCalled());

    // Menu opens for trailing @ when foreground=true, and suppresses when foreground=false
    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();
    rerender(
      <Conversation
        data={dmData}
        conversation="bot:chief"
        bot={chief}
        tasks={[]}
        messages={dmData.messages}
        authorized={[coder]}
        mentions={[]}
        client={clientAt}
        input={createRef<HTMLTextAreaElement>()}
        outbox={outboxAt}
        foreground={false}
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
    expect(screen.queryByRole('listbox')).toBeNull();

    // Re-foreground and test + popover deduplicating trailing @
    rerender(
      <Conversation
        data={dmData}
        conversation="bot:chief"
        bot={chief}
        tasks={[]}
        messages={dmData.messages}
        authorized={[coder]}
        mentions={[]}
        client={clientAt}
        input={createRef<HTMLTextAreaElement>()}
        outbox={outboxAt}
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

    fireEvent.click(screen.getByRole('button', { name: 'Mention or reply' }));
    fireEvent.click(screen.getByRole('button', { name: 'Coder' }));
    expect(setDraftAt).toHaveBeenCalledWith({ text: 'Ask @Coder ' });
  });

  it('catches stopRoom rejections, reports localized error, and re-enables Stop without unhandled rejection', async () => {
    const setError = vi.fn();
    const stopRoom = vi.fn(async () => {
      throw Object.assign(new Error('server error'), { status: 500 });
    });
    const roomClient = makeClient({ stopRoom, setError });
    const roomData: BotSnapshot = {
      revision: 3,
      bots: [chief, coder],
      rooms: [activeRoom],
      tasks: [
        task({
          task_id: 'room-fail-stop',
          root_task_id: 'room-fail-stop',
          conversation_id: 'room:eng',
          bot_id: 'chief',
          target: 'bot:chief',
          state: 'running',
          activity: 'model',
          revision: 2,
        }),
      ],
      messages: [{ ...message, from: 'bot:chief', conversation_id: 'room:eng' }],
    };

    render(
      <Conversation
        data={roomData}
        conversation="room:eng"
        bot={chief}
        room={activeRoom}
        tasks={roomData.tasks}
        messages={roomData.messages}
        authorized={[coder]}
        mentions={[]}
        client={roomClient}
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

    const stopBtn = within(screen.getByRole('log')).getByRole('button', { name: 'Stop' });
    fireEvent.click(stopBtn);

    await waitFor(() => expect(stopRoom).toHaveBeenCalledWith('eng'));
    await waitFor(() => expect(stopBtn).toBeEnabled());
    expect(setError).toHaveBeenNthCalledWith(1, '');
    expect(setError).toHaveBeenNthCalledWith(2, expect.stringContaining('Operation failed'));
  });
});
