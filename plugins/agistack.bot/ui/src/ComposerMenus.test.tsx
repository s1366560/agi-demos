import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useRef, useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';

import BotWorkspace from './BotWorkspace';
import { draftBot } from './client';
import {
  applyMentionInsert,
  ComposerMenus,
  detectComposerTrigger,
  insertMentionAtSelection,
  type SlashCommandId,
} from './ComposerMenus';
import { RecoveryProvider } from './recovery';
import { Dialog } from './ui/Controls';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotGroupGoal } from '@agistack/bot-contracts/generated/BotGroupGoal';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

const chief: BotDefinition = { ...draftBot(), id: 'chief', name: 'Chief', role: 'Lead', is_main: true };
const coder: BotDefinition = { ...draftBot(), id: 'coder', name: 'Coder', role: 'Engineer' };
const reviewer: BotDefinition = { ...draftBot(), id: 'reviewer', name: 'Reviewer', role: 'QA' };

const roomWithAdmin: BotRoom = {
  id: 'eng',
  name: 'Engineering',
  host_id: 'chief',
  members: ['chief', 'coder', 'reviewer'],
  version: 1,
  archived: false,
};

const roomWithoutAdmin: BotRoom = {
  ...roomWithAdmin,
  id: 'open',
  host_id: '',
  members: ['coder', 'reviewer'],
};

interface HarnessProps {
  initialText?: string;
  initialCaret?: number;
  room?: BotRoom;
  bot?: BotDefinition;
  bots?: BotDefinition[];
  mentionTargets?: BotDefinition[];
  suppressed?: boolean;
  onSlash?: (cmd: SlashCommandId) => void;
  onParentEscape?: () => void;
  onSend?: (text: string) => void;
}

function ComposerHarness({
  initialText = '',
  initialCaret,
  room,
  bot = chief,
  bots = [chief, coder, reviewer],
  mentionTargets = [coder, reviewer],
  suppressed = false,
  onSlash = vi.fn(),
  onParentEscape = vi.fn(),
  onSend = vi.fn(),
}: HarnessProps) {
  const [text, setText] = useState(initialText);
  const [caret, setCaret] = useState(initialCaret ?? initialText.length);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const keyHandlerRef = useRef<(e: React.KeyboardEvent<HTMLTextAreaElement>) => boolean>(() => false);

  return (
    <div
      onKeyDown={(e) => {
        if (e.key === 'Escape') onParentEscape();
      }}
    >
      <ComposerMenus
        text={text}
        caret={caret}
        inputRef={inputRef}
        room={room}
        bot={bot}
        bots={bots}
        mentionTargets={mentionTargets}
        suppressed={suppressed}
        onChangeText={(nextText, nextCaret) => {
          setText(nextText);
          setCaret(nextCaret);
        }}
        onSlashCommand={onSlash}
        keyHandlerRef={keyHandlerRef}
      />
      <textarea
        ref={inputRef}
        aria-label="Composer"
        value={text}
        onChange={(e) => {
          setText(e.target.value);
          setCaret(e.target.selectionStart ?? e.target.value.length);
        }}
        onSelect={(e) => setCaret(e.currentTarget.selectionStart ?? 0)}
        onKeyDown={(e) => {
          if (keyHandlerRef.current(e)) return;
          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
          if (e.key === 'Enter' && !e.shiftKey) {
            e.preventDefault();
            onSend(text);
          }
        }}
      />
    </div>
  );
}

describe('ComposerMenus pure triggers and insertion', () => {
  it('detects cursor-anchored @mention and start-only /slash triggers', () => {
    expect(detectComposerTrigger('Ask @re about the PR', 7)).toEqual({
      kind: 'mention',
      start: 4,
      end: 7,
      query: 're',
    });
    expect(detectComposerTrigger('/go', 3)).toEqual({
      kind: 'slash',
      start: 0,
      end: 3,
      query: 'go',
    });
    expect(detectComposerTrigger('Check path/to/file', 18)).toBeNull();
  });

  it('replaces only @query at selectionStart while preserving leading and trailing text', () => {
    const result = applyMentionInsert('Ask @re about the PR', 4, 7, 'Reviewer');
    expect(result).toEqual({
      nextText: 'Ask @Reviewer  about the PR',
      nextCaret: 14,
    });
    expect(result.nextText.slice(0, result.nextCaret)).toBe('Ask @Reviewer ');
    expect(result.nextText.slice(result.nextCaret)).toBe(' about the PR');
  });
});

