import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { RecoveryStore } from '@agistack/plugin-ui-sdk';
import type { BotBatchModelResult } from '@agistack/bot-contracts/generated/BotBatchModelResult';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotMemory } from '@agistack/bot-contracts/generated/BotMemory';
import type { BotMemoryControl } from '@agistack/bot-contracts/generated/BotMemoryControl';
import type { BotMemoryJournalEntry } from '@agistack/bot-contracts/generated/BotMemoryJournalEntry';
import type { BotMemoryReceipt } from '@agistack/bot-contracts/generated/BotMemoryReceipt';
import type { BotMemoryUndoCommand } from '@agistack/bot-contracts/generated/BotMemoryUndoCommand';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSearchResult } from '@agistack/bot-contracts/generated/BotSearchResult';
import type { BotSideAskRequest } from '@agistack/bot-contracts/generated/BotSideAskRequest';
import type { BotSideChat } from '@agistack/bot-contracts/generated/BotSideChat';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotUsageReport } from '@agistack/bot-contracts/generated/BotUsageReport';

import BotWorkspace from './BotWorkspace';
import { draftBot, useBotClient, type BotClient } from './client';
import { MemoryModal } from './MemoryModal';
import { RecoveryProvider } from './recovery';
import { SideChatPane } from './SideChatPane';

afterEach(() => {
  vi.useRealTimers();
  cleanup();
});

function makeBot(overrides: Partial<BotDefinition> = {}): BotDefinition {
  return {
    ...draftBot(),
    id: 'alpha',
    version: 2,
    name: 'Alpha',
    role: 'Staff Engineer',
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
    members: ['alpha', 'coder'],
    version: 3,
    archived: false,
    mode: 'admin_first',
    ...overrides,
  };
}

function makePayload(text: string): BotEnvelope['payload'] {
  return { text, objective: '', deliverables: [] };
}

function emptyInbox(): NonNullable<BotSnapshot['inbox']> {
  return { count: 0, decide_count: 0, fix_count: 0, suggest_count: 0, items: [] };
}

