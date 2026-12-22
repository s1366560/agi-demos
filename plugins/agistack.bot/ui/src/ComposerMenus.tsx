import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type JSX,
  type KeyboardEvent,
  type MutableRefObject,
  type RefObject,
} from 'react';
import { CalendarClock, MessageSquareDashed, Split, Target, Users } from 'lucide-react';

import { useBotI18n } from './i18n';
import { BotAvatar } from './ui/Avatar';
import {
  ESCAPE_PRIORITY,
  isImeComposing,
  useEscapeLayer,
  useOutsidePointerDown,
} from './ui/motion';
import './ui/DeepView.css';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';

export type SlashCommandId = 'goal' | 'side' | 'routine' | 'new-part';

export interface ComposerTrigger {
  kind: 'mention' | 'slash';
  start: number;
  end: number;
  query: string;
}

export interface MentionInsertResult {
  nextText: string;
  nextCaret: number;
}

const SLASH_TRIGGER_RE = /^\/([^\s]*)$/;
const MENTION_TRIGGER_RE = /(?:^|[\s，。!?！？、,(（[【])@([^\s@，。!?！？、,:：.)）\]】]*)$/;
const MENTION_PREFIX_DELIM_RE = /[\s，。!?！？、,]$/;

function hasActiveModalDialog(): boolean {
  return (
    typeof document !== 'undefined' &&
    Boolean(document.querySelector('[aria-modal="true"],dialog[open]:not(.standalone-view)'))
  );
}

export function detectComposerTrigger(
  text: string,
  selectionStart: number,
): ComposerTrigger | null {
  const safeEnd = Math.max(0, Math.min(selectionStart, text.length));
  const before = text.slice(0, safeEnd);

  const slash = SLASH_TRIGGER_RE.exec(before);
  if (slash) {
    return { kind: 'slash', start: 0, end: safeEnd, query: slash[1] };
  }

  const mention = MENTION_TRIGGER_RE.exec(before);
  if (mention) {
    const query = mention[1];
    const start = safeEnd - query.length - 1;
    if (start >= 0 && text[start] === '@') {
      return { kind: 'mention', start, end: safeEnd, query };
    }
  }
  return null;
}

export function applyMentionInsert(
  text: string,
  start: number,
  end: number,
  token: string,
): MentionInsertResult {
  const safeStart = Math.max(0, Math.min(start, text.length));
  const safeEnd = Math.max(safeStart, Math.min(end, text.length));
  const inserted = `@${token} `;
  const nextText = text.slice(0, safeStart) + inserted + text.slice(safeEnd);
  return { nextText, nextCaret: safeStart + inserted.length };
}

export function insertMentionAtSelection(
  text: string,
  selectionStart: number,
  selectionEnd: number,
  token: string,
): MentionInsertResult {
  const safeStart = Math.max(0, Math.min(selectionStart, text.length));
  const safeEnd = Math.max(safeStart, Math.min(selectionEnd, text.length));
  if (safeStart === safeEnd) {
    const trigger = detectComposerTrigger(text, safeStart);
    if (trigger?.kind === 'mention') {
      return applyMentionInsert(text, trigger.start, trigger.end, token);
    }
  }
  const before = text.slice(0, safeStart);
  const after = text.slice(safeEnd);
  const needsSpace = safeStart > 0 && !MENTION_PREFIX_DELIM_RE.test(before);
  const inserted = `${needsSpace ? ' ' : ''}@${token} `;
  return {
    nextText: before + inserted + after,
    nextCaret: safeStart + inserted.length,
  };
}

type MentionEntry =
  | { kind: 'all'; key: string; token: 'all'; label: '@all'; desc: string }
  | { kind: 'bot'; key: string; token: string; label: string; bot: BotDefinition; isAdmin: boolean };

interface SlashEntry {
  kind: 'slash';
  key: SlashCommandId;
  id: SlashCommandId;
  label: string;
  desc: string;
}

type MenuEntry = MentionEntry | SlashEntry;

export interface ComposerMenusProps {
  text: string;
  caret: number;
  inputRef: RefObject<HTMLTextAreaElement | null>;
  room?: BotRoom;
  bot?: BotDefinition;
  bots: BotDefinition[];
  mentionTargets: BotDefinition[];
  suppressed?: boolean;
  onChangeText: (nextText: string, nextCaret: number) => void;
  onSlashCommand: (command: SlashCommandId) => void;
  keyHandlerRef: MutableRefObject<(event: KeyboardEvent<HTMLTextAreaElement>) => boolean>;
}

