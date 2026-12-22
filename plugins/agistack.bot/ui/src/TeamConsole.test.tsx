import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';

import BotWorkspace from './BotWorkspace';
import { TeamConsole } from './TeamConsole';
import { UsageView } from './UsageView';
import { draftBot, type BotClient } from './client';
import { message, task } from './fixtures';
import { RecoveryProvider } from './recovery';

import type { BotBatchModelRequest } from '@agistack/bot-contracts/generated/BotBatchModelRequest';
import type { BotBatchModelResult } from '@agistack/bot-contracts/generated/BotBatchModelResult';
import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotRoutine } from '@agistack/bot-contracts/generated/BotRoutine';
import type { BotRun } from '@agistack/bot-contracts/generated/BotRun';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotUsageRange } from '@agistack/bot-contracts/generated/BotUsageRange';
import type { BotUsageReport } from '@agistack/bot-contracts/generated/BotUsageReport';

function makeBot(overrides: Partial<BotDefinition> = {}): BotDefinition {
  return {
    ...draftBot(),
    id: 'chief',
    name: 'Chief',
    role: 'Coordinator',
    is_main: true,
    color: 'blue',
    provider: 'openai',
    model: 'gpt-5',
    version: 1,
    ...overrides,
  };
}

function makeRoom(overrides: Partial<BotRoom> = {}): BotRoom {
  return {
    id: 'eng',
    name: 'Engineering',
    host_id: 'chief',
    members: ['chief', 'coder'],
    mode: 'admin_first',
    version: 1,
    archived: false,
    ...overrides,
  };
}

function makeUsageReport(range: BotUsageRange, overrides: Partial<BotUsageReport> = {}): BotUsageReport {
  return {
    range,
    from_ms: 1700000000000,
    to_ms: 1700604800000,
    input_tokens: 9000,
    output_tokens: 3400,
    total_tokens: 12400,
    calls: 14,
    buckets: [
      {
        label: range === '30d' ? 'Day 1' : 'Mon',
        start_ms: 1700000000000,
        input_tokens: 4000,
        output_tokens: 1400,
        total_tokens: 5400,
        calls: 6,
        by_bot: { chief: 3400, coder: 2000 },
        by_model: { 'openai/gpt-5': 3400, 'deepseek/deepseek-chat': 2000 },
      },
      {
        label: range === '30d' ? 'Day 2' : 'Tue',
        start_ms: 1700086400000,
        input_tokens: 5000,
        output_tokens: 2000,
        total_tokens: 7000,
        calls: 8,
        by_bot: { chief: 4200, coder: 2800 },
        by_model: { 'openai/gpt-5': 4200, 'deepseek/deepseek-chat': 2800 },
      },
    ],
    by_bot: [
      { key: 'chief', label: 'Chief', input_tokens: 5600, output_tokens: 2000, total_tokens: 7600, calls: 9 },
      { key: 'coder', label: 'Coder', input_tokens: 3400, output_tokens: 1400, total_tokens: 4800, calls: 5 },
    ],
    by_model: [
      { key: 'openai/gpt-5', label: 'gpt-5', provider: 'openai', input_tokens: 5600, output_tokens: 2000, total_tokens: 7600, calls: 9 },
      { key: 'deepseek/deepseek-chat', label: 'deepseek-chat', provider: 'deepseek', input_tokens: 3400, output_tokens: 1400, total_tokens: 4800, calls: 5 },
    ],
    by_kind: [
      { key: 'turn', label: 'turn', input_tokens: 9000, output_tokens: 3400, total_tokens: 12400, calls: 14 },
    ],
    ...overrides,
  };
}