function makeMessage(overrides: Partial<BotEnvelope> = {}): BotEnvelope {
  return {
    version: '1',
    message_id: 'm1',
    type: 'message.send',
    from: 'user',
    to: 'bot:alpha',
    conversation_id: 'bot:alpha',
    request_id: 'r1',
    task_id: 't1',
    parent_task_id: null,
    root_task_id: 't1',
    delegation_id: null,
    reply_to: null,
    payload: makePayload('Earlier message in thread'),
    visible: true,
    seq: 1,
    created_at: 1_700_000_000_000,
    ...overrides,
  };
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

describe('MemoryModal multi-scope CRUD, budget bar, and two-click journal undo', () => {
  it('switches Bot/Team scopes, displays character budget, handles Add/Edit/Delete/Pending, and performs two-click Undo in Change history', async () => {
    const bot = makeBot({ id: 'alpha', name: 'Alpha', memory: 'Manual note' });
    let botRows: BotMemory[] = [
      {
        id: 'mem-1',
        version: 1,
        conversation_id: 'bot:alpha',
        source: 'setting',
        state: 'saved',
        text: 'Prefer concise diffs',
        topic: 'style',
        scope: 'bot',
        scope_id: 'alpha',
        updated_at: 1_700_000_000_000,
      },
      {
        id: 'mem-pending',
        version: 2,
        conversation_id: 'bot:alpha',
        source: 'proposal',
        state: 'pending',
        text: 'Run cargo check before commit',
        scope: 'bot',
        scope_id: 'alpha',
        updated_at: 1_700_000_001_000,
      },
    ];
    let teamRows: BotMemory[] = [
      {
        id: 'team-1',
        version: 1,
        conversation_id: 'team',
        source: 'setting',
        state: 'saved',
        text: 'Release train runs Tuesdays',
        scope: 'team',
        scope_id: 'team',
        updated_at: 1_700_000_002_000,
      },
    ];
    let journalRows: BotMemoryJournalEntry[] = [
      {
        id: 'j-1',
        seq: 10,
        scope: 'bot',
        scope_id: 'alpha',
        op: 'edit',
        memory_id: 'mem-1',
        before: 'Prefer short diffs',
        after: 'Prefer concise diffs',
        actor: 'user',
        created_at: 1_700_000_005_000,
        undone: false,
      },
      {
        id: 'j-old',
        seq: 9,
        scope: 'bot',
        scope_id: 'alpha',
        op: 'add',
        memory_id: 'mem-old',
        after: 'Already undone fact',
        actor: 'alpha',
        created_at: 1_700_000_004_000,
        undone: true,
      },
    ];

    const memoriesByScope = vi.fn(async (scope: string) =>
      scope === 'team' ? [...teamRows] : [...botRows],
    );
    const controlMemory = vi.fn(async (cmd: BotMemoryControl): Promise<BotMemoryReceipt> => {
      if (cmd.action === 'add') {
        if (cmd.text?.includes('sk-secret')) {
          throw { status: 400, failure: { domain: 'client', code: 'MEMORY_SECRET_REJECTED' } };
        }
        const created: BotMemory = {
          id: 'mem-new',
          version: 1,
          conversation_id: cmd.scope === 'team' ? 'team' : 'bot:alpha',
          source: 'setting',
          state: 'saved',
          text: cmd.text ?? '',
          topic: cmd.topic,
          scope: cmd.scope,
          scope_id: cmd.scope_id,
          updated_at: 1_700_000_010_000,
        };
        if (cmd.scope === 'team') teamRows = [created, ...teamRows];
        else botRows = [created, ...botRows];
        return { id: created.id, version: 1, status: 'saved' };
      }
      if (cmd.action === 'edit') {
        botRows = botRows.map((row) =>
          row.id === cmd.id ? { ...row, text: cmd.text ?? row.text, version: row.version + 1 } : row,
        );
        return { id: cmd.id, version: cmd.version + 1, status: 'saved' };
      }
      if (cmd.action === 'confirm') {
        botRows = botRows.map((row) =>
          row.id === cmd.id ? { ...row, state: 'saved', version: row.version + 1 } : row,
        );
        return { id: cmd.id, version: cmd.version + 1, status: 'saved' };
      }
      botRows = botRows.filter((row) => row.id !== cmd.id);
      return { id: cmd.id, version: cmd.version + 1, status: 'deleted' };
    });
    const memoryJournal = vi.fn(async () => [...journalRows]);
    const undoMemory = vi.fn(async (cmd: BotMemoryUndoCommand): Promise<BotMemoryJournalEntry> => {
      journalRows = journalRows.map((row) => (row.id === cmd.entry_id ? { ...row, undone: true } : row));
      botRows = botRows.map((row) => (row.id === 'mem-1' ? { ...row, text: 'Prefer short diffs', version: row.version + 1 } : row));
      return { ...journalRows[0], undone: true };
    });

    const client = {
      memoriesByScope,
      controlMemory,
      memoryJournal,
      undoMemory,
      getLocale: () => 'en',
    } as unknown as BotClient;

    render(<MemoryModal bot={bot} client={client} onClose={vi.fn()} />);

    // Loads Bot scope lazily on open; does NOT fetch journal yet
    await screen.findByText('Prefer concise diffs');
    expect(memoriesByScope).toHaveBeenCalledWith('bot', 'alpha', expect.any(AbortSignal));
    expect(memoryJournal).not.toHaveBeenCalled();

    // Character budget bar shows Bot soft/hard limits (8,000 / 16,000) and entry count
    const bar = screen.getByRole('progressbar', { name: /memory character usage/i });
    expect(bar).toHaveAttribute('aria-valuemax', '16000');
    expect(screen.getByText(/8,000/)).toBeInTheDocument();
    expect(screen.getByText(/2 \/ 128/)).toBeInTheDocument();

    // Confirm legacy pending memory without text field
    fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    await waitFor(() =>
      expect(controlMemory).toHaveBeenCalledWith({
        bot_id: 'alpha',
        id: 'mem-pending',
        version: 2,
        action: 'confirm',
        scope: 'bot',
        scope_id: 'alpha',
      }),
    );

    // Secret rejection reports clean localized error
    fireEvent.change(screen.getByLabelText('Memory text'), { target: { value: 'token sk-secret123456' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add memory' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/secret or credential/i);

    // Add valid memory with optional topic
    fireEvent.change(screen.getByLabelText('Memory text'), { target: { value: 'Always run vitest' } });
    fireEvent.change(screen.getByLabelText('Memory topic'), { target: { value: 'testing' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add memory' }));
    await waitFor(() =>
      expect(controlMemory).toHaveBeenLastCalledWith({
        bot_id: 'alpha',
        id: '',
        version: 0,
        action: 'add',
        text: 'Always run vitest',
        scope: 'bot',
        scope_id: 'alpha',
        topic: 'testing',
      }),
    );
    await waitFor(() => expect(screen.getByLabelText('Memory text')).toHaveValue(''));
    await screen.findByText('Always run vitest');

    // Inline edit
    const entryArticle = screen.getByText('Prefer concise diffs').closest('article') as HTMLElement;
    fireEvent.click(within(entryArticle).getByRole('button', { name: 'Edit' }));
    const editBox = within(entryArticle).getByLabelText('Edit memory text');
    fireEvent.change(editBox, { target: { value: 'Prefer minimal diffs' } });
    fireEvent.click(within(entryArticle).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(screen.queryByLabelText('Edit memory text')).toBeNull());
    await screen.findByText('Prefer minimal diffs');

    // Delete
    const newArticle = screen.getByText('Always run vitest').closest('article') as HTMLElement;
    fireEvent.click(within(newArticle).getByRole('button', { name: 'Delete' }));
    await waitFor(() => expect(screen.queryByText('Always run vitest')).toBeNull());

    // Switch to Team scope
    fireEvent.click(screen.getByRole('button', { name: 'Team' }));
    await screen.findByText('Release train runs Tuesdays');
    expect(memoriesByScope).toHaveBeenCalledWith('team', 'team', expect.any(AbortSignal));
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuemax', '4000');

    // Switch back to Bot then open Change history
    fireEvent.click(screen.getByRole('button', { name: 'Bot' }));
    await screen.findByText('Prefer minimal diffs');
    fireEvent.click(screen.getByRole('button', { name: 'Change history' }));
    await screen.findByText('Prefer short diffs');
    expect(memoryJournal).toHaveBeenCalledWith('bot', 'alpha', undefined, expect.any(AbortSignal));
    expect(screen.getByText('Undone')).toBeInTheDocument();

    // Two-click Undo confirmation: 1st click arms, 2nd click calls POST /memories/undo
    const undoBtn = screen.getByRole('button', { name: 'Undo' });
    fireEvent.click(undoBtn);
    expect(undoMemory).not.toHaveBeenCalled();
    const confirmUndoBtn = screen.getByRole('button', { name: 'Confirm undo' });
    fireEvent.click(confirmUndoBtn);

    await waitFor(() =>
      expect(undoMemory).toHaveBeenCalledWith({
        entry_id: 'j-1',
        scope: 'bot',
        scope_id: 'alpha',
      }),
    );
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Confirm undo' })).toBeNull());
  });

  it('disarms two-click Undo after 4 seconds without calling undoMemory and supports Group scope', async () => {
    const room = makeRoom();
    const memoriesByScope = vi.fn(async () => [
      {
        id: 'g-1',
        version: 1,
        conversation_id: 'room:eng',
        source: 'setting' as const,
        state: 'saved' as const,
        text: 'Deploy window is 10:00 UTC',
        scope: 'group' as const,
        scope_id: 'eng',
        updated_at: 1_700_000_000_000,
      },
    ]);
    const memoryJournal = vi.fn(async () => [
      {
        id: 'jg-1',
        seq: 20,
        scope: 'group' as const,
        scope_id: 'eng',
        op: 'add' as const,
        memory_id: 'g-1',
        after: 'Deploy window is 10:00 UTC',
        actor: 'user',
        created_at: 1_700_000_000_000,
        undone: false,
      },
    ]);
    const undoMemory = vi.fn();

    const client = {
      memoriesByScope,
      controlMemory: vi.fn(),
      memoryJournal,
      undoMemory,
      getLocale: () => 'en',
    } as unknown as BotClient;

    render(<MemoryModal room={room} client={client} onClose={vi.fn()} />);

    await screen.findByText('Deploy window is 10:00 UTC');
    expect(memoriesByScope).toHaveBeenCalledWith('group', 'eng', expect.any(AbortSignal));
    expect(screen.queryByRole('button', { name: 'Team' })).toBeNull();
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuemax', '12000');

    fireEvent.click(screen.getByRole('button', { name: 'Change history' }));
    const undoBtn = await screen.findByRole('button', { name: 'Undo' });

    vi.useFakeTimers();
    fireEvent.click(undoBtn);
    expect(screen.getByRole('button', { name: 'Confirm undo' })).toBeInTheDocument();

    act(() => {
      vi.advanceTimersByTime(4100);
    });
    expect(screen.getByRole('button', { name: 'Undo' })).toBeInTheDocument();
    expect(undoMemory).not.toHaveBeenCalled();
  });
});

describe('SideChatPane standalone behavior', () => {
  it('always displays read-only banner, handles follow-ups, IME-safe Enter, new thread, and delete', async () => {
    const bot = makeBot();
    const initialChat: BotSideChat = {
      id: 'side-1',
      bot_id: 'alpha',
      title: 'Status check',
      turns: [
        {
          id: 'st-1',
          question: 'What is running?',
          answer: 'Build step 2 is running.',
          status: 'done',
          created_at: 1000,
          completed_at: 1500,
        },
      ],
      created_at: 1000,
      updated_at: 1500,
    };

    const listSideChats = vi.fn(async () => [initialChat]);
    const askSideChat = vi.fn(async (req: BotSideAskRequest): Promise<BotSideChat> => {
      if (req.chat_id) {
        return {
          ...initialChat,
          updated_at: 2500,
          turns: [
            ...initialChat.turns,
            {
              id: 'st-2',
              question: req.question,
              answer: 'No files were touched.',
              status: 'done',
              created_at: 2000,
              completed_at: 2500,
            },
          ],
        };
      }
      return {
        id: 'side-2',
        bot_id: 'alpha',
        title: req.question,
        turns: [
          {
            id: 'st-3',
            question: req.question,
            answer: 'Fresh thread answer.',
            status: 'done',
            created_at: 3000,
            completed_at: 3500,
          },
        ],
        created_at: 3000,
        updated_at: 3500,
      };
    });
    const deleteSideChat = vi.fn(async () => ({ ok: true }));

    const client = {
      listSideChats,
      askSideChat,
      deleteSideChat,
      getLocale: () => 'en',
    } as unknown as BotClient;

    render(<SideChatPane bot={bot} client={client} />);

    expect(screen.getByText('Answered from current progress; no actions were run.')).toBeInTheDocument();
    await screen.findByText('Build step 2 is running.');
    expect(listSideChats).toHaveBeenCalledWith('alpha', expect.any(AbortSignal));

    const textarea = screen.getByLabelText('Side chat question');
    fireEvent.change(textarea, { target: { value: 'Did it edit anything?' } });

    // IME composing Enter must NOT submit
    fireEvent.keyDown(textarea, { key: 'Enter', isComposing: true, keyCode: 229 });
    expect(askSideChat).not.toHaveBeenCalled();

    // Normal Enter submits follow-up with chat_id
    fireEvent.keyDown(textarea, { key: 'Enter' });
    await screen.findByText('No files were touched.');
    expect(askSideChat).toHaveBeenCalledWith({
      bot_id: 'alpha',
      chat_id: 'side-1',
      question: 'Did it edit anything?',
    });

    // + New starts a fresh thread without chat_id
    fireEvent.click(screen.getByRole('button', { name: /new/i }));
    fireEvent.change(textarea, { target: { value: 'Separate question' } });
    fireEvent.click(screen.getByRole('button', { name: 'Ask' }));
    await screen.findByText('Fresh thread answer.');
    expect(askSideChat).toHaveBeenLastCalledWith({
      bot_id: 'alpha',
      question: 'Separate question',
    });

    // Delete thread
    fireEvent.click(screen.getByRole('button', { name: 'Delete side chat Separate question' }));
    await waitFor(() => expect(deleteSideChat).toHaveBeenCalledWith('side-2', 'alpha'));
  });
});

describe('BotWorkspace integration: lazy fetch, /side, /new-part, and MemoryModal wiring', () => {
  it('makes zero eager M3 fetches on mount, routes /side via Enter and Send without POST /messages, and runs /new-part preserving history', async () => {
    const bot = makeBot();
    const initialMsg = makeMessage({ message_id: 'm-1', seq: 1, payload: makePayload('Keep this message visible') });
    let snapshot: BotSnapshot = {
      revision: 1,
      bots: [bot],
      rooms: [],
      tasks: [],
      messages: [initialMsg],
      sections: [],
      inbox: emptyInbox(),
    };
    const postedMessages: unknown[] = [];
    const postedControls: unknown[] = [];
    const postedSides: BotSideAskRequest[] = [];
    const fetchedPaths: string[] = [];

    const { sdk } = createTestUiSdk('agistack.bot');
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      fetchedPaths.push(`${init?.method ?? 'GET'} ${path}`);
      if (path === '/snapshot' || path.startsWith('/events')) return snapshot as never;
      if (path === '/messages') {
        postedMessages.push(JSON.parse(String(init?.body)));
        return { message_id: 'msg-x', request_id: 'req-x', task_id: 'task-x' } as never;
      }
      if (path === '/side' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body)) as BotSideAskRequest;
        postedSides.push(body);
        const reply: BotSideChat = {
          id: `side-${postedSides.length}`,
          bot_id: body.bot_id,
          title: body.question,
          turns: [
            {
              id: `turn-${postedSides.length}`,
              question: body.question,
              answer: `Side answer for: ${body.question}`,
              status: 'done',
              created_at: 2000,
              completed_at: 2100,
            },
          ],
          created_at: 2000,
          updated_at: 2100,
        };
        return reply as never;
      }
      if (path.startsWith('/side?bot_id=')) return [] as never;
      if (path === '/control' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body));
        postedControls.push(body);
        if (body.action === 'new_part') {
          snapshot = {
            ...snapshot,
            revision: snapshot.revision + 1,
            messages: [
              ...snapshot.messages,
              makeMessage({
                message_id: `part-${snapshot.revision + 1}`,
                from: 'system',
                to: 'user',
                seq: snapshot.revision + 1,
                payload: makePayload('Started a new context part'),
              }),
            ],
          };
          return { ok: true, receipt: { message_id: 'part-1', request_id: 'r', task_id: 'bot:alpha' } } as never;
        }
        return { ok: true } as never;
      }
      if (path.startsWith('/memories?')) return [] as never;
      if (path.startsWith('/memories/journal')) return [] as never;
      return [] as never;
    });

    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    const log = await screen.findByRole('log');
    await within(log).findByText('Keep this message visible');

    // Review Focus #5: ZERO eager fetches to /memories, /memories/journal, /side, /search, /usage
    expect(
      fetchedPaths.filter((p) =>
        /\/(memories|side|search|usage)(\?|$|\/)/.test(p),
      ),
    ).toEqual([]);

    // 1. /side via Enter in composer
    const composer = screen.getByPlaceholderText('Send a message…');
    fireEvent.change(composer, { target: { value: '/side What is blocked?' } });
    fireEvent.keyDown(composer, { key: 'Enter' });

    await screen.findByText('Side answer for: What is blocked?');
    expect(screen.getByText('Answered from current progress; no actions were run.')).toBeInTheDocument();
    expect(postedMessages).toHaveLength(0);
    expect(postedSides).toEqual([{ bot_id: 'alpha', question: 'What is blocked?' }]);
    expect(composer).toHaveValue('');

    // 2. /side via clicking Send button
    fireEvent.change(composer, { target: { value: '/side Second quick question' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await screen.findByText('Side answer for: Second quick question');
    expect(postedMessages).toHaveLength(0);
    expect(postedSides).toHaveLength(2);

    // 3. /new-part via Send button preserves visible history and posts POST /control
    fireEvent.change(composer, { target: { value: '/new-part' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await waitFor(() =>
      expect(postedControls).toContainEqual(
        expect.objectContaining({ action: 'new_part', task_id: 'bot:alpha' }),
      ),
    );
    expect(postedMessages).toHaveLength(0);
    expect(composer).toHaveValue('');
    // Earlier history stays visible alongside the divider
    expect(within(log).getByText('Keep this message visible')).toBeInTheDocument();
    await within(log).findByText('Started a new context part');

    // 4. Open MemoryModal from BotDetails row (lazy load only on open)
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    fireEvent.click(screen.getByRole('button', { name: /Memory/ }));
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(fetchedPaths.some((p) => p.includes('/memories?scope=bot&scope_id=alpha'))).toBe(true);
  });

  it('rejects /side in a Group Room without calling POST /messages or POST /side, supports /new-part @Member plus busy error, and opens Group MemoryModal', async () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const coder = makeBot({ id: 'coder', name: 'Coder' });
    const room = makeRoom({ id: 'eng', name: 'Engineering', host_id: 'alpha', members: ['alpha', 'coder'] });
    const roomMsg = makeMessage({
      message_id: 'rm-1',
      conversation_id: 'room:eng',
      to: 'room:eng',
      payload: makePayload('Room history stays visible'),
    });
    const snapshot: BotSnapshot = {
      revision: 1,
      bots: [alpha, coder],
      rooms: [room],
      tasks: [],
      messages: [roomMsg],
      sections: [],
      inbox: emptyInbox(),
    };
    const postedMessages: unknown[] = [];
    const postedSides: unknown[] = [];
    const postedControls: unknown[] = [];
    const fetchedPaths: string[] = [];
    let rejectNextNewPart = false;

    const { sdk } = createTestUiSdk('agistack.bot');
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      fetchedPaths.push(`${init?.method ?? 'GET'} ${path}`);
      if (path === '/snapshot' || path.startsWith('/events')) return snapshot as never;
      if (path === '/messages') {
        postedMessages.push(JSON.parse(String(init?.body)));
        return {} as never;
      }
      if (path === '/side') {
        postedSides.push(JSON.parse(String(init?.body)));
        return {} as never;
      }
      if (path === '/control' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body));
        postedControls.push(body);
        if (body.action === 'new_part' && rejectNextNewPart) {
          throw { status: 409, failure: { domain: 'client', code: 'BOT_BUSY' } };
        }
        return { ok: true, receipt: { message_id: 'p1', request_id: 'r', task_id: 'room:eng' } } as never;
      }
      return [] as never;
    });

    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    // Switch to Group Room
    fireEvent.click(await screen.findByText('Engineering'));
    const log = await screen.findByRole('log');
    await within(log).findByText('Room history stays visible');

    // /side rejected in room (via Enter AND Send button)
    const composer = screen.getByPlaceholderText('Send a message or @ a Bot…');
    fireEvent.change(composer, { target: { value: '/side test in room' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    expect(await screen.findByRole('alert')).toHaveTextContent(/1:1 Bot/i);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(postedMessages).toHaveLength(0);
    expect(postedSides).toHaveLength(0);

    // /new-part @Coder: Enter first confirms @Coder mention autocomplete (trailing space), second Enter submits
    fireEvent.change(composer, { target: { value: '/new-part @Coder' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    expect(composer).toHaveValue('/new-part @Coder ');
    fireEvent.keyDown(composer, { key: 'Enter' });
    await waitFor(() =>
      expect(postedControls).toContainEqual(
        expect.objectContaining({ action: 'new_part', task_id: 'room:eng', text: '@Coder' }),
      ),
    );
    expect(composer).toHaveValue('');
    expect(within(log).getByText('Room history stays visible')).toBeInTheDocument();

    // /new-part error (BOT_BUSY) preserves draft and shows localized alert
    rejectNextNewPart = true;
    fireEvent.change(composer, { target: { value: '/new-part @Alpha' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/busy/i);
    expect(composer).toHaveValue('/new-part @Alpha');

    // GroupDetails Memory row opens Group MemoryModal lazily
    fireEvent.click(screen.getByRole('button', { name: /Group memory/ }));
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(fetchedPaths.some((p) => p.includes('/memories?scope=group&scope_id=eng'))).toBe(true);
  });
});

describe('useBotClient M3 REST endpoints', () => {
  it('calls exact M3 query parameters and HTTP methods', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const calls: Array<{ path: string; method: string; body?: unknown }> = [];
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      const method = init?.method ?? 'GET';
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ path, method, body });
      if (path === '/snapshot' || path.startsWith('/events')) {
        return { revision: 1, bots: [], rooms: [], tasks: [], messages: [] } as never;
      }
      if (path.startsWith('/search')) return [] as BotSearchResult[] as never;
      if (path.startsWith('/usage')) {
        return {
          range: '30d',
          from_ms: 0,
          to_ms: 1000,
          input_tokens: 10,
          output_tokens: 20,
          total_tokens: 30,
          calls: 1,
          buckets: [],
          by_bot: [],
          by_model: [],
          by_kind: [],
        } as BotUsageReport as never;
      }
      if (path === '/bots/batch-model') {
        return { updated: 1, failed: 0, results: [{ bot_id: 'alpha', ok: true }] } as BotBatchModelResult as never;
      }
      return { ok: true } as never;
    });

    const { result } = renderHook(() => useBotClient(sdk), {
      wrapper: ({ children }) => <RecoveryProvider value={emptyRecovery()}>{children}</RecoveryProvider>,
    });

    await waitFor(() => expect(result.current.data).not.toBeNull());

    await act(async () => {
      await result.current.memoriesByScope('group', 'eng');
      await result.current.memoryJournal('team', 'team', 42);
      await result.current.undoMemory({ entry_id: 'j1', scope: 'team', scope_id: 'team' });
      await result.current.searchMessages('deploy', { conversationId: 'room:eng', before: 99, limit: 20 });
      await result.current.listSideChats('alpha');
      await result.current.askSideChat({ bot_id: 'alpha', question: 'Hi' });
      await result.current.deleteSideChat('s1', 'alpha');
      await result.current.newPart('room:eng', '@Coder');
      await result.current.usageReport('30d');
      await result.current.batchModels({ bot_ids: ['alpha'], provider: 'openai', model: 'gpt-5' });
    });

    expect(calls).toContainEqual({ path: '/memories?scope=group&scope_id=eng', method: 'GET', body: undefined });
    expect(calls).toContainEqual({ path: '/memories/journal?scope=team&scope_id=team&before=42', method: 'GET', body: undefined });
    expect(calls).toContainEqual({ path: '/memories/undo', method: 'POST', body: { entry_id: 'j1', scope: 'team', scope_id: 'team' } });
    expect(calls).toContainEqual({ path: '/search?q=deploy&conversation_id=room%3Aeng&before=99&limit=20', method: 'GET', body: undefined });
    expect(calls).toContainEqual({ path: '/side?bot_id=alpha', method: 'GET', body: undefined });
    expect(calls).toContainEqual({ path: '/side', method: 'POST', body: { bot_id: 'alpha', question: 'Hi' } });
    expect(calls).toContainEqual({ path: '/side/s1?bot_id=alpha', method: 'DELETE', body: undefined });
    expect(calls).toContainEqual({ path: '/control', method: 'POST', body: { action: 'new_part', task_id: 'room:eng', text: '@Coder' } });
    expect(calls).toContainEqual({ path: '/usage?range=30d', method: 'GET', body: undefined });
    expect(calls).toContainEqual({ path: '/bots/batch-model', method: 'POST', body: { bot_ids: ['alpha'], provider: 'openai', model: 'gpt-5' } });
  });
});
