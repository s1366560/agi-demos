import { useEffect, useId, useMemo, useRef, useState, type JSX, type KeyboardEvent, type ReactNode } from 'react';
import {
  BarChart3, Bot, CalendarClock, ChevronRight, Cpu,
  LayoutGrid, MessageSquare, Search, Users,
} from 'lucide-react';

import { errorText, type BotClient } from './client';
import { useBotI18n } from './i18n';
import type { TeamConsoleTab } from './TeamConsole';
import { BotAvatar, RoomAvatar } from './ui/Avatar';
import { Dialog, EmptyState, SearchInput } from './ui/Controls';
import { isImeComposing } from './ui/motion';
import './TeamConsole.css';

import type { BotSearchResult } from '@agistack/bot-contracts/generated/BotSearchResult';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

const SEARCH_DEBOUNCE_MS = 220;

export interface CommandPaletteProps {
  open: boolean;
  data: BotSnapshot;
  client: Pick<BotClient, 'searchMessages' | 'getLocale'>;
  onSelectConversation: (conversationKey: string) => void;
  onOpenConsole: (tab?: TeamConsoleTab) => void;
  onJumpMessage: (conversationId: string, seq: number, messageId?: string) => void;
  onClose: () => void;
}

type PaletteGroup = 'bots' | 'groups' | 'console' | 'models' | 'messages';

interface PaletteItem {
  id: string;
  group: PaletteGroup;
  title: string;
  subtitle?: string;
  icon: ReactNode;
  run: () => void;
}

function isAbortError(err: unknown): boolean {
  return err instanceof DOMException && err.name === 'AbortError';
}

function conversationTitle(conversationId: string, data: BotSnapshot): string {
  if (conversationId.startsWith('bot:')) {
    const id = conversationId.slice(4);
    return data.bots.find((b) => b.id === id)?.name || id;
  }
  if (conversationId.startsWith('room:')) {
    const id = conversationId.slice(5);
    return data.rooms.find((r) => r.id === id)?.name || id;
  }
  return conversationId;
}