function makeMessage(overrides: Partial<BotEnvelope> = {}): BotEnvelope {
  return {
    ...message,
    message_id: 'msg-1',
    seq: 1,
    conversation_id: 'bot:chief',
    task_id: 'task-1',
    root_task_id: 'task-1',
    type: 'task.result',
    from: 'bot:chief',
    to: 'user',
    visible: true,
    created_at: 1700000000000,
    payload: {
      text: 'Deployment checklist ready',
      objective: '',
      deliverables: [],
    },
    ...overrides,
  };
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

function makeMockClient(overrides: Partial<BotClient> = {}): BotClient {
  return {
    data: { revision: 1, bots: [], rooms: [], tasks: [], messages: [] },
    syncing: false,
    offline: '',
    error: '',
    unchecked: 0,
    missing: false,
    reconnected: 0,
    memoryUpdatedAt: 0,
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
    memoriesByScope: vi.fn(async () => []),
    memoryJournal: vi.fn(async () => []),
    undoMemory: vi.fn(),
    controlMemory: vi.fn(),
    searchMessages: vi.fn(async () => []),
    listSideChats: vi.fn(async () => []),
    askSideChat: vi.fn(),
    deleteSideChat: vi.fn(),
    newPart: vi.fn(),
    usageReport: vi.fn(async (range: BotUsageRange = '7d') => makeUsageReport(range)),
    batchModels: vi.fn(async () => ({ updated: 0, failed: 0, results: [] })),
    routines: vi.fn(async () => []),
    saveRoutine: vi.fn(),
    controlRoutine: vi.fn(),
    directories: vi.fn(),
    capabilities: vi.fn(async () => ({ root: '/repo', tools: [], targets: [], models: [] })),
    suggest: vi.fn(),
    saveBot: vi.fn(async (b: BotDefinition) => ({ ...b, version: b.version + 1 })),
    saveRoom: vi.fn(async (r: BotRoom) => ({ ...r, version: r.version + 1 })),
    stopRoom: vi.fn(),
    mutateRoomTodos: vi.fn(),
    mutateRoomBoardTask: vi.fn(),
    mutateRoomGoal: vi.fn(),
    bootstrap: vi.fn(),
    saveSections: vi.fn(),
    releasePrivacy: vi.fn(async () => []),
    acpFiles: vi.fn(async () => []),
    previewAcp: vi.fn(),
    send: vi.fn(),
    ...overrides,
  } as unknown as BotClient;
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('TeamConsole lazy loading, tabs, batch models, and UsageView SVG chart', () => {
  it('renders Overview, Bots, Groups, Routines, Models batch switch, and Usage SVG chart lazily on open', async () => {
    const chief = makeBot({ id: 'chief', name: 'Chief', is_main: true, autonomous: true });
    const coder = makeBot({
      id: 'coder',
      name: 'Coder',
      role: 'Systems Engineer',
      is_main: false,
      autonomous: false,
      color: 'green',
      provider: 'deepseek',
      model: 'deepseek-chat',
      model_blocked: 'Missing API key for deepseek',
    });
    const secret = makeBot({
      id: 'secret',
      name: 'Vault Bot',
      is_main: false,
      private: true,
      autonomous: false,
      workspace: '/private/vault',
      color: 'violet',
    });
    const room = makeRoom({ id: 'eng', name: 'Engineering', host_id: 'chief', members: ['chief', 'coder'] });
    const routine: BotRoutine = {
      id: 'rt-1',
      version: 1,
      conversation_id: 'bot:chief',
      name: 'Daily Digest',
      objective: 'Summarize blockers',
      schedule: { kind: 'daily', time: '09:00', time_zone: 'UTC' },
      report: true,
      enabled: true,
      next_run_at: 1700700000000,
      exhausted: false,
      last_error: '',
    };
    const capabilities: BotCapabilities = {
      root: '/repo',
      tools: ['read', 'write'],
      targets: [],
      models: [
        { provider: 'openai', model: 'gpt-5', name: 'GPT-5', active: true },
        { provider: 'anthropic', model: 'claude-4', name: 'Claude 4', active: false },
      ],
    };

    const snapshot: BotSnapshot = {
      revision: 3,
      bots: [chief, coder, secret],
      rooms: [room],
      tasks: [],
      messages: [makeMessage()],
      sections: [],
      inbox: {
        count: 2,
        decide_count: 1,
        fix_count: 1,
        suggest_count: 0,
        items: [],
      },
      private_archives: [],
    };

    const fetchedPaths: string[] = [];
    const batchRequests: BotBatchModelRequest[] = [];
    const routineControls: unknown[] = [];
    const savedBots: BotDefinition[] = [];
    const savedRooms: BotRoom[] = [];

    const { sdk } = createTestUiSdk('agistack.bot');
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      fetchedPaths.push(`${init?.method ?? 'GET'} ${path}`);
      if (path === '/snapshot' || path.startsWith('/events')) return snapshot as never;
      if (path.startsWith('/history?')) return [] as never;
      if (path === '/control') return { ok: true } as never;
      if (path.startsWith('/usage?range=')) {
        const range = new URL(path, 'http://local').searchParams.get('range') as BotUsageRange;
        return makeUsageReport(range) as never;
      }
      if (path === '/capabilities') return capabilities as never;
      if (path === '/routines') return [routine] as never;
      if (path === '/routines/control') {
        const body = JSON.parse(String(init?.body));
        routineControls.push(body);
        return { ...routine, version: routine.version + 1, enabled: body.action === 'pause' ? false : true } as never;
      }
      if (path === '/bots/batch-model') {
        const body = JSON.parse(String(init?.body)) as BotBatchModelRequest;
        batchRequests.push(body);
        const result: BotBatchModelResult = {
          updated: 1,
          failed: 1,
          results: [
            { bot_id: 'chief', ok: true },
            { bot_id: 'coder', ok: false, error: 'Provider credentials missing' },
          ],
        };
        return result as never;
      }
      if (path.startsWith('/bots')) {
        const body = JSON.parse(String(init?.body)) as BotDefinition;
        savedBots.push(body);
        return { ...body, version: body.version + 1 } as never;
      }
      if (path.startsWith('/rooms')) {
        const body = JSON.parse(String(init?.body)) as BotRoom;
        savedRooms.push(body);
        return { ...body, version: body.version + 1 } as never;
      }
      throw new Error('Unexpected fetch path: ' + path);
    });

    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    await screen.findByRole('button', { name: 'Chief' });

    // Review Focus #5: ZERO eager fetches on mount
    expect(fetchedPaths.filter((p) => /\/(usage|capabilities|routines|search)(\?|$|\/)/.test(p))).toEqual([]);

    // Open TeamConsole via Manage button
    fireEvent.click(screen.getByRole('button', { name: 'Manage Bots and groups' }));
    const dialog = await screen.findByRole('dialog');
    const modal = within(dialog);

    // Overview loads 7d usage lazily, shows attention banner, and still does NOT fetch capabilities/routines/search
    await waitFor(() => {
      expect(fetchedPaths.some((p) => p === 'GET /usage?range=7d')).toBe(true);
    });
    expect(fetchedPaths.some((p) => /\/(capabilities|routines|search)(\?|$|\/)/.test(p))).toBe(false);
    expect(modal.getByText(/Missing API key for deepseek/)).toBeVisible();
    expect(modal.getByText('12.4K')).toBeVisible();

    // Bots tab: Private badge, Main Bot toggle, Archive & Restore
    fireEvent.click(modal.getByRole('tab', { name: /^Bots/ }));
    expect(modal.getByText('Vault Bot')).toBeVisible();
    expect(modal.getByText('Private')).toBeVisible();
    const archiveButtons = modal.getAllByRole('button', { name: 'Archive' });
    fireEvent.click(archiveButtons[2]);
    await waitFor(() => {
      expect(savedBots.some((b) => b.id === 'secret' && b.archived === true)).toBe(true);
    });
    const restoreBtn = await modal.findByRole('button', { name: 'Restore' });
    fireEvent.click(restoreBtn);
    await waitFor(() => {
      expect(savedBots.some((b) => b.id === 'secret' && b.archived === false)).toBe(true);
    });

    // Groups tab: member count, admin, mode, archive
    fireEvent.click(modal.getByRole('tab', { name: /^Groups/ }));
    expect(modal.getByText('Engineering')).toBeVisible();
    expect(modal.getByText(/Admin first/)).toBeVisible();
    fireEvent.click(modal.getByRole('button', { name: 'Archive' }));
    await waitFor(() => {
      expect(savedRooms.some((r) => r.id === 'eng' && r.archived === true)).toBe(true);
    });

    // Routines tab: lazy GET /routines + pause/run controls
    expect(fetchedPaths.some((p) => p === 'GET /routines')).toBe(false);
    fireEvent.click(modal.getByRole('tab', { name: /^Routines/ }));
    expect(await modal.findByText('Daily Digest')).toBeVisible();
    expect(fetchedPaths.some((p) => p === 'GET /routines')).toBe(true);
    fireEvent.click(modal.getByRole('button', { name: 'Pause' }));
    await waitFor(() => {
      expect(routineControls).toContainEqual({ id: 'rt-1', version: 1, action: 'pause' });
    });

    // Models tab: lazy GET /capabilities + multi-select + batch switch with per-Bot report
    expect(fetchedPaths.some((p) => p === 'GET /capabilities')).toBe(false);
    fireEvent.click(modal.getByRole('tab', { name: /^Models/ }));
    await waitFor(() => {
      expect(fetchedPaths.some((p) => p === 'GET /capabilities')).toBe(true);
    });
    fireEvent.click(modal.getByRole('checkbox', { name: /Chief/ }));
    fireEvent.click(modal.getByRole('checkbox', { name: /Coder/ }));
    const modelSelect = modal.getByLabelText('Target model');
    const claudeOption = within(modelSelect).getByRole('option', { name: /Claude 4/ }) as HTMLOptionElement;
    fireEvent.change(modelSelect, { target: { value: claudeOption.value } });
    fireEvent.change(modal.getByLabelText('Reasoning effort'), { target: { value: 'high' } });
    fireEvent.click(modal.getByRole('button', { name: /Apply to 2/ }));

    await waitFor(() => {
      expect(batchRequests).toEqual([
        { bot_ids: ['chief', 'coder'], provider: 'anthropic', model: 'claude-4', reasoning: 'high' },
      ]);
    });
    expect(await modal.findByText('Provider credentials missing')).toBeVisible();
    expect(modal.getByText(/1 updated.*1 failed/)).toBeVisible();

    // Usage tab: pure SVG stacked bars, range switch, mode switch
    fireEvent.click(modal.getByRole('tab', { name: /^Usage/ }));
    const chart = await modal.findByRole('img', { name: /Token usage/ });
    expect(chart.tagName.toLowerCase()).toBe('svg');
    const rects = chart.querySelectorAll('rect[data-series]');
    expect(rects.length).toBeGreaterThan(0);
    for (const rect of rects) {
      const fill = rect.getAttribute('fill') ?? '';
      expect(fill).toMatch(/^var\(--bot-ink-/);
    }

    fireEvent.click(modal.getByRole('button', { name: '30d' }));
    await waitFor(() => {
      expect(fetchedPaths.some((p) => p === 'GET /usage?range=30d')).toBe(true);
    });

    fireEvent.click(modal.getByRole('button', { name: 'By model' }));
    await waitFor(() => {
      const modelRects = modal.getByRole('img', { name: /Token usage/ }).querySelectorAll('rect[data-series]');
      expect(Array.from(modelRects).some((r) => r.getAttribute('data-series') === 'openai/gpt-5')).toBe(true);
    });
  });

  it('aborts in-flight usage requests and ignores stale responses on rapid range switches', async () => {
    const signals: Array<{ range: BotUsageRange; signal?: AbortSignal; resolve: (r: BotUsageReport) => void }> = [];
    const client = makeMockClient({
      usageReport: vi.fn((range: BotUsageRange = '7d', signal?: AbortSignal) => new Promise<BotUsageReport>((resolve) => {
        signals.push({ range, signal, resolve });
      })),
    });

    render(<UsageView client={client} bots={[makeBot()]} />);
    expect(signals).toHaveLength(1);
    expect(signals[0].range).toBe('7d');

    fireEvent.click(screen.getByRole('button', { name: '24h' }));
    expect(signals[0].signal?.aborted).toBe(true);
    expect(signals).toHaveLength(2);
    expect(signals[1].range).toBe('24h');

    fireEvent.click(screen.getByRole('button', { name: '30d' }));
    expect(signals[1].signal?.aborted).toBe(true);
    expect(signals).toHaveLength(3);
    expect(signals[2].range).toBe('30d');

    // Resolve newest first, then stale earlier response
    await act(async () => {
      signals[2].resolve(makeUsageReport('30d', { total_tokens: 88800, calls: 42 }));
    });
    expect(await screen.findByText('88.8K')).toBeVisible();

    await act(async () => {
      signals[1].resolve(makeUsageReport('24h', { total_tokens: 1100, calls: 1 }));
    });
    // Must still display 30d report, never clobbered by stale 24h
    expect(screen.getByText('88.8K')).toBeVisible();
    expect(screen.queryByText('1.1K')).toBeNull();
  });
});

describe('Privacy Archive two-click 4-second confirmation', () => {
  it('requires two clicks within 4s to release a Private Archive entry and resets after 4s', async () => {
    vi.useFakeTimers();
    const releasePrivacy = vi.fn(async () => []);
    const client = makeMockClient({ releasePrivacy });
    const { sdk } = createTestUiSdk('agistack.bot');
    const data: BotSnapshot = {
      revision: 2,
      bots: [makeBot()],
      rooms: [],
      tasks: [],
      messages: [],
      private_archives: [
        {
          bot_id: 'priv-1',
          bot_name: 'Vault Bot',
          workspace: '/secret/finance',
          archived_at: 1700000000000,
        },
      ],
    };

    const { unmount } = render(
      <TeamConsole
        sdk={sdk}
        data={data}
        client={client}
        initialTab="bots"
        onSelectConversation={vi.fn()}
        onEditBot={vi.fn()}
        onEditRoom={vi.fn()}
        onCreateBot={vi.fn()}
        onCreateRoom={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    expect(screen.getByText('Protected after deletion')).toBeVisible();
    expect(screen.getByText('Vault Bot')).toBeVisible();

    // First click arms confirmation without releasing
    const releaseBtn = screen.getByRole('button', { name: 'Release protection' });
    fireEvent.click(releaseBtn);
    expect(releasePrivacy).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: /Confirm release/ })).toBeVisible();

    // Letting 4 seconds elapse disarms without calling API
    act(() => {
      vi.advanceTimersByTime(4100);
    });
    expect(releasePrivacy).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Release protection' })).toBeVisible();

    // Two clicks within 4s triggers POST /privacy/release
    fireEvent.click(screen.getByRole('button', { name: 'Release protection' }));
    act(() => {
      vi.advanceTimersByTime(2000);
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: /Confirm release/ }));
    });
    expect(releasePrivacy).toHaveBeenCalledTimes(1);
    expect(releasePrivacy).toHaveBeenCalledWith('priv-1');

    unmount();
  });
});