describe('ComposerMenus interaction, IME safety, and Escape layering', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('inserts @Mention at cursor selectionStart without overwriting trailing text and ignores IME composition', () => {
    const onSend = vi.fn();
    render(<ComposerHarness mentionTargets={[coder, reviewer]} onSend={onSend} />);
    const textarea = screen.getByLabelText('Composer') as HTMLTextAreaElement;

    fireEvent.change(textarea, {
      target: { value: 'Please ask @re, then ship', selectionStart: 14 },
    });
    textarea.setSelectionRange(14, 14);
    fireEvent.select(textarea);

    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();
    expect(screen.queryByRole('option', { name: /@all/ })).toBeNull();
    expect(screen.getByRole('option', { name: /@Reviewer/ })).toBeVisible();

    // IME composition must ignore ArrowDown, ArrowUp, Enter, Tab, and Escape
    for (const key of ['ArrowDown', 'ArrowUp', 'Enter', 'Tab', 'Escape']) {
      fireEvent.keyDown(textarea, { key, isComposing: true, keyCode: 229 });
    }
    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();
    expect(textarea.value).toBe('Please ask @re, then ship');
    expect(onSend).not.toHaveBeenCalled();

    // Real Enter selects @Reviewer and preserves trailing ", then ship"
    fireEvent.keyDown(textarea, { key: 'Enter' });
    expect(textarea.value).toBe('Please ask @Reviewer , then ship');
    expect(textarea.selectionStart).toBe(21);
    expect(textarea.selectionEnd).toBe(21);
    expect(onSend).not.toHaveBeenCalled();
  });

  it('shows @all and room members in rooms and inserts @all at cursor position', () => {
    render(
      <ComposerHarness
        room={roomWithAdmin}
        bots={[chief, coder, reviewer]}
        mentionTargets={[chief, coder, reviewer]}
      />,
    );
    const textarea = screen.getByLabelText('Composer') as HTMLTextAreaElement;

    fireEvent.change(textarea, {
      target: { value: 'Heads up @ please read', selectionStart: 10 },
    });
    textarea.setSelectionRange(10, 10);
    fireEvent.select(textarea);

    const options = screen.getAllByRole('option');
    expect(options[0]).toHaveTextContent('@all');
    expect(options.some((o) => o.textContent?.includes('@Chief'))).toBe(true);
    expect(options.some((o) => o.textContent?.includes('@Coder'))).toBe(true);

    fireEvent.click(options[0]);
    expect(textarea.value).toBe('Heads up @all  please read');
    expect(textarea.selectionStart).toBe(14);
  });

  it('shows /goal in rooms with admin and /side only in private DM', () => {
    const onSlash = vi.fn();

    // 1) Room with active admin: /goal, /routine, /new-part (NO /side)
    const { rerender } = render(
      <ComposerHarness
        room={roomWithAdmin}
        bots={[chief, coder, reviewer]}
        onSlash={onSlash}
      />,
    );
    const textarea = screen.getByLabelText('Composer') as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: '/', selectionStart: 1 } });
    textarea.setSelectionRange(1, 1);
    fireEvent.select(textarea);

    expect(screen.getByRole('option', { name: /\/goal/ })).toBeVisible();
    expect(screen.getByRole('option', { name: /\/routine/ })).toBeVisible();
    expect(screen.getByRole('option', { name: /\/new-part/ })).toBeVisible();
    expect(screen.queryByRole('option', { name: /\/side/ })).toBeNull();

    fireEvent.click(screen.getByRole('option', { name: /\/goal/ }));
    expect(onSlash).toHaveBeenCalledWith('goal');

    // 2) Room without active admin: NO /goal, NO /side
    rerender(
      <ComposerHarness
        room={roomWithoutAdmin}
        bots={[coder, reviewer]}
        onSlash={onSlash}
      />,
    );
    fireEvent.change(textarea, { target: { value: '/', selectionStart: 1 } });
    textarea.setSelectionRange(1, 1);
    fireEvent.select(textarea);

    expect(screen.queryByRole('option', { name: /\/goal/ })).toBeNull();
    expect(screen.queryByRole('option', { name: /\/side/ })).toBeNull();
    expect(screen.getByRole('option', { name: /\/routine/ })).toBeVisible();
    expect(screen.getByRole('option', { name: /\/new-part/ })).toBeVisible();

    // 3) 1:1 Private DM: /side, /routine, /new-part (NO /goal)
    rerender(
      <ComposerHarness
        room={undefined}
        bot={chief}
        bots={[chief, coder]}
        onSlash={onSlash}
      />,
    );
    fireEvent.change(textarea, { target: { value: '/', selectionStart: 1 } });
    textarea.setSelectionRange(1, 1);
    fireEvent.select(textarea);

    expect(screen.queryByRole('option', { name: /\/goal/ })).toBeNull();
    expect(screen.getByRole('option', { name: /\/side/ })).toBeVisible();
    expect(screen.getByRole('option', { name: /\/routine/ })).toBeVisible();
    expect(screen.getByRole('option', { name: /\/new-part/ })).toBeVisible();

    fireEvent.click(screen.getByRole('option', { name: /\/side/ }));
    expect(onSlash).toHaveBeenCalledWith('side');
  });

  it('closes only the composer menu on Escape without leaking to enclosing panels', () => {
    const onParentEscape = vi.fn();
    render(
      <ComposerHarness
        room={roomWithAdmin}
        bots={[chief, coder]}
        mentionTargets={[chief, coder]}
        onParentEscape={onParentEscape}
      />,
    );
    const textarea = screen.getByLabelText('Composer') as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: '@', selectionStart: 1 } });
    textarea.setSelectionRange(1, 1);
    fireEvent.select(textarea);

    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();
    fireEvent.keyDown(textarea, { key: 'Escape' });

    expect(screen.queryByRole('listbox')).toBeNull();
    expect(onParentEscape).not.toHaveBeenCalled();

    // Subsequent Escape (when menu is closed) reaches enclosing panel normally
    fireEvent.keyDown(textarea, { key: 'Escape' });
    expect(onParentEscape).toHaveBeenCalledOnce();
  });

  it('does not intercept Enter when the user has a non-collapsed text selection away from @mention', () => {
    const onSend = vi.fn();
    render(<ComposerHarness mentionTargets={[reviewer]} onSend={onSend} />);
    const textarea = screen.getByLabelText('Composer') as HTMLTextAreaElement;

    fireEvent.change(textarea, { target: { value: 'Short titles. @Reviewer', selectionStart: 23 } });
    textarea.setSelectionRange(0, 12);
    fireEvent.keyDown(textarea, { key: 'Enter' });

    expect(textarea.value).toBe('Short titles. @Reviewer');
    expect(onSend).toHaveBeenCalledWith('Short titles. @Reviewer');
  });

  it('dismisses on outside pointerdown while ignoring clicks inside the textarea, and hides when suppressed', () => {
    const { rerender } = render(
      <div>
        <button type="button">Outside area</button>
        <ComposerHarness
          room={roomWithAdmin}
          bots={[chief, coder]}
          mentionTargets={[chief, coder]}
        />
      </div>,
    );
    const textarea = screen.getByLabelText('Composer') as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: '@', selectionStart: 1 } });
    textarea.setSelectionRange(1, 1);
    fireEvent.select(textarea);

    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();

    // Clicking inside textarea keeps the menu open
    fireEvent.pointerDown(textarea);
    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();

    // Clicking outside dismisses the menu
    fireEvent.pointerDown(screen.getByRole('button', { name: 'Outside area' }));
    expect(screen.queryByRole('listbox')).toBeNull();

    // Typing again reopens, then suppressed=true hides it cleanly
    fireEvent.change(textarea, { target: { value: '@c', selectionStart: 2 } });
    textarea.setSelectionRange(2, 2);
    fireEvent.select(textarea);
    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();

    rerender(
      <div>
        <button type="button">Outside area</button>
        <ComposerHarness
          room={roomWithAdmin}
          bots={[chief, coder]}
          mentionTargets={[chief, coder]}
          suppressed
        />
      </div>,
    );
    expect(screen.queryByRole('listbox')).toBeNull();
  });

  it('lets an open Dialog receive Escape ahead of a mounted ComposerMenus', () => {
    const onDialogClose = vi.fn();
    function DialogAndComposer() {
      const [open, setOpen] = useState(false);
      return (
        <>
          <button type="button" onClick={() => setOpen(true)}>
            Open dialog
          </button>
          <ComposerHarness
            room={roomWithAdmin}
            bots={[chief, coder]}
            mentionTargets={[chief, coder]}
          />
          <Dialog
            open={open}
            title="Nested dialog"
            onClose={() => {
              onDialogClose();
              setOpen(false);
            }}
          >
            <p>Modal content</p>
          </Dialog>
        </>
      );
    }

    render(<DialogAndComposer />);
    const textarea = screen.getByLabelText('Composer') as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: '@', selectionStart: 1 } });
    textarea.setSelectionRange(1, 1);
    fireEvent.select(textarea);
    expect(screen.getByRole('listbox', { name: 'Mention a member' })).toBeVisible();

    // Open Dialog without dismissing ComposerMenus first (simulating shortcut/external modal)
    fireEvent.click(screen.getByRole('button', { name: 'Open dialog' }));
    expect(screen.getByRole('dialog', { name: 'Nested dialog' })).toBeVisible();

    // Pressing Escape closes the foreground Dialog, NOT stolen by ComposerMenus
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onDialogClose).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('inserts @mentions cleanly via insertMentionAtSelection without concatenating words or duplicating @', () => {
    expect(insertMentionAtSelection('Hello', 5, 5, 'Coder')).toEqual({
      nextText: 'Hello @Coder ',
      nextCaret: 13,
    });
    expect(insertMentionAtSelection('Ask @', 5, 5, 'Coder')).toEqual({
      nextText: 'Ask @Coder ',
      nextCaret: 11,
    });
    expect(insertMentionAtSelection('Ask @co about PR', 7, 7, 'Coder')).toEqual({
      nextText: 'Ask @Coder  about PR',
      nextCaret: 11,
    });
    expect(insertMentionAtSelection('你好，', 3, 3, 'Coder')).toEqual({
      nextText: '你好，@Coder ',
      nextCaret: 10,
    });
    expect(insertMentionAtSelection('Hello world', 6, 11, 'Coder')).toEqual({
      nextText: 'Hello @Coder ',
      nextCaret: 13,
    });
  });
});

