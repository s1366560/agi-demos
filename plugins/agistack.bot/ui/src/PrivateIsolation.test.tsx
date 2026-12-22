import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';

import BotWorkspace from './BotWorkspace';
import { Connections } from './Connections';
import { BotEditor, RoomEditor } from './Editors';
import { TeamConsole } from './TeamConsole';
import { UsageView } from './UsageView';
import { draftBot, type BotClient } from './client';
import { RecoveryProvider } from './recovery';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotUsageRange } from '@agistack/bot-contracts/generated/BotUsageRange';
import type { BotUsageReport } from '@agistack/bot-contracts/generated/BotUsageReport';

const publicBot: BotDefinition = {
  ...draftBot(),
  id: 'chief',
  name: 'Chief',
  role: 'Coordinator',
  is_main: true,
  autonomous: true,
  version: 1,
};

const helperBot: BotDefinition = {
  ...draftBot(),
  id: 'helper',
  name: 'Helper',
  role: 'Engineer',
  autonomous: false,
  version: 1,
};

const privateBot: BotDefinition = {
  ...draftBot(),
  id: 'vault',
  name: 'SecretVault',
  role: 'Private',
  private: true,
  autonomous: false,
  workspace: '/repo/secret',
  version: 1,
};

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
    data: { revision: 1, bots: [publicBot, helperBot, privateBot], rooms: [], tasks: [], messages: [] },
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
    usageReport: vi.fn(async () => {
      throw new Error('offline');
    }),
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
  cleanup();
  vi.restoreAllMocks();
});