describe('TeamConsole Routines CRUD, run history, archived conversations, and Batch reasoning', () => {
  it('creates, edits, removes cross-conversation routines, lazily loads run history via GET /runs, and disables Manage in chat for archived conversations', async () => {
    const chief = makeBot({ id: 'chief', name: 'Chief', is_main: true });
    const oldBot = makeBot({ id: 'old-bot', name: 'Old Bot', is_main: false, archived: true });
    const room = makeRoom({ id: 'eng', name: 'Engineering', host_id: 'chief', members: ['chief'] });
    const existingRoutine: BotRoutine = {
      id: 'rt-1',
      version: 1,
      conversation_id: 'bot:chief',
      name: 'Morning Check',
      objective: 'Check build status',
      schedule: { kind: 'daily', time: '08:30', time_zone: 'UTC' },
      report: false,
      enabled: true,
      next_run_at: 1700700000000,
      exhausted: false,
      last_error: '',
    };
    const archivedRoutine: BotRoutine = {
      id: 'rt-arch',
      version: 1,
      conversation_id: 'bot:old-bot',
      name: 'Legacy Sync',
      objective: 'Old sync',
      schedule: { kind: 'daily', time: '10:00', time_zone: 'UTC' },
      report: false,
      enabled: false,
      next_run_at: null,
      exhausted: false,
      last_error: '',
    };
    const archivedRuns: BotRun[] = [
      {
        seq: 11,
        task: task({
          task_id: 'run-1',
          routine_id: 'rt-1',
          conversation_id: 'bot:chief',
          state: 'completed',
          objective: 'Check build status',
          result: 'All 42 checks passed',
          tokens: 320,
          created_at: 1700600000000,
        }),
      },
    ];

    const savedRoutines: BotRoutine[] = [];
    const controls: unknown[] = [];
    const runQueries: string[] = [];
    const { sdk } = createTestUiSdk('agistack.bot');
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      if (path === '/routines') return [existingRoutine, archivedRoutine] as never;
      if (path === '/routines/save') {
        const body = JSON.parse(String(init?.body)) as BotRoutine;
        const saved = { ...body, id: body.id || 'rt-new', version: body.version + 1 };
        savedRoutines.push(saved);
        return saved as never;
      }
      if (path === '/routines/control') {
        const body = JSON.parse(String(init?.body));
        controls.push(body);
        return { ...existingRoutine, version: existingRoutine.version + 1 } as never;
      }
      if (path.startsWith('/runs?')) {
        runQueries.push(path);
        return archivedRuns as never;
      }
      throw new Error('Unexpected fetch: ' + path);
    });

    const client = makeMockClient({
      routines: (signal?: AbortSignal) => sdk.routes.fetch<BotRoutine[]>('/routines', { signal }),
      saveRoutine: (r: BotRoutine) => sdk.routes.fetch<BotRoutine>('/routines/save', { method: 'POST', body: JSON.stringify(r) }),
      controlRoutine: (c) => sdk.routes.fetch<BotRoutine>('/routines/control', { method: 'POST', body: JSON.stringify(c) }),
      runs: (routineId: string, before?: number, signal?: AbortSignal) =>
        sdk.routes.fetch<BotRun[]>(
          '/runs?routine_id=' + encodeURIComponent(routineId) + (before != null ? '&before=' + before : ''),
          { signal },
        ),
    });
    const data: BotSnapshot = { revision: 2, bots: [chief, oldBot], rooms: [room], tasks: [], messages: [] };

    render(
      <TeamConsole
        sdk={sdk}
        data={data}
        client={client}
        initialTab="routines"
        onSelectConversation={vi.fn()}
        onEditBot={vi.fn()}
        onEditRoom={vi.fn()}
        onCreateBot={vi.fn()}
        onCreateRoom={vi.fn()}
        onOpenRoutines={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    expect(await screen.findByText('Morning Check')).toBeVisible();
    expect(screen.getByText('Legacy Sync')).toBeVisible();
    // Zero eager /runs fetches before user expands run history
    expect(runQueries).toEqual([]);

    // Archived conversation routine has Manage in chat disabled
    const manageBtns = screen.getAllByRole('button', { name: 'Manage in chat' });
    expect(manageBtns[0]).toBeEnabled();
    expect(manageBtns[1]).toBeDisabled();

    // Expanding Run history lazily fetches GET /runs?routine_id=rt-1
    const historySummaries = screen.getAllByText('Run history');
    fireEvent.click(historySummaries[0]);
    await waitFor(() => {
      expect(runQueries).toContain('/runs?routine_id=rt-1');
    });
    const runBtn = await screen.findByRole('button', { name: /Completed/ });
    fireEvent.click(runBtn);
    expect(await screen.findByText('All 42 checks passed')).toBeVisible();

    // Create a new cross-conversation routine targeting the Engineering group
    fireEvent.click(screen.getByRole('button', { name: 'New routine' }));
    fireEvent.change(screen.getByLabelText('Conversation'), { target: { value: 'room:eng' } });
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Weekly Release' } });
    fireEvent.change(screen.getByLabelText('Instructions'), { target: { value: 'Draft changelog' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(savedRoutines).toContainEqual(
        expect.objectContaining({
          conversation_id: 'room:eng',
          name: 'Weekly Release',
          objective: 'Draft changelog',
        }),
      );
    });
    expect(await screen.findByText('Weekly Release')).toBeVisible();

    // Edit existing Morning Check routine
    const editButtons = screen.getAllByRole('button', { name: 'Edit' });
    fireEvent.click(editButtons[0]);
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Morning Check Updated' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(savedRoutines).toContainEqual(
        expect.objectContaining({ id: 'rt-1', name: 'Morning Check Updated' }),
      );
    });

    // Remove routine via confirmation
    const removeButtons = screen.getAllByRole('button', { name: 'Remove' });
    fireEvent.click(removeButtons[0]);
    fireEvent.click(screen.getByRole('button', { name: 'Confirm removal' }));
    await waitFor(() => {
      expect(controls).toContainEqual(expect.objectContaining({ id: 'rt-1', action: 'remove' }));
    });
  });

  it('separates Keep existing (omits reasoning) from Use default (sends reasoning: "") in Batch Models', async () => {
    const batchRequests: BotBatchModelRequest[] = [];
    const client = makeMockClient({
      capabilities: vi.fn(async () => ({
        root: '/repo',
        tools: [],
        targets: [],
        models: [{ provider: 'openai', model: 'gpt-5', name: 'GPT-5', active: true }],
      })),
      batchModels: vi.fn(async (req: BotBatchModelRequest) => {
        batchRequests.push(req);
        return { updated: req.bot_ids.length, failed: 0, results: req.bot_ids.map((bot_id) => ({ bot_id, ok: true })) };
      }),
    });
    const { sdk } = createTestUiSdk('agistack.bot');
    const data: BotSnapshot = {
      revision: 1,
      bots: [makeBot({ id: 'chief', name: 'Chief', reasoning: 'high' })],
      rooms: [],
      tasks: [],
      messages: [],
    };

    render(
      <TeamConsole
        sdk={sdk}
        data={data}
        client={client}
        initialTab="models"
        onSelectConversation={vi.fn()}
        onEditBot={vi.fn()}
        onEditRoom={vi.fn()}
        onCreateBot={vi.fn()}
        onCreateRoom={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const reasoningSelect = await screen.findByLabelText('Reasoning effort');
    expect(within(reasoningSelect).getByRole('option', { name: 'Keep existing' })).toBeInTheDocument();
    expect(within(reasoningSelect).getByRole('option', { name: 'Use default' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('checkbox', { name: /Chief/ }));
    // 1. Default "Keep existing" MUST omit reasoning from request payload
    fireEvent.click(screen.getByRole('button', { name: /Apply to 1/ }));
    await waitFor(() => expect(batchRequests).toHaveLength(1));
    expect('reasoning' in batchRequests[0]).toBe(false);

    // 2. Selecting "Use default" MUST send reasoning: ""
    const resetOption = within(reasoningSelect).getByRole('option', { name: 'Use default' }) as HTMLOptionElement;
    fireEvent.change(reasoningSelect, { target: { value: resetOption.value } });
    fireEvent.click(screen.getByRole('button', { name: /Apply to 1/ }));
    await waitFor(() => expect(batchRequests).toHaveLength(2));
    expect(batchRequests[1]).toEqual({ bot_ids: ['chief'], provider: '', model: '', reasoning: '' });
  });

  it('hides Duplicate for Private Bots, duplicates public Bots cleanly, toggles Main Bot, and supports narrow stacked back bar', async () => {
    const saveBot = vi.fn(async (b: BotDefinition) => ({ ...b, version: b.version + 1 }));
    const onEditBot = vi.fn();
    const client = makeMockClient({ saveBot });
    const { sdk } = createTestUiSdk('agistack.bot');
    const priv = makeBot({
      id: 'priv',
      name: 'Vault',
      is_main: false,
      private: true,
      autonomous: false,
      workspace: '/secret',
      memory: 'top-secret',
      tools: ['bash'],
      targets: ['bot:chief'],
    });
    const coder = makeBot({
      id: 'coder',
      name: 'Coder',
      is_main: false,
      workspace: '/repo',
      memory: 'private-note',
      tools: ['bash'],
      targets: ['bot:chief'],
    });
    const data: BotSnapshot = { revision: 1, bots: [coder, priv], rooms: [], tasks: [], messages: [] };

    render(
      <TeamConsole
        sdk={sdk}
        data={data}
        client={client}
        initialTab="bots"
        onSelectConversation={vi.fn()}
        onEditBot={onEditBot}
        onEditRoom={vi.fn()}
        onCreateBot={vi.fn()}
        onCreateRoom={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole('switch', { name: 'Set Coder as Main Bot' }));
    await waitFor(() => {
      expect(saveBot).toHaveBeenCalledWith(expect.objectContaining({ id: 'coder', is_main: true }));
    });

    // Private Bot ("Vault") must NOT expose Duplicate; only public "Coder" has a Duplicate button.
    const dupButtons = screen.getAllByRole('button', { name: 'Duplicate' });
    expect(dupButtons).toHaveLength(1);
    fireEvent.click(dupButtons[0]);
    expect(onEditBot).toHaveBeenCalledWith(
      expect.objectContaining({
        id: '',
        name: 'Coder copy',
        private: false,
        is_main: false,
        autonomous: true,
        workspace: '',
        memory: '',
        tools: [],
        targets: [],
      }),
    );

    const layout = document.querySelector('.bt-console-layout');
    expect(layout).toHaveAttribute('data-mobile-view', 'content');
    fireEvent.click(screen.getByRole('button', { name: 'All sections' }));
    expect(layout).toHaveAttribute('data-mobile-view', 'nav');
    fireEvent.click(screen.getByRole('tab', { name: /^Usage/ }));
    expect(layout).toHaveAttribute('data-mobile-view', 'content');
    expect(await screen.findByRole('img', { name: /Token usage/ })).toBeVisible();
  });
});
