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

const makeBot = (overrides: Partial<BotDefinition> = {}): BotDefinition => ({
  ...draftBot(),
  id: 'alpha', version: 2, name: 'Alpha', role: 'Staff Engineer', provider: 'openai', model: 'gpt-5',
  ...overrides,
});

const makeRoom = (overrides: Partial<BotRoom> = {}): BotRoom => ({
  id: 'eng', name: 'Engineering', host_id: 'alpha', members: ['alpha', 'coder'],
  version: 3, archived: false, mode: 'admin_first',
  ...overrides,
});

const makePayload = (text: string): BotEnvelope['payload'] => ({ text, objective: '', deliverables: [] });
const emptyInbox = (): NonNullable<BotSnapshot['inbox']> => ({
  count: 0, decide_count: 0, fix_count: 0, suggest_count: 0, items: [],
});

const makeMessage = (overrides: Partial<BotEnvelope> = {}): BotEnvelope => ({
  version: '1', message_id: 'm1', type: 'message.send', from: 'user', to: 'bot:alpha',
  conversation_id: 'bot:alpha', request_id: 'r1', task_id: 't1', parent_task_id: null,
  root_task_id: 't1', delegation_id: null, reply_to: null,
  payload: makePayload('Earlier message in thread'), visible: true, seq: 1, created_at: 1_700_000_000_000,
  ...overrides,
});

const makeMemory = (overrides: Partial<BotMemory> = {}): BotMemory => ({
  id: 'mem-1', version: 1, conversation_id: 'bot:alpha', source: 'setting', state: 'saved',
  text: 'Prefer concise diffs', scope: 'bot', scope_id: 'alpha', updated_at: 1_700_000_000_000,
  ...overrides,
});

const makeJournal = (overrides: Partial<BotMemoryJournalEntry> = {}): BotMemoryJournalEntry => ({
  id: 'j-1', seq: 10, scope: 'bot', scope_id: 'alpha', op: 'edit', memory_id: 'mem-1',
  before: 'Prefer short diffs', after: 'Prefer concise diffs', actor: 'user',
  created_at: 1_700_000_005_000, undone: false,
  ...overrides,
});

const makeSideChat = (id: string, question: string, answer: string, updatedAt = 2000): BotSideChat => ({
  id, bot_id: 'alpha', title: question, created_at: updatedAt, updated_at: updatedAt,
  turns: [{ id: `turn-${id}`, question, answer, status: 'done', created_at: updatedAt, completed_at: updatedAt + 100 }],
});

