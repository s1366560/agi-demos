import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';

import BotWorkspace from './BotWorkspace';
import { CommandPalette } from './CommandPalette';
import { TeamConsole } from './TeamConsole';
import { UsageView } from './UsageView';
import { draftBot, type BotClient } from './client';
import { message } from './fixtures';
import { RecoveryProvider } from './recovery';

import type { BotBatchModelRequest } from '@agistack/bot-contracts/generated/BotBatchModelRequest';
import type { BotBatchModelResult } from '@agistack/bot-contracts/generated/BotBatchModelResult';
import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotRoutine } from '@agistack/bot-contracts/generated/BotRoutine';
import type { BotSearchResult } from '@agistack/bot-contracts/generated/BotSearchResult';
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

describe('CommandPalette (Cmd/Ctrl+K) search, keyboard nav, and jump-to-message', () => {
  it('opens CommandPalette on Ctrl+K / Meta+K (ignoring IME composition & open modals), searches Bots/Groups/Messages, and jumps to match', async () => {
    const chief = makeBot({ id: 'chief', name: 'Chief', role: 'Lead', provider: 'openai', model: 'gpt-5' });
    const coder = makeBot({ id: 'coder', name: 'Coder', role: 'Engineer', is_main: false, provider: 'deepseek', model: 'deepseek-chat' });
    const room = makeRoom({ id: 'eng', name: 'Engineering' });
    const targetMsg = makeMessage({
      message_id: 'msg-42',
      seq: 42,
      conversation_id: 'bot:coder',
      from: 'bot:coder',
      payload: { text: 'Rollback script verified', objective: '', deliverables: [] },
    });
    const snapshot: BotSnapshot = {
      revision: 4,
      bots: [chief, coder],
      rooms: [room],
      tasks: [],
      messages: [makeMessage(), targetMsg],
      sections: [],
    };
    const searchHits: BotSearchResult[] = [
      {
        message_id: 'msg-42',
        conversation_id: 'bot:coder',
        task_id: 'task-42',
        seq: 42,
        from: 'bot:coder',
        snippet: 'Rollback script verified',
        created_at: 1700001000000,
      },
    ];

    const searchQueries: string[] = [];
    const { sdk } = createTestUiSdk('agistack.bot');
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path) => {
      if (path === '/snapshot' || path.startsWith('/events')) return snapshot as never;
      if (path.startsWith('/history?')) {
        if (path.includes('bot%3Acoder')) return [targetMsg] as never;
        return [makeMessage()] as never;
      }
      if (path.startsWith('/search?')) {
        searchQueries.push(path);
        return searchHits as never;
      }
      if (path === '/control') return { ok: true } as never;
      return [] as never;
    });

    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    const chiefBtn = await screen.findByRole('button', { name: 'Chief' });
    expect(searchQueries).toEqual([]);

    // IME composition must NOT open CommandPalette
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true, isComposing: true });
    expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();
    fireEvent.keyDown(window, { key: 'k', metaKey: true, keyCode: 229 });
    expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();

    // Focus chief button, press Meta+K -> opens CommandPalette, Escape closes & restores focus
    chiefBtn.focus();
    fireEvent.keyDown(window, { key: 'k', metaKey: true });
    const palette = await screen.findByRole('dialog', { name: 'Search Bots and groups' });
    expect(palette).toBeVisible();

    fireEvent.keyDown(within(palette).getByRole('searchbox'), { key: 'Escape' });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();
    });
    expect(document.activeElement).toBe(chiefBtn);

    // Re-open with Ctrl+K, search debounced message hit, navigate with ArrowDown + Enter
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
    const openPalette = await screen.findByRole('dialog', { name: 'Search Bots and groups' });
    const input = within(openPalette).getByRole('searchbox');

    fireEvent.change(input, { target: { value: 'Rollback' } });
    // Debounce 220ms: must not fire immediately synchronously
    expect(searchQueries).toHaveLength(0);

    await waitFor(() => {
      expect(searchQueries.some((p) => p.includes('q=Rollback'))).toBe(true);
    }, { timeout: 1500 });

    const hitOption = await within(openPalette).findByRole('option', { name: /Rollback script verified/ });
    expect(hitOption).toBeVisible();

    // IME Enter must be ignored
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
    expect(screen.getByRole('dialog', { name: 'Search Bots and groups' })).toBeVisible();

    // Real Enter jumps to the matched message & conversation
    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();
    });

    // Switched to Coder conversation and displays matched message in log
    const coderBtn = screen.getByRole('button', { name: 'Coder' });
    expect(coderBtn).toHaveAttribute('aria-current', 'true');
    const log = screen.getByRole('log');
    expect(await within(log).findByText('Rollback script verified')).toBeVisible();
  });

  it('navigates CommandPalette items with ArrowDown/ArrowUp and opens Batch Models console tab for model matches', async () => {
    const onSelectConversation = vi.fn();
    const onOpenConsole = vi.fn();
    const onJumpMessage = vi.fn();
    const onClose = vi.fn();
    const client = makeMockClient({
      searchMessages: vi.fn(async () => []),
    });
    const data: BotSnapshot = {
      revision: 1,
      bots: [
        makeBot({ id: 'chief', name: 'Chief', provider: 'openai', model: 'gpt-5' }),
        makeBot({ id: 'coder', name: 'Coder', is_main: false, provider: 'anthropic', model: 'claude-4' }),
      ],
      rooms: [makeRoom()],
      tasks: [],
      messages: [],
    };

    render(
      <CommandPalette
        open
        data={data}
        client={client}
        onSelectConversation={onSelectConversation}
        onOpenConsole={onOpenConsole}
        onJumpMessage={onJumpMessage}
        onClose={onClose}
      />,
    );

    const input = screen.getByRole('searchbox');
    const options = screen.getAllByRole('option');
    expect(options[0]).toHaveAttribute('aria-selected', 'true');

    fireEvent.keyDown(input, { key: 'ArrowDown' });
    expect(screen.getAllByRole('option')[1]).toHaveAttribute('aria-selected', 'true');

    fireEvent.keyDown(input, { key: 'ArrowUp' });
    expect(screen.getAllByRole('option')[0]).toHaveAttribute('aria-selected', 'true');

    // Filter for a model and press Enter -> jumps to console 'models' tab
    fireEvent.change(input, { target: { value: 'claude-4' } });
    const modelOption = await screen.findByRole('option', { name: /anthropic\/claude-4/ });
    fireEvent.click(modelOption);
    expect(onOpenConsole).toHaveBeenCalledWith('models');
    expect(onClose).toHaveBeenCalled();
  });

  it('aborts stale debounced search requests when the query changes rapidly', async () => {
    vi.useFakeTimers();
    const pending: Array<{ q: string; signal?: AbortSignal; resolve: (hits: BotSearchResult[]) => void }> = [];
    const client = makeMockClient({
      searchMessages: vi.fn((q: string, opts?: { signal?: AbortSignal }) => new Promise<BotSearchResult[]>((resolve) => {
        pending.push({ q, signal: opts?.signal, resolve });
      })),
    });
    const data: BotSnapshot = {
      revision: 1,
      bots: [makeBot()],
      rooms: [],
      tasks: [],
      messages: [],
    };

    render(
      <CommandPalette
        open
        data={data}
        client={client}
        onSelectConversation={vi.fn()}
        onOpenConsole={vi.fn()}
        onJumpMessage={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    const input = screen.getByRole('searchbox');
    fireEvent.change(input, { target: { value: 'alpha' } });
    act(() => {
      vi.advanceTimersByTime(250);
    });
    expect(pending).toHaveLength(1);
    expect(pending[0].q).toBe('alpha');

    fireEvent.change(input, { target: { value: 'omega' } });
    expect(pending[0].signal?.aborted).toBe(true);
    act(() => {
      vi.advanceTimersByTime(250);
    });
    expect(pending).toHaveLength(2);
    expect(pending[1].q).toBe('omega');

    await act(async () => {
      pending[1].resolve([
        { message_id: 'm2', conversation_id: 'bot:chief', task_id: 't2', seq: 2, from: 'bot:chief', snippet: 'Omega fresh hit', created_at: 2 },
      ]);
      pending[0].resolve([
        { message_id: 'm1', conversation_id: 'bot:chief', task_id: 't1', seq: 1, from: 'bot:chief', snippet: 'Alpha stale hit', created_at: 1 },
      ]);
    });

    expect(screen.getByRole('option', { name: /Omega fresh hit/ })).toBeVisible();
    expect(screen.queryByRole('option', { name: /Alpha stale hit/ })).toBeNull();
  });

  it('duplicates a Private Bot as non-private, toggles Main Bot, and supports narrow stacked back bar', async () => {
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
    const coder = makeBot({ id: 'coder', name: 'Coder', is_main: false });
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

    // Main Bot toggle on non-private Coder
    fireEvent.click(screen.getByRole('switch', { name: 'Set Coder as Main Bot' }));
    await waitFor(() => {
      expect(saveBot).toHaveBeenCalledWith(expect.objectContaining({ id: 'coder', is_main: true }));
    });

    // Duplicate private Vault Bot -> clean non-private draft
    const dupButtons = screen.getAllByRole('button', { name: 'Duplicate' });
    fireEvent.click(dupButtons[1]);
    expect(onEditBot).toHaveBeenCalledWith(
      expect.objectContaining({
        id: '',
        name: 'Vault copy',
        private: false,
        is_main: false,
        autonomous: true,
        workspace: '',
        memory: '',
        tools: [],
        targets: [],
      }),
    );

    // Narrow viewport back bar toggles stacked menu vs content view
    const layout = document.querySelector('.bt-console-layout');
    expect(layout).toHaveAttribute('data-mobile-view', 'content');
    fireEvent.click(screen.getByRole('button', { name: 'All sections' }));
    expect(layout).toHaveAttribute('data-mobile-view', 'nav');
    fireEvent.click(screen.getByRole('tab', { name: /^Usage/ }));
    expect(layout).toHaveAttribute('data-mobile-view', 'content');
    expect(await screen.findByRole('img', { name: /Token usage/ })).toBeVisible();
  });
});