function emptyRecoveryStore() {
  return () => ({
    load: async () => ({ draft: '', operations: [] }),
    remember: async () => true,
    forget: async () => true,
    saveDraft: async () => {},
    onForget: () => () => {},
  });
}

describe('BotWorkspace /goal slash command wiring', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('drafts a goal on /goal <args>, opens DetailsDrawer on bare /goal, and shows hint when not in a room with active admin', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    const goalCalls: Array<Record<string, unknown>> = [];
    const sentMessages: Array<Record<string, unknown>> = [];
    let currentRoom = { ...roomWithAdmin };
    const snap = (): BotSnapshot => ({
      revision: 1 + goalCalls.length,
      bots: [chief, coder],
      rooms: [currentRoom],
      tasks: [],
      messages: [],
    });

    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      if (path === '/snapshot' || path.startsWith('/events')) return snap();
      if (path === '/rooms/goal') {
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
        goalCalls.push(body);
        const created: BotGroupGoal = {
          id: 'goal-1',
          title: String(body.title ?? ''),
          objective: String(body.objective ?? ''),
          acceptance: '',
          constraints: [],
          status: 'drafting',
          stages: [],
          current_stage: 0,
          waiting_user: false,
          created_at: 1700000000000,
          updated_at: 1700000000000,
        };
        currentRoom = { ...currentRoom, goal: created };
        return created;
      }
      if (path === '/messages') {
        sentMessages.push(JSON.parse(String(init?.body)));
        return { task_id: 't1', message_id: 'm1', revision: 2 };
      }
      if (path.startsWith('/history')) return [];
      return [];
    });

    Object.defineProperty(window, 'innerWidth', { writable: true, configurable: true, value: 1200 });
    render(
      <RecoveryProvider value={emptyRecoveryStore()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    // 1) In DM (default selected = Chief): /goal must show localized hint and NOT send literal chat text.
    const dmInput = (await screen.findByRole('textbox')) as HTMLTextAreaElement;
    fireEvent.change(dmInput, { target: { value: '/goal Ship v2', selectionStart: 13 } });
    fireEvent.keyDown(dmInput, { key: 'Enter' });
    expect(await screen.findByText(/only available in groups with an active Admin/i)).toBeVisible();
    expect(sentMessages).toHaveLength(0);
    expect(goalCalls).toHaveLength(0);

    // 2) Switch to Engineering room (active admin Chief) and hide details drawer first.
    fireEvent.click(screen.getByRole('button', { name: 'Engineering' }));
    const roomInput = (await screen.findByRole('textbox')) as HTMLTextAreaElement;
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('complementary')).toBeNull();

    // Bare /goal via direct send() (dismiss slash menu with Escape first, then Enter) opens DetailsDrawer on 'details'.
    fireEvent.change(roomInput, { target: { value: '/goal', selectionStart: 5 } });
    roomInput.setSelectionRange(5, 5);
    fireEvent.select(roomInput);
    fireEvent.keyDown(roomInput, { key: 'Escape' });
    fireEvent.keyDown(roomInput, { key: 'Enter' });
    expect(await screen.findByRole('complementary')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Details', pressed: true })).toBeVisible();
    expect(sentMessages).toHaveLength(0);
    expect(goalCalls).toHaveLength(0);

    // /goal Ship v2 drafts the goal via /rooms/goal and opens DetailsDrawer + Goal pod.
    fireEvent.change(roomInput, { target: { value: '/goal Ship v2', selectionStart: 13 } });
    fireEvent.keyDown(roomInput, { key: 'Enter' });
    await waitFor(() => expect(goalCalls).toHaveLength(1));
    expect(goalCalls[0]).toMatchObject({
      room_id: 'eng',
      action: 'draft',
      title: 'Ship v2',
      objective: 'Ship v2',
    });
    expect(await screen.findAllByText('Ship v2')).not.toHaveLength(0);
    expect(roomInput.value).toBe('');
    expect(sentMessages).toHaveLength(0);
  });

  it('preserves the /goal composer draft when /rooms/goal rejects and clears it only after success', async () => {
    const { sdk } = createTestUiSdk('agistack.bot');
    let goalAttempts = 0;
    let currentRoom = { ...roomWithAdmin };
    const snap = (): BotSnapshot => ({
      revision: 1,
      bots: [chief, coder],
      rooms: [currentRoom],
      tasks: [],
      messages: [],
    });

    vi.spyOn(sdk.routes, 'fetch').mockImplementation(async (path, init) => {
      if (path === '/snapshot' || path.startsWith('/events')) return snap();
      if (path === '/rooms/goal') {
        goalAttempts += 1;
        if (goalAttempts === 1) {
          throw Object.assign(new Error('conflict'), { status: 409 });
        }
        const body = JSON.parse(String(init?.body)) as Record<string, unknown>;
        const created: BotGroupGoal = {
          id: 'goal-2',
          title: String(body.title ?? ''),
          objective: String(body.objective ?? ''),
          acceptance: '',
          constraints: [],
          status: 'drafting',
          stages: [],
          current_stage: 0,
          waiting_user: false,
          created_at: 1700000000000,
          updated_at: 1700000000000,
        };
        currentRoom = { ...currentRoom, goal: created };
        return created;
      }
      if (path.startsWith('/history')) return [];
      return [];
    });

    Object.defineProperty(window, 'innerWidth', { writable: true, configurable: true, value: 1200 });
    render(
      <RecoveryProvider value={emptyRecoveryStore()}>
        <BotWorkspace sdk={sdk} host={{ onCloseView: vi.fn() }} />
      </RecoveryProvider>,
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Engineering' }));
    const roomInput = (await screen.findByRole('textbox')) as HTMLTextAreaElement;
    const draftCmd = '/goal Preserve this objective across failure';
    fireEvent.change(roomInput, { target: { value: draftCmd, selectionStart: draftCmd.length } });
    fireEvent.keyDown(roomInput, { key: 'Enter' });

    await waitFor(() => expect(goalAttempts).toBe(1));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(roomInput.value).toBe(draftCmd);

    // Retry succeeds -> clears the composer draft.
    fireEvent.keyDown(roomInput, { key: 'Enter' });
    await waitFor(() => expect(goalAttempts).toBe(2));
    await waitFor(() => expect(roomInput.value).toBe(''));
  });
});
