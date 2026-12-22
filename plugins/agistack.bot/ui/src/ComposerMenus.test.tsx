import '@testing-library/jest-dom/vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { useRef, useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { draftBot } from './client';
import {
  applyMentionInsert,
  ComposerMenus,
  detectComposerTrigger,
  type SlashCommandId,
} from './ComposerMenus';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';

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
});