describe('Private Bot UI isolation, Inbox archived-safe navigation, and UsageView polish', () => {
  it('hides Duplicate for Private Bots in TeamConsole and BotEditor while keeping it for public Bots', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const client = makeMockClient();
    const data: BotSnapshot = {
      revision: 1,
      bots: [publicBot, privateBot],
      rooms: [],
      tasks: [],
      messages: [],
    };

    const { unmount } = render(
      <TeamConsole
        open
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

    // Only 1 Duplicate button (for public Chief), NOT for SecretVault.
    const dupButtons = screen.getAllByRole('button', { name: 'Duplicate' });
    expect(dupButtons).toHaveLength(1);
    unmount();

    // BotEditor hides Duplicate when editing a Private Bot and shows it for a public Bot.
    const { rerender } = render(
      <BotEditor
        initial={privateBot}
        bots={[publicBot, privateBot]}
        client={client}
        select={vi.fn()}
        close={vi.fn()}
      />,
    );
    await waitFor(() => expect(client.capabilities).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole('button', { name: 'Duplicate' })).toBeNull();

    rerender(
      <BotEditor
        key="public"
        initial={publicBot}
        bots={[publicBot, privateBot]}
        client={client}
        select={vi.fn()}
        close={vi.fn()}
      />,
    );
    await waitFor(() => expect(screen.getByRole('button', { name: 'Duplicate' })).toBeInTheDocument());
  });

  it('excludes Private Bots from RoomEditor eligible pickers and Connections peer targets', () => {
    const client = makeMockClient();
    const initialRoom: BotRoom = {
      id: '',
      name: 'New Room',
      host_id: publicBot.id,
      members: [publicBot.id],
      archived: false,
      version: 0,
    };

    const { unmount } = render(
      <RoomEditor
        initial={initialRoom}
        bots={[publicBot, helperBot, privateBot]}
        client={client}
        select={vi.fn()}
        close={vi.fn()}
      />,
    );
    expect(screen.queryByText(/SecretVault/)).toBeNull();
    expect(screen.getByLabelText('Helper')).toBeInTheDocument();
    unmount();

    render(
      <Connections
        value={helperBot}
        patch={vi.fn()}
        bots={[publicBot, helperBot, privateBot]}
        suggested={[]}
        moved={false}
      />,
    );
    expect(screen.getByLabelText('Chief')).toBeInTheDocument();
    expect(screen.queryByLabelText('SecretVault')).toBeNull();
  });

  it('excludes Private Bots from DM @mentions and createRoom default host_id in BotWorkspace', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const snap: BotSnapshot = {
      revision: 1,
      bots: [privateBot, publicBot, helperBot],
      rooms: [],
      tasks: [],
      messages: [],
    };
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path) => {
      if (path === '/snapshot' || path.startsWith('/events')) return snap;
      if (path === '/capabilities') return { root: '/repo', tools: [], targets: [], models: [] };
      return [];
    });

    Object.defineProperty(window, 'innerWidth', { writable: true, configurable: true, value: 1200 });
    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    const textarea = (await screen.findByRole('textbox')) as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: '@', selectionStart: 1 } });
    textarea.setSelectionRange(1, 1);
    fireEvent.select(textarea);

    expect(screen.getByRole('option', { name: /@Helper/ })).toBeVisible();
    expect(screen.queryByRole('option', { name: /@SecretVault/ })).toBeNull();

    // Open New Group from sidebar "+" menu when Private Bot is first in bots list -> default host must be public Chief, not SecretVault.
    fireEvent.click(screen.getByRole('button', { name: /New/i }));
    fireEvent.click(screen.getByRole('menuitem', { name: /New group/i }));
    const coordSelect = (await screen.findByRole('combobox')) as HTMLSelectElement;
    expect(coordSelect.value).toBe('chief');
  });

  it('omits EmptyState on UsageView error and clamps stacked bar segments at PAD_TOP', async () => {
    const failingClient = makeMockClient({
      usageReport: vi.fn(async () => {
        throw { status: 500 };
      }),
    });
    const { rerender } = render(<UsageView client={failingClient} bots={[publicBot]} />);
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(screen.queryByText(/No usage recorded yet/i)).toBeNull();

    // Clamping test: 150 tiny series with min segment height 1.5 each where total stackedHeight (225) exceeds PLOT_H (172).
    const byModel: Record<string, number> = {};
    for (let i = 0; i < 150; i += 1) byModel[`p/m${i}`] = 1;
    const clampedReport: BotUsageReport = {
      range: '7d' as BotUsageRange,
      from_ms: 1700000000000,
      to_ms: 1700604800000,
      input_tokens: 130,
      output_tokens: 20,
      total_tokens: 150,
      calls: 150,
      buckets: [
        {
          label: 'Mon',
          start_ms: 1700000000000,
          input_tokens: 130,
          output_tokens: 20,
          total_tokens: 150,
          calls: 150,
          by_bot: { chief: 150 },
          by_model: byModel,
        },
      ],
      by_bot: [{ key: 'chief', label: 'Chief', input_tokens: 130, output_tokens: 20, total_tokens: 150, calls: 150 }],
      by_model: Object.keys(byModel).map((key) => ({
        key,
        label: key,
        provider: 'p',
        input_tokens: 1,
        output_tokens: 0,
        total_tokens: 1,
        calls: 1,
      })),
      by_kind: [],
    };
    const okClient = makeMockClient({
      usageReport: vi.fn(async () => clampedReport),
    });
    rerender(<UsageView key="ok" client={okClient} bots={[publicBot]} />);
    await waitFor(() => expect(screen.getByRole('img', { name: /usage/i })).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: /By model/i }));
    const rects = Array.from(document.querySelectorAll('svg.bt-usage-svg rect'));
    expect(rects.length).toBeGreaterThan(0);
    expect(rects.length).toBeLessThan(150);
    for (const rect of rects) {
      const y = Number(rect.getAttribute('y'));
      const h = Number(rect.getAttribute('height'));
      expect(y).toBeGreaterThanOrEqual(14);
      expect(h).toBeGreaterThan(0);
      expect(y + h).toBeLessThanOrEqual(186.001);
    }
  });

  it('guards InboxView View in chat with archived-safe openSource in BotWorkspace', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const archivedBot: BotDefinition = { ...helperBot, id: 'old-bot', name: 'OldBot', archived: true };
    const snap: BotSnapshot = {
      revision: 1,
      bots: [publicBot, archivedBot],
      rooms: [],
      tasks: [],
      messages: [],
      inbox: {
        count: 1,
        decide_count: 0,
        fix_count: 1,
        suggest_count: 0,
        items: [
          {
            id: 'failed:t-old',
            group: 'fix',
            kind: 'failed',
            ref_id: 't-old',
            conversation_id: 'bot:old-bot',
            bot_id: 'old-bot',
            room_id: undefined,
            task_id: undefined,
            title: 'OldBot failed',
            summary: 'Stale failure',
            created_at: 1700000000000,
          },
        ],
      },
    };
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path) => {
      if (path === '/snapshot' || path.startsWith('/events')) return snap;
      return [];
    });

    Object.defineProperty(window, 'innerWidth', { writable: true, configurable: true, value: 1200 });
    render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    fireEvent.click(await screen.findByRole('button', { name: /Task center/i }));
    fireEvent.click(await screen.findByRole('button', { name: 'View in chat' }));
    expect(await screen.findByText(/Restore the archived conversation in Manage first/i)).toBeVisible();
  });
});