function slashIcon(id: SlashCommandId): JSX.Element {
  if (id === 'goal') return <Target size={13} aria-hidden="true" />;
  if (id === 'side') return <MessageSquareDashed size={13} aria-hidden="true" />;
  if (id === 'routine') return <CalendarClock size={13} aria-hidden="true" />;
  return <Split size={13} aria-hidden="true" />;
}

export function ComposerMenus({
  text,
  caret,
  inputRef,
  room,
  bot,
  bots,
  mentionTargets,
  suppressed = false,
  onChangeText,
  onSlashCommand,
  keyHandlerRef,
}: ComposerMenusProps): JSX.Element | null {
  const { bt } = useBotI18n();
  const [activeIndex, setActiveIndex] = useState(0);
  const [dismissedKey, setDismissedKey] = useState<string | null>(null);
  const pendingCaret = useRef<number | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  const trigger = useMemo(() => (suppressed ? null : detectComposerTrigger(text, caret)), [text, caret, suppressed]);
  const triggerKey = trigger ? `${trigger.kind}:${trigger.start}:${trigger.query}` : null;

  useEffect(() => {
    if (dismissedKey && dismissedKey !== triggerKey) {
      setDismissedKey(null);
    }
  }, [dismissedKey, triggerKey]);

  useEffect(() => {
    if (pendingCaret.current == null) return;
    const pos = pendingCaret.current;
    pendingCaret.current = null;
    const el = inputRef.current;
    if (el) {
      el.focus({ preventScroll: true });
      el.setSelectionRange(pos, pos);
    }
  }, [text, inputRef]);

  const hasActiveAdmin = useMemo(() => {
    if (!room?.host_id) return false;
    return bots.some((b) => b.id === room.host_id && !b.archived && !b.disabled);
  }, [room, bots]);

  const entries = useMemo<MenuEntry[]>(() => {
    if (!trigger) return [];
    const q = trigger.query.trim().toLocaleLowerCase();

    if (trigger.kind === 'mention') {
      const list: MentionEntry[] = [];
      if (room && (!q || 'all'.startsWith(q) || 'everyone'.startsWith(q))) {
        list.push({
          kind: 'all',
          key: 'mention:all',
          token: 'all',
          label: '@all',
          desc: bt('bot.composer.mentionAllDesc'),
        });
      }
      for (const member of mentionTargets) {
        if (member.archived || member.disabled) continue;
        const haystack = `${member.name} ${member.role}`.toLocaleLowerCase();
        if (q && !haystack.includes(q)) continue;
        list.push({
          kind: 'bot',
          key: `mention:${member.id}`,
          token: member.name,
          label: `@${member.name}`,
          bot: member,
          isAdmin: Boolean(room && room.host_id === member.id),
        });
      }
      return list;
    }

    const commands: SlashEntry[] = [];
    if (room && hasActiveAdmin) {
      commands.push({
        kind: 'slash',
        key: 'goal',
        id: 'goal',
        label: '/goal',
        desc: bt('bot.composer.slashGoalDesc'),
      });
    }
    if (!room && bot) {
      commands.push({
        kind: 'slash',
        key: 'side',
        id: 'side',
        label: '/side',
        desc: bt('bot.composer.slashSideDesc'),
      });
    }
    if (room || bot) {
      commands.push(
        {
          kind: 'slash',
          key: 'routine',
          id: 'routine',
          label: '/routine',
          desc: bt('bot.composer.slashRoutineDesc'),
        },
        {
          kind: 'slash',
          key: 'new-part',
          id: 'new-part',
          label: '/new-part',
          desc: bt('bot.composer.slashNewPartDesc'),
        },
      );
    }

    return commands.filter((cmd) => !q || cmd.id.includes(q) || cmd.label.slice(1).includes(q));
  }, [trigger, room, bot, mentionTargets, hasActiveAdmin, bt]);

  const isOpen = Boolean(!suppressed && trigger && triggerKey !== dismissedKey && entries.length > 0);
  const safeIndex = entries.length > 0 ? Math.min(activeIndex, entries.length - 1) : 0;

  useEffect(() => {
    setActiveIndex(0);
  }, [triggerKey]);

  const dismiss = useCallback(() => {
    if (triggerKey) setDismissedKey(triggerKey);
  }, [triggerKey]);

  const selectEntry = useCallback(
    (entry: MenuEntry) => {
      if (!trigger) return;
      if (entry.kind === 'slash') {
        const rest = text.slice(trigger.end).trimStart();
        onChangeText(rest, rest.length);
        setDismissedKey(null);
        onSlashCommand(entry.id);
        return;
      }
      const { nextText, nextCaret } = applyMentionInsert(text, trigger.start, trigger.end, entry.token);
      pendingCaret.current = nextCaret;
      onChangeText(nextText, nextCaret);
      const el = inputRef.current;
      if (el) {
        // Apply immediately for synchronous test assertions as well as after React commits.
        el.value = nextText;
        el.setSelectionRange(nextCaret, nextCaret);
      }
      setDismissedKey(null);
    },
    [trigger, text, onChangeText, onSlashCommand, inputRef],
  );

  useOutsidePointerDown(menuRef, isOpen, (event) => {
    const target = event.target as Node | null;
    if (target && inputRef.current?.contains(target)) return;
    dismiss();
  });

  useEscapeLayer(dismiss, isOpen, ESCAPE_PRIORITY.COMPOSER_MENU, () => !hasActiveModalDialog());

  keyHandlerRef.current = (event: KeyboardEvent<HTMLTextAreaElement>): boolean => {
    if (!isOpen || hasActiveModalDialog()) return false;
    const liveStart = event.currentTarget.selectionStart;
    const liveEnd = event.currentTarget.selectionEnd;
    if (liveStart !== liveEnd || !detectComposerTrigger(text, liveStart)) {
      return false;
    }
    if (isImeComposing(event)) {
      // Ignore navigation/selection/escape keys while IME is actively composing.
      return ['ArrowDown', 'ArrowUp', 'Enter', 'Tab', 'Escape'].includes(event.key);
    }
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      event.stopPropagation();
      setActiveIndex((prev) => (prev + 1) % entries.length);
      return true;
    }
    if (event.key === 'ArrowUp') {
      event.preventDefault();
      event.stopPropagation();
      setActiveIndex((prev) => (prev - 1 + entries.length) % entries.length);
      return true;
    }
    if ((event.key === 'Enter' && !event.shiftKey) || event.key === 'Tab') {
      event.preventDefault();
      event.stopPropagation();
      const target = entries[safeIndex];
      if (target) selectEntry(target);
      return true;
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      dismiss();
      return true;
    }
    return false;
  };

  if (!isOpen || !trigger) return null;

  const menuLabel =
    trigger.kind === 'mention' ? bt('bot.composer.mentionMenu') : bt('bot.composer.slashMenu');

  return (
    <div
      ref={menuRef}
      className="bt-composer-menu"
      role="listbox"
      aria-label={menuLabel}
      onKeyDown={(e) => {
        if (isImeComposing(e) || hasActiveModalDialog()) return;
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          dismiss();
          inputRef.current?.focus({ preventScroll: true });
        }
      }}
    >
      {entries.map((entry, idx) => {
        const selected = idx === safeIndex;
        return (
          <button
            key={entry.key}
            type="button"
            role="option"
            aria-selected={selected}
            className="bt-composer-menu-item"
            onMouseDown={(e) => e.preventDefault()}
            onMouseEnter={() => setActiveIndex(idx)}
            onClick={() => selectEntry(entry)}
          >
            {entry.kind === 'bot' ? (
              <BotAvatar bot={entry.bot} size={22} showBadge={false} />
            ) : entry.kind === 'all' ? (
              <span className="bt-composer-menu-ico">
                <Users size={13} aria-hidden="true" />
              </span>
            ) : (
              <span className="bt-composer-menu-ico">{slashIcon(entry.id)}</span>
            )}
            <span className="bt-composer-menu-body">
              <span className="bt-composer-menu-label">
                {entry.label}
                {entry.kind === 'bot' && entry.isAdmin ? (
                  <>
                    {' '}
                    <span className="bt-admin-tag">{bt('bot.thread.adminTag')}</span>
                  </>
                ) : null}
              </span>
              {entry.kind === 'bot' ? (
                entry.bot.role ? (
                  <span className="bt-composer-menu-desc">{entry.bot.role}</span>
                ) : null
              ) : (
                <span className="bt-composer-menu-desc">{entry.desc}</span>
              )}
            </span>
          </button>
        );
      })}
    </div>
  );
}