const emptyRecovery = (): ((scope: string) => RecoveryStore) => () => ({
  load: async () => ({ draft: '', operations: [] }),
  remember: async () => true,
  forget: async () => true,
  saveDraft: async () => {},
  onForget: () => () => {},
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

describe('MemoryModal multi-scope CRUD, budget bar, and two-click journal undo', () => {
  it('switches Bot/Team scopes, displays character budget, handles Add/Edit/Delete/Pending, and performs two-click Undo in Change history', async () => {
    const bot = makeBot({ id: 'alpha', name: 'Alpha', memory: 'Manual note' });
    let botRows: BotMemory[] = [
      makeMemory({ id: 'mem-1', text: 'Prefer concise diffs', topic: 'style' }),
      makeMemory({ id: 'mem-pending', version: 2, source: 'proposal', state: 'pending', text: 'Run cargo check before commit', updated_at: 1_700_000_001_000 }),
    ];
    let teamRows: BotMemory[] = [
      makeMemory({ id: 'team-1', conversation_id: 'team', text: 'Release train runs Tuesdays', scope: 'team', scope_id: 'team', updated_at: 1_700_000_002_000 }),
    ];
    let journalRows: BotMemoryJournalEntry[] = [
      makeJournal({ id: 'j-1', seq: 10 }),
      makeJournal({ id: 'j-old', seq: 9, op: 'add', memory_id: 'mem-old', before: undefined, after: 'Already undone fact', actor: 'alpha', undone: true }),
    ];

    const memoriesByScope = vi.fn(async (scope: string) => (scope === 'team' ? [...teamRows] : [...botRows]));
    const controlMemory = vi.fn(async (cmd: BotMemoryControl): Promise<BotMemoryReceipt> => {
      if (cmd.action === 'add') {
        if (cmd.text?.includes('sk-secret')) throw { status: 400, failure: { domain: 'client', code: 'MEMORY_SECRET_REJECTED' } };
        const created = makeMemory({
          id: 'mem-new', conversation_id: cmd.scope === 'team' ? 'team' : 'bot:alpha',
          text: cmd.text ?? '', topic: cmd.topic, scope: cmd.scope, scope_id: cmd.scope_id, updated_at: 1_700_000_010_000,
        });
        if (cmd.scope === 'team') teamRows = [created, ...teamRows]; else botRows = [created, ...botRows];
        return { id: created.id, version: 1, status: 'saved' };
      }
      if (cmd.action === 'edit') {
        botRows = botRows.map((r) => (r.id === cmd.id ? { ...r, text: cmd.text ?? r.text, version: r.version + 1 } : r));
        return { id: cmd.id, version: cmd.version + 1, status: 'saved' };
      }
      if (cmd.action === 'confirm') {
        botRows = botRows.map((r) => (r.id === cmd.id ? { ...r, state: 'saved', version: r.version + 1 } : r));
        return { id: cmd.id, version: cmd.version + 1, status: 'saved' };
      }
      botRows = botRows.filter((r) => r.id !== cmd.id);
      return { id: cmd.id, version: cmd.version + 1, status: 'deleted' };
    });
    const memoryJournal = vi.fn(async () => [...journalRows]);
    const undoMemory = vi.fn(async (cmd: BotMemoryUndoCommand): Promise<BotMemoryJournalEntry> => {
      journalRows = journalRows.map((r) => (r.id === cmd.entry_id ? { ...r, undone: true } : r));
      botRows = botRows.map((r) => (r.id === 'mem-1' ? { ...r, text: 'Prefer short diffs', version: r.version + 1 } : r));
      return { ...journalRows[0], undone: true };
    });

    const client = { memoriesByScope, controlMemory, memoryJournal, undoMemory, getLocale: () => 'en' } as unknown as BotClient;
    render(<MemoryModal bot={bot} client={client} onClose={vi.fn()} />);

    await screen.findByText('Prefer concise diffs');
    expect(memoriesByScope).toHaveBeenCalledWith('bot', 'alpha', expect.any(AbortSignal));
    expect(memoryJournal).not.toHaveBeenCalled();

    const bar = screen.getByRole('progressbar', { name: /memory character usage/i });
    expect(bar).toHaveAttribute('aria-valuemax', '16000');
    expect(screen.getByText(/8,000/)).toBeInTheDocument();
    expect(screen.getByText(/2 \/ 128/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    await waitFor(() =>
      expect(controlMemory).toHaveBeenCalledWith({ bot_id: 'alpha', id: 'mem-pending', version: 2, action: 'confirm', scope: 'bot', scope_id: 'alpha' }),
    );

    fireEvent.change(screen.getByLabelText('Memory text'), { target: { value: 'token sk-secret123456' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add memory' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/secret or credential/i);

    fireEvent.change(screen.getByLabelText('Memory text'), { target: { value: 'Always run vitest' } });
    fireEvent.change(screen.getByLabelText('Memory topic'), { target: { value: 'testing' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add memory' }));
    await waitFor(() =>
      expect(controlMemory).toHaveBeenLastCalledWith({
        bot_id: 'alpha', id: '', version: 0, action: 'add', text: 'Always run vitest', scope: 'bot', scope_id: 'alpha', topic: 'testing',
      }),
    );
    await waitFor(() => expect(screen.getByLabelText('Memory text')).toHaveValue(''));
    await screen.findByText('Always run vitest');

    const entryArticle = screen.getByText('Prefer concise diffs').closest('article') as HTMLElement;
    fireEvent.click(within(entryArticle).getByRole('button', { name: 'Edit' }));
    fireEvent.change(within(entryArticle).getByLabelText('Edit memory text'), { target: { value: 'Prefer minimal diffs' } });
    fireEvent.click(within(entryArticle).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(screen.queryByLabelText('Edit memory text')).toBeNull());
    await screen.findByText('Prefer minimal diffs');

    const newArticle = screen.getByText('Always run vitest').closest('article') as HTMLElement;
    fireEvent.click(within(newArticle).getByRole('button', { name: 'Delete' }));
    await waitFor(() => expect(screen.queryByText('Always run vitest')).toBeNull());

    fireEvent.click(screen.getByRole('button', { name: 'Team' }));
    await screen.findByText('Release train runs Tuesdays');
    expect(memoriesByScope).toHaveBeenCalledWith('team', 'team', expect.any(AbortSignal));
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuemax', '4000');

    fireEvent.click(screen.getByRole('button', { name: 'Bot' }));
    await screen.findByText('Prefer minimal diffs');
    fireEvent.click(screen.getByRole('button', { name: 'Change history' }));
    await screen.findByText('Prefer short diffs');
    expect(memoryJournal).toHaveBeenCalledWith('bot', 'alpha', undefined, expect.any(AbortSignal));
    expect(screen.getByText('Undone')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Undo' }));
    expect(undoMemory).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Confirm undo' }));
    await waitFor(() => expect(undoMemory).toHaveBeenCalledWith({ entry_id: 'j-1', scope: 'bot', scope_id: 'alpha' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Confirm undo' })).toBeNull());
  });

  it('disarms two-click Undo after 4 seconds without calling undoMemory and supports Group scope', async () => {
    const room = makeRoom();
    const memoriesByScope = vi.fn(async () => [
      makeMemory({ id: 'g-1', conversation_id: 'room:eng', text: 'Deploy window is 10:00 UTC', scope: 'group', scope_id: 'eng' }),
    ]);
    const memoryJournal = vi.fn(async () => [
      makeJournal({ id: 'jg-1', seq: 20, scope: 'group', scope_id: 'eng', op: 'add', memory_id: 'g-1', before: undefined, after: 'Deploy window is 10:00 UTC' }),
    ]);
    const undoMemory = vi.fn();
    const client = { memoriesByScope, controlMemory: vi.fn(), memoryJournal, undoMemory, getLocale: () => 'en' } as unknown as BotClient;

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
    act(() => { vi.advanceTimersByTime(4100); });
    expect(screen.getByRole('button', { name: 'Undo' })).toBeInTheDocument();
    expect(undoMemory).not.toHaveBeenCalled();
  });

  it('retains error alerts after background refresh on failed Edit and failed Undo, and intercepts Escape/Ctrl+Enter on editTopic', async () => {
    const bot = makeBot();
    const onClose = vi.fn();
    const rows = [makeMemory({ id: 'mem-1', text: 'Original fact', topic: 'ops' })];
    const jRows = [makeJournal({ id: 'j-1', seq: 10, after: 'Original fact' })];

    const memoriesByScope = vi.fn(async () => [...rows]);
    const controlMemory = vi.fn(async (cmd: BotMemoryControl): Promise<BotMemoryReceipt> => {
      if (cmd.text?.includes('sk-live')) {
        throw { status: 400, failure: { domain: 'client', code: 'MEMORY_SECRET_REJECTED' } };
      }
      return { id: cmd.id, version: cmd.version + 1, status: 'saved' };
    });
    const memoryJournal = vi.fn(async () => [...jRows]);
    const undoMemory = vi.fn(async () => {
      throw { status: 409, failure: { domain: 'client', code: 'MEMORY_ALREADY_UNDONE' } };
    });

    const client = { memoriesByScope, controlMemory, memoryJournal, undoMemory, getLocale: () => 'en' } as unknown as BotClient;
    render(<MemoryModal bot={bot} client={client} onClose={onClose} />);
    await screen.findByText('Original fact');

    // Escape in editTopic cancels inline edit without closing MemoryModal (and respects IME)
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    const topicInput = screen.getByLabelText('Edit memory topic');
    fireEvent.keyDown(topicInput, { key: 'Escape', isComposing: true, keyCode: 229 });
    expect(screen.getByLabelText('Edit memory topic')).toBeInTheDocument();
    fireEvent.keyDown(topicInput, { key: 'Escape' });
    expect(screen.queryByLabelText('Edit memory topic')).toBeNull();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();

    // Failed Edit via Ctrl+Enter in editTopic retains MEMORY_SECRET_REJECTED alert after refresh settles
    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    fireEvent.change(screen.getByLabelText('Edit memory text'), { target: { value: 'key sk-live999999' } });
    fireEvent.keyDown(screen.getByLabelText('Edit memory topic'), { key: 'Enter', ctrlKey: true });
    await waitFor(() => expect(memoriesByScope).toHaveBeenCalledTimes(2));
    expect(screen.getByRole('alert')).toHaveTextContent(/secret or credential/i);

    // Failed Undo retains MEMORY_ALREADY_UNDONE alert after journal refresh settles
    fireEvent.click(screen.getByRole('button', { name: 'Change history' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Undo' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm undo' }));
    await waitFor(() => expect(memoryJournal).toHaveBeenCalledTimes(2));
    expect(screen.getByRole('alert')).toHaveTextContent(/already been undone/i);
  });

  it('aborts in-flight older journal pagination and drops stale rows when switching journal scope', async () => {
    const bot = makeBot();
    const botPage1 = Array.from({ length: 50 }, (_, idx) =>
      makeJournal({ id: `jb-${idx}`, seq: 100 - idx, scope: 'bot', scope_id: 'alpha', after: `Bot entry ${idx}` }),
    );
    const teamPage1 = [
      makeJournal({ id: 'jt-1', seq: 5, scope: 'team', scope_id: 'team', after: 'Team history entry' }),
    ];
    const olderDeferred = deferred<BotMemoryJournalEntry[]>();
    let capturedOlderSignal: AbortSignal | undefined;

    const memoryJournal = vi.fn((scope: string, _id: string, before?: number, signal?: AbortSignal) => {
      if (scope === 'bot' && before != null) {
        capturedOlderSignal = signal;
        return olderDeferred.promise;
      }
      return Promise.resolve(scope === 'team' ? teamPage1 : botPage1);
    });
    const client = {
      memoriesByScope: vi.fn(async () => []),
      controlMemory: vi.fn(),
      memoryJournal,
      undoMemory: vi.fn(),
      getLocale: () => 'en',
    } as unknown as BotClient;

    render(<MemoryModal bot={bot} client={client} onClose={vi.fn()} />);
    fireEvent.click(screen.getByRole('button', { name: 'Change history' }));
    const loadOlder = await screen.findByRole('button', { name: 'Load older history' });

    fireEvent.click(loadOlder);
    await waitFor(() => expect(capturedOlderSignal).toBeDefined());

    // Switch journal scope from Bot to Team while older Bot page is still pending
    const historyGroup = screen.getByRole('group', { name: 'History scope' });
    fireEvent.click(within(historyGroup).getByRole('button', { name: 'Team' }));
    await screen.findByText('Team history entry');
    expect(capturedOlderSignal?.aborted).toBe(true);

    // Late resolution of stale Bot page must be ignored
    await act(async () => {
      olderDeferred.resolve([makeJournal({ id: 'jb-stale', seq: 1, scope: 'bot', scope_id: 'alpha', after: 'Stale bot page row' })]);
    });
    expect(screen.queryByText('Stale bot page row')).toBeNull();
    expect(screen.getByText('Team history entry')).toBeInTheDocument();
  });
});

describe('SideChatPane standalone behavior', () => {
  it('always displays read-only banner, handles follow-ups, IME-safe Enter, new thread, and delete', async () => {
    const bot = makeBot();
    const initialChat = makeSideChat('side-1', 'What is running?', 'Build step 2 is running.', 1500);
    initialChat.title = 'Status check';

    const listSideChats = vi.fn(async () => [initialChat]);
    const askSideChat = vi.fn(async (req: BotSideAskRequest): Promise<BotSideChat> => {
      if (req.chat_id) {
        return {
          ...initialChat, updated_at: 2500,
          turns: [...initialChat.turns, { id: 'st-2', question: req.question, answer: 'No files were touched.', status: 'done', created_at: 2000, completed_at: 2500 }],
        };
      }
      return makeSideChat('side-2', req.question, 'Fresh thread answer.', 3500);
    });
    const deleteSideChat = vi.fn(async () => ({ ok: true }));
    const client = { listSideChats, askSideChat, deleteSideChat, getLocale: () => 'en' } as unknown as BotClient;

    render(<SideChatPane bot={bot} client={client} />);

    expect(screen.getByText('Answered from current progress; no actions were run.')).toBeInTheDocument();
    await screen.findByText('Build step 2 is running.');
    expect(listSideChats).toHaveBeenCalledWith('alpha', expect.any(AbortSignal));

    const textarea = screen.getByLabelText('Side chat question');
    fireEvent.change(textarea, { target: { value: 'Did it edit anything?' } });
    fireEvent.keyDown(textarea, { key: 'Enter', isComposing: true, keyCode: 229 });
    expect(askSideChat).not.toHaveBeenCalled();

    fireEvent.keyDown(textarea, { key: 'Enter' });
    await screen.findByText('No files were touched.');
    expect(askSideChat).toHaveBeenCalledWith({ bot_id: 'alpha', chat_id: 'side-1', question: 'Did it edit anything?' });

    fireEvent.click(screen.getByRole('button', { name: /new/i }));
    fireEvent.change(textarea, { target: { value: 'Separate question' } });
    fireEvent.click(screen.getByRole('button', { name: 'Ask' }));
    await screen.findByText('Fresh thread answer.');
    expect(askSideChat).toHaveBeenLastCalledWith({ bot_id: 'alpha', question: 'Separate question' });

    fireEvent.click(screen.getByRole('button', { name: 'Delete side chat Separate question' }));
    await waitFor(() => expect(deleteSideChat).toHaveBeenCalledWith('side-2', 'alpha'));
  });

  it('handles repeated identical string pendingQuestion and out-of-order concurrent /side completions cleanly', async () => {
    const bot = makeBot();
    const first = deferred<BotSideChat>();
    const second = deferred<BotSideChat>();
    const askSideChat = vi.fn()
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise);
    const client = {
      listSideChats: vi.fn(async () => []),
      askSideChat,
      deleteSideChat: vi.fn(async () => ({ ok: true })),
      getLocale: () => 'en',
    } as unknown as BotClient;

    const { rerender } = render(<SideChatPane bot={bot} client={client} pendingQuestion="status?" onConsumedPending={vi.fn()} />);
    await waitFor(() => expect(askSideChat).toHaveBeenCalledTimes(1));

    // Clear then re-send identical string question while first request is still pending
    rerender(<SideChatPane bot={bot} client={client} pendingQuestion={null} onConsumedPending={vi.fn()} />);
    rerender(<SideChatPane bot={bot} client={client} pendingQuestion="status?" onConsumedPending={vi.fn()} />);
    await waitFor(() => expect(askSideChat).toHaveBeenCalledTimes(2));

    // Second (newer) request finishes FIRST; composer remains busy until first finishes
    await act(async () => { second.resolve(makeSideChat('s-2', 'status?', 'Latest fast answer', 3000)); });
    await screen.findByText('Latest fast answer');
    expect(screen.getByLabelText('Side chat question')).toBeDisabled();

    // First (older) request finishes AFTER second: must NOT hijack active chat, and clears asking state
    await act(async () => { first.resolve(makeSideChat('s-1', 'status?', 'Older slow answer', 2000)); });
    await waitFor(() => expect(screen.getByLabelText('Side chat question')).toBeEnabled());
    expect(screen.getByText('Latest fast answer')).toBeInTheDocument();
    expect(screen.queryByText('Older slow answer')).toBeNull();
  });
});

describe('BotWorkspace integration: lazy fetch, /side, /new-part, and MemoryModal wiring', () => {
  it('makes zero eager M3 fetches on mount, handles repeated identical /side without POST /messages, and runs /new-part preserving history', async () => {
    const bot = makeBot();
    const initialMsg = makeMessage({ message_id: 'm-1', seq: 1, payload: makePayload('Keep this message visible') });
    let snapshot: BotSnapshot = {
      revision: 1, bots: [bot], rooms: [], tasks: [], messages: [initialMsg], sections: [], inbox: emptyInbox(),
    };
    const postedMessages: unknown[] = [];
    const postedControls: unknown[] = [];
    const postedSides: BotSideAskRequest[] = [];
    const fetchedPaths: string[] = [];

    const { sdk } = createTestUiSdk('agistack.bot');
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      fetchedPaths.push(`${init?.method ?? 'GET'} ${path}`);
      if (path === '/snapshot' || path.startsWith('/events')) return snapshot as never;
      if (path === '/messages') { postedMessages.push(JSON.parse(String(init?.body))); return { message_id: 'x', request_id: 'x', task_id: 'x' } as never; }
      if (path === '/side' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body)) as BotSideAskRequest;
        postedSides.push(body);
        return makeSideChat(`side-${postedSides.length}`, body.question, `Side answer #${postedSides.length} for: ${body.question}`, 2000 + postedSides.length) as never;
      }
      if (path.startsWith('/side?bot_id=')) return [] as never;
      if (path === '/control' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body));
        postedControls.push(body);
        if (body.action === 'new_part') {
          snapshot = {
            ...snapshot, revision: snapshot.revision + 1,
            messages: [...snapshot.messages, makeMessage({ message_id: `part-${snapshot.revision + 1}`, from: 'system', to: 'user', seq: snapshot.revision + 1, payload: makePayload('Started a new context part') })],
          };
          return { ok: true, receipt: { message_id: 'part-1', request_id: 'r', task_id: 'bot:alpha' } } as never;
        }
        return { ok: true } as never;
      }
      return [] as never;
    });

    render(<RecoveryProvider value={emptyRecovery()}><BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} /></RecoveryProvider>);
    const log = await screen.findByRole('log');
    await within(log).findByText('Keep this message visible');

    // Review Focus #5: ZERO eager fetches to /memories, /memories/journal, /side, /search, /usage
    expect(fetchedPaths.filter((p) => /\/(memories|side|search|usage)(\?|$|\/)/.test(p))).toEqual([]);

    // 1. Two consecutive IDENTICAL `/side status?` submissions (Enter, then Send button) BOTH call POST /side
    const composer = screen.getByPlaceholderText('Send a message…');
    fireEvent.change(composer, { target: { value: '/side status?' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    await screen.findByText('Side answer #1 for: status?');
    expect(screen.getByText('Answered from current progress; no actions were run.')).toBeInTheDocument();
    expect(composer).toHaveValue('');

    fireEvent.change(composer, { target: { value: '/side status?' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await screen.findByText('Side answer #2 for: status?');
    expect(postedMessages).toHaveLength(0);
    expect(postedSides).toEqual([
      { bot_id: 'alpha', question: 'status?' },
      { bot_id: 'alpha', question: 'status?' },
    ]);

    // 2. /new-part via Send button preserves visible history and posts POST /control
    fireEvent.change(composer, { target: { value: '/new-part' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    await waitFor(() => expect(postedControls).toContainEqual(expect.objectContaining({ action: 'new_part', task_id: 'bot:alpha' })));
    expect(postedMessages).toHaveLength(0);
    expect(composer).toHaveValue('');
    expect(within(log).getByText('Keep this message visible')).toBeInTheDocument();
    await within(log).findByText('Started a new context part');

    // 3. Open MemoryModal from BotDetails row (lazy load only on open)
    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    fireEvent.click(screen.getByRole('button', { name: /Memory/ }));
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(fetchedPaths.some((p) => p.includes('/memories?scope=bot&scope_id=alpha'))).toBe(true);
  });

  it('rejects /side in a Group Room without calling POST /messages or POST /side, supports /new-part @Member plus busy error, and opens Group MemoryModal', async () => {
    const alpha = makeBot({ id: 'alpha', name: 'Alpha' });
    const coder = makeBot({ id: 'coder', name: 'Coder' });
    const room = makeRoom();
    const roomMsg = makeMessage({ message_id: 'rm-1', conversation_id: 'room:eng', to: 'room:eng', payload: makePayload('Room history stays visible') });
    const snapshot: BotSnapshot = {
      revision: 1, bots: [alpha, coder], rooms: [room], tasks: [], messages: [roomMsg], sections: [], inbox: emptyInbox(),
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
      if (path === '/messages') { postedMessages.push(JSON.parse(String(init?.body))); return {} as never; }
      if (path === '/side') { postedSides.push(JSON.parse(String(init?.body))); return {} as never; }
      if (path === '/control' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body));
        postedControls.push(body);
        if (body.action === 'new_part' && rejectNextNewPart) throw { status: 409, failure: { domain: 'client', code: 'BOT_BUSY' } };
        return { ok: true, receipt: { message_id: 'p1', request_id: 'r', task_id: 'room:eng' } } as never;
      }
      return [] as never;
    });

    render(<RecoveryProvider value={emptyRecovery()}><BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} /></RecoveryProvider>);
    fireEvent.click(await screen.findByText('Engineering'));
    const log = await screen.findByRole('log');
    await within(log).findByText('Room history stays visible');

    const composer = screen.getByPlaceholderText('Send a message or @ a Bot…');
    fireEvent.change(composer, { target: { value: '/side test in room' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    expect(await screen.findByRole('alert')).toHaveTextContent(/1:1 Bot/i);
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(postedMessages).toHaveLength(0);
    expect(postedSides).toHaveLength(0);

    fireEvent.change(composer, { target: { value: '/new-part @Coder' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    expect(composer).toHaveValue('/new-part @Coder ');
    fireEvent.keyDown(composer, { key: 'Enter' });
    await waitFor(() => expect(postedControls).toContainEqual(expect.objectContaining({ action: 'new_part', task_id: 'room:eng', text: '@Coder' })));
    expect(composer).toHaveValue('');
    expect(within(log).getByText('Room history stays visible')).toBeInTheDocument();

    rejectNextNewPart = true;
    fireEvent.change(composer, { target: { value: '/new-part @Alpha' } });
    fireEvent.click(screen.getByRole('button', { name: 'Send message' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/busy/i);
    expect(composer).toHaveValue('/new-part @Alpha');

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
      calls.push({ path, method: init?.method ?? 'GET', body: init?.body ? JSON.parse(String(init.body)) : undefined });
      if (path === '/snapshot' || path.startsWith('/events')) return { revision: 1, bots: [], rooms: [], tasks: [], messages: [] } as never;
      if (path.startsWith('/search')) return [] as BotSearchResult[] as never;
      if (path.startsWith('/usage')) {
        return { range: '30d', from_ms: 0, to_ms: 1000, input_tokens: 10, output_tokens: 20, total_tokens: 30, calls: 1, buckets: [], by_bot: [], by_model: [], by_kind: [] } as BotUsageReport as never;
      }
      if (path === '/bots/batch-model') return { updated: 1, failed: 0, results: [{ bot_id: 'alpha', ok: true }] } as BotBatchModelResult as never;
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