export function CommandPalette({
  open,
  data,
  client,
  onSelectConversation,
  onOpenConsole,
  onJumpMessage,
  onClose,
}: CommandPaletteProps): JSX.Element | null {
  const { bt, locale } = useBotI18n();
  const [query, setQuery] = useState('');
  const [activeIndex, setActiveIndex] = useState(0);
  const [hits, setHits] = useState<BotSearchResult[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState('');

  const inputRef = useRef<HTMLInputElement>(null);
  const clientRef = useRef(client);
  clientRef.current = client;
  const searchGenRef = useRef(0);
  const listboxId = useId();
  const restoreFocusRef = useRef(true);
  const wasOpenRef = useRef(false);
  if (open && !wasOpenRef.current) {
    restoreFocusRef.current = true;
  }
  wasOpenRef.current = open;

  useEffect(() => {
    if (!open) {
      setQuery('');
      setHits([]);
      setSearching(false);
      setSearchError('');
      setActiveIndex(0);
    }
  }, [open]);

  // Debounced (220ms) & AbortController-guarded GET /search ONLY when open with non-empty query
  useEffect(() => {
    const trimmed = query.trim();
    if (!open || !trimmed) {
      setHits([]);
      setSearching(false);
      setSearchError('');
      return;
    }

    const gen = ++searchGenRef.current;
    const controller = new AbortController();
    setSearching(true);
    setSearchError('');

    const timer = setTimeout(() => {
      void clientRef.current
        .searchMessages(trimmed, { limit: 12, signal: controller.signal })
        .then((results) => {
          if (controller.signal.aborted || gen !== searchGenRef.current) return;
          setHits(results);
          setSearching(false);
        })
        .catch((err) => {
          if (controller.signal.aborted || gen !== searchGenRef.current || isAbortError(err)) return;
          setSearchError(errorText(err, clientRef.current.getLocale()));
          setSearching(false);
        });
    }, SEARCH_DEBOUNCE_MS);

    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [open, query]);

  const items = useMemo<PaletteItem[]>(() => {
    const needle = query.trim().toLocaleLowerCase();
    const matchesText = (...fields: Array<string | undefined>) =>
      !needle || fields.filter(Boolean).join(' ').toLocaleLowerCase().includes(needle);

    const list: PaletteItem[] = [];

    // 1. Bots
    for (const bot of data.bots) {
      if (bot.archived) continue;
      if (!matchesText(bot.name, bot.role, bot.description, bot.provider, bot.model)) continue;
      list.push({
        id: `bot:${bot.id}`,
        group: 'bots',
        title: bot.name,
        subtitle: bot.role || bot.description || [bot.provider, bot.model].filter(Boolean).join('/'),
        icon: <BotAvatar bot={bot} size={24} showBadge={false} />,
        run: () => {
          onSelectConversation('bot:' + bot.id);
          onClose();
        },
      });
    }

    // 2. Groups
    for (const room of data.rooms) {
      if (room.archived) continue;
      const roomMembers = data.bots.filter((b) => room.members.includes(b.id));
      const memberNames = roomMembers.map((m) => m.name).join(' ');
      if (!matchesText(room.name, room.notice, memberNames)) continue;
      list.push({
        id: `room:${room.id}`,
        group: 'groups',
        title: room.name,
        subtitle: bt('bot.console.groupMembersCount', { count: room.members.length }),
        icon: <RoomAvatar members={roomMembers} room={room} size={24} max={2} />,
        run: () => {
          onSelectConversation('room:' + room.id);
          onClose();
        },
      });
    }

    // 3. Console sections
    const sections: Array<{ tab: TeamConsoleTab; label: string; keywords: string; icon: ReactNode }> = [
      { tab: 'overview', label: bt('bot.console.tabOverview'), keywords: 'overview settings console team', icon: <LayoutGrid size={16} /> },
      { tab: 'bots', label: bt('bot.console.tabBots'), keywords: 'bots privacy archive protected', icon: <Bot size={16} /> },
      { tab: 'groups', label: bt('bot.console.tabGroups'), keywords: 'groups rooms', icon: <Users size={16} /> },
      { tab: 'routines', label: bt('bot.console.tabRoutines'), keywords: 'routines schedules cron report', icon: <CalendarClock size={16} /> },
      { tab: 'models', label: bt('bot.console.tabModels'), keywords: 'models batch switch provider reasoning', icon: <Cpu size={16} /> },
      { tab: 'usage', label: bt('bot.console.tabUsage'), keywords: 'usage tokens analytics chart calls', icon: <BarChart3 size={16} /> },
    ];
    for (const sec of sections) {
      if (!matchesText(sec.label, sec.keywords)) continue;
      list.push({
        id: `console:${sec.tab}`,
        group: 'console',
        title: sec.label,
        subtitle: bt('bot.palette.consoleItemDesc', { section: sec.label }),
        icon: sec.icon,
        run: () => {
          onOpenConsole(sec.tab);
          onClose();
        },
      });
    }

    // 4. Models (configured across Bots -> jump to Batch Models tab)
    const modelCounts = new Map<string, number>();
    for (const bot of data.bots) {
      if (bot.archived) continue;
      const key = [bot.provider.trim(), bot.model.trim()].filter(Boolean).join('/');
      if (!key) continue;
      modelCounts.set(key, (modelCounts.get(key) ?? 0) + 1);
    }
    for (const [modelKey, count] of modelCounts.entries()) {
      if (!matchesText(modelKey, 'model batch switch')) continue;
      list.push({
        id: `model:${modelKey}`,
        group: 'models',
        title: modelKey,
        subtitle: `${bt('bot.palette.modelBotsCount', { count })} · ${bt('bot.palette.switchInBatch')}`,
        icon: <Cpu size={16} />,
        run: () => {
          onOpenConsole('models');
          onClose();
        },
      });
    }

    // 5. Chat messages (from live GET /search)
    for (const hit of hits) {
      const convName = conversationTitle(hit.conversation_id, data);
      const timeText = hit.created_at ? new Date(hit.created_at).toLocaleString(locale) : '';
      list.push({
        id: `msg:${hit.message_id}`,
        group: 'messages',
        title: hit.snippet || convName,
        subtitle: [convName, timeText].filter(Boolean).join(' · '),
        icon: <MessageSquare size={16} />,
        run: () => {
          onJumpMessage(hit.conversation_id, hit.seq, hit.message_id);
          onClose();
        },
      });
    }

    return list;
  }, [query, data, hits, bt, locale, onSelectConversation, onOpenConsole, onJumpMessage, onClose]);

  useEffect(() => {
    setActiveIndex(0);
  }, [query, hits.length]);

  const clampedIndex = items.length > 0 ? Math.min(activeIndex, items.length - 1) : -1;
  const activeItem = clampedIndex >= 0 ? items[clampedIndex] : undefined;

  function activateItem(item: PaletteItem) {
    restoreFocusRef.current = false;
    item.run();
  }

  function handleKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (isImeComposing(event)) return;
    if (event.key === 'ArrowDown') {
      if (items.length === 0) return;
      event.preventDefault();
      setActiveIndex((prev) => (prev + 1) % items.length);
    } else if (event.key === 'ArrowUp') {
      if (items.length === 0) return;
      event.preventDefault();
      setActiveIndex((prev) => (prev - 1 + items.length) % items.length);
    } else if (event.key === 'Enter') {
      if (!activeItem) return;
      event.preventDefault();
      activateItem(activeItem);
    }
  }

  const groupLabels: Record<PaletteGroup, string> = {
    bots: bt('bot.palette.groupBots'),
    groups: bt('bot.palette.groupGroups'),
    console: bt('bot.palette.groupConsole'),
    models: bt('bot.palette.groupModels'),
    messages: bt('bot.palette.groupMessages'),
  };

  let lastGroup: PaletteGroup | null = null;

  return (
    <Dialog
      open={open}
      onClose={onClose}
      label={bt('bot.workspace.search')}
      size="md"
      restoreFocus={restoreFocusRef}
      initialFocusRef={inputRef}
      className="bt-palette-dialog"
    >
      <div className="bt-palette-head">
        <SearchInput
          inputRef={inputRef}
          value={query}
          onChange={setQuery}
          placeholder={bt('bot.palette.placeholder')}
          label={bt('bot.workspace.search')}
          onKeyDown={handleKeyDown}
        />
      </div>

      {searchError && <div className="bot-banner" role="alert">{searchError}</div>}

      <div
        id={listboxId}
        role="listbox"
        aria-label={bt('bot.workspace.search')}
        className="bt-palette-list"
      >
        {items.length === 0 && !searching ? (
          <EmptyState
            icon={<Search size={22} />}
            title={bt('bot.palette.emptyTitle')}
            description={bt('bot.palette.emptyDesc')}
          />
        ) : (
          items.map((item, idx) => {
            const showHeader = item.group !== lastGroup;
            lastGroup = item.group;
            const selected = idx === clampedIndex;
            return (
              <div key={item.id}>
                {showHeader && (
                  <div className="bt-palette-group" role="presentation">
                    {groupLabels[item.group]}
                  </div>
                )}
                <button
                  type="button"
                  id={`${listboxId}-opt-${idx}`}
                  role="option"
                  aria-selected={selected}
                  className="bt-palette-item"
                  onMouseEnter={() => setActiveIndex(idx)}
                  onClick={() => activateItem(item)}
                >
                  {item.icon}
                  <span className="bt-palette-item-body">
                    <span className="bt-palette-item-title">{item.title}</span>
                    {item.subtitle && <span className="bt-palette-item-sub">{item.subtitle}</span>}
                  </span>
                  <ChevronRight size={14} aria-hidden="true" />
                </button>
              </div>
            );
          })
        )}
        {searching && (
          <p role="status" className="bt-console-sub">
            {bt('bot.palette.searchingMessages')}
          </p>
        )}
      </div>

      <div className="bt-palette-foot">
        <div className="bt-palette-hints">
          <span>{bt('bot.palette.hintNav')}</span>
          <span>{bt('bot.palette.hintSelect')}</span>
          <span>{bt('bot.palette.hintClose')}</span>
        </div>
      </div>
    </Dialog>
  );
}
