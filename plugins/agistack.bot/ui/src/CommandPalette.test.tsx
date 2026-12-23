import '@testing-library/jest-dom/vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';

import BotWorkspace from './BotWorkspace';
import { CommandPalette } from './CommandPalette';
import { TeamConsole } from './TeamConsole';
import { draftBot, type BotClient } from './client';
import { message } from './fixtures';
import { RecoveryProvider } from './recovery';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSearchResult } from '@agistack/bot-contracts/generated/BotSearchResult';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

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
    payload: { text: 'Deployment checklist ready', objective: '', deliverables: [] },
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
    searchMessages: vi.fn(async () => []),
    usageReport: vi.fn(async () => ({
      range: '7d', from_ms: 0, to_ms: 0, input_tokens: 0, output_tokens: 0,
      total_tokens: 0, calls: 0, buckets: [], by_bot: [], by_model: [], by_kind: [],
    })),
    ...overrides,
  } as unknown as BotClient;
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('CommandPalette (Cmd/Ctrl+K) search, keyboard nav, modal guards, and jump-to-message', () => {
  it('opens CommandPalette on Ctrl+K / Meta+K (ignoring IME), restores focus on Escape, and keeps jumped message focus on Enter', async () => {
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

    // Re-open with Ctrl+K while chiefBtn is focused, search debounced hit, jump via Enter
    chiefBtn.focus();
    fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
    const openPalette = await screen.findByRole('dialog', { name: 'Search Bots and groups' });
    const input = within(openPalette).getByRole('searchbox');

    fireEvent.change(input, { target: { value: 'Rollback' } });
    expect(searchQueries).toHaveLength(0);

    await waitFor(() => {
      expect(searchQueries.some((p) => p.includes('q=Rollback'))).toBe(true);
    }, { timeout: 1500 });

    const hitOption = await within(openPalette).findByRole('option', { name: /Rollback script verified/ });
    expect(hitOption).toBeVisible();

    // IME Enter must be ignored
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
    expect(screen.getByRole('dialog', { name: 'Search Bots and groups' })).toBeVisible();

    // Real Enter jumps to matched message and MUST NOT clobber focus back to chiefBtn
    fireEvent.keyDown(input, { key: 'Enter' });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();
    });

    const coderBtn = screen.getByRole('button', { name: 'Coder' });
    expect(coderBtn).toHaveAttribute('aria-current', 'true');
    const log = screen.getByRole('log');
    expect(await within(log).findByText('Rollback script verified')).toBeVisible();
    const targetRow = log.querySelector<HTMLElement>('[data-message-id="msg-42"]');
    expect(targetRow).not.toBeNull();
    expect(document.activeElement).toBe(targetRow);
    expect(document.activeElement).not.toBe(chiefBtn);
  });

  it('ignores Cmd/Ctrl+K when an [aria-modal="true"] dialog or <dialog open> is present', async () => {
    const snapshot: BotSnapshot = {
      revision: 1,
      bots: [makeBot()],
      rooms: [],
      tasks: [],
      messages: [],
      sections: [],
    };
    const { sdk } = createTestUiSdk('agistack.bot');
    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path) => {
      if (path === '/snapshot' || path.startsWith('/events')) return snapshot as never;
      return [] as never;
    });

    const { container } = render(
      <RecoveryProvider value={emptyRecovery()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );
    await screen.findByRole('button', { name: 'Chief' });

    // External [aria-modal="true"] blocks Ctrl+K and Meta+K
    const ariaModal = document.createElement('div');
    ariaModal.setAttribute('role', 'dialog');
    ariaModal.setAttribute('aria-modal', 'true');
    document.body.appendChild(ariaModal);
    try {
      fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
      fireEvent.keyDown(window, { key: 'k', metaKey: true });
      expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();
    } finally {
      ariaModal.remove();
    }

    // External <dialog open> blocks Ctrl+K and Meta+K
    const nativeDialog = document.createElement('dialog');
    nativeDialog.setAttribute('open', '');
    container.appendChild(nativeDialog);
    try {
      fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
      fireEvent.keyDown(window, { key: 'k', metaKey: true });
      expect(screen.queryByRole('dialog', { name: 'Search Bots and groups' })).toBeNull();
    } finally {
      nativeDialog.remove();
    }
  });

  it('keeps underlying Dialog open when Escape is pressed over an overlying <dialog open> or later [aria-modal="true"]', () => {
    const onCloseConsole = vi.fn();
    const { sdk } = createTestUiSdk('agistack.bot');
    const data: BotSnapshot = { revision: 1, bots: [makeBot()], rooms: [], tasks: [], messages: [] };
    const client = makeMockClient();

    function LayeredHarness() {
      const [nativeOpen, setNativeOpen] = useState(true);
      const [ariaOpen, setAriaOpen] = useState(false);
      return (
        <>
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
            onClose={onCloseConsole}
          />
          {nativeOpen && (
            <dialog open aria-label="Native overlay">
              <button type="button" onClick={() => setNativeOpen(false)}>Close native</button>
            </dialog>
          )}
          {ariaOpen && (
            <div role="dialog" aria-modal="true" aria-label="External modal">
              <button type="button" onClick={() => setAriaOpen(false)}>Close external</button>
            </div>
          )}
          <button type="button" onClick={() => setNativeOpen(false)}>Hide native</button>
          <button type="button" onClick={() => setAriaOpen(true)}>Show external</button>
          <button type="button" onClick={() => setAriaOpen(false)}>Hide external</button>
        </>
      );
    }

    render(<LayeredHarness />);
    expect(screen.getByRole('dialog', { name: 'Team settings' })).toBeVisible();

    // 1. Native <dialog open> present: Escape must NOT close TeamConsole
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onCloseConsole).not.toHaveBeenCalled();

    // Remove native <dialog open>, add an external later [aria-modal="true"] appended to body
    fireEvent.click(screen.getByRole('button', { name: 'Hide native' }));
    const externalModal = document.createElement('div');
    externalModal.setAttribute('role', 'dialog');
    externalModal.setAttribute('aria-modal', 'true');
    document.body.appendChild(externalModal);
    try {
      fireEvent.keyDown(document, { key: 'Escape' });
      expect(onCloseConsole).not.toHaveBeenCalled();
    } finally {
      externalModal.remove();
    }

    // Once overlays are gone, Escape closes TeamConsole cleanly
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onCloseConsole).toHaveBeenCalledTimes(1);
  });

  it('navigates CommandPalette items with ArrowDown/ArrowUp and opens Batch Models console tab for model matches', async () => {
    const onSelectConversation = vi.fn();
    const onOpenConsole = vi.fn();
    const onJumpMessage = vi.fn();
    const onClose = vi.fn();
    const client = makeMockClient({ searchMessages: vi.fn(async () => []) });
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
    const data: BotSnapshot = { revision: 1, bots: [makeBot()], rooms: [], tasks: [], messages: [] };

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
    act(() => { vi.advanceTimersByTime(250); });
    expect(pending).toHaveLength(1);
    expect(pending[0].q).toBe('alpha');

    fireEvent.change(input, { target: { value: 'omega' } });
    expect(pending[0].signal?.aborted).toBe(true);
    act(() => { vi.advanceTimersByTime(250); });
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
});
