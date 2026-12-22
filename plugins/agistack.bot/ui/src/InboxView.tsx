import { useCallback, useEffect, useMemo, useRef, useState, type JSX, type ReactNode } from 'react';
import { BellOff, CheckCircle2, Inbox, PanelLeftOpen, X } from 'lucide-react';

import './InboxView.css';

import type { BotClient } from './client';
import type { ExchangeTarget } from './Exchange';
import { useBotI18n, type BotMessageKey } from './i18n';
import { InboxAllTasks } from './InboxAllTasks';
import { InboxItemCard } from './InboxItemCard';
import { buildSourceChips, buildUnreadRows, deriveFallbackInboxItems } from './inboxModel';
import { groupRequests } from './requests';
import { formatShortTime } from './sidebarModel';
import { taskPrompts } from './TaskFeed';
import { BotAvatar, RoomAvatar } from './ui/Avatar';
import { EmptyState, Segmented, type SegmentedOption } from './ui/Controls';
import { isImeComposing, isTypingTarget, useEscapeLayer } from './ui/motion';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotInboxGroup } from '@agistack/bot-contracts/generated/BotInboxGroup';
import type { BotInboxItem } from '@agistack/bot-contracts/generated/BotInboxItem';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export type InboxTab = 'needs' | 'unread' | 'all';

export interface InboxViewProps {
  sdk: PluginUiSdk;
  data: BotSnapshot;
  client: BotClient;
  onOpenConversation: (conversationKey: string) => void;
  onJumpToTask: (task: BotTask) => void;
  onClose: () => void;
  onOpenSettings: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  onReplyTask?: (task: BotTask) => void;
  onOpenExchange?: (target: ExchangeTarget) => void;
  onInspectDetail?: (taskId: string) => void;
  notificationButton?: ReactNode;
  sidebarCollapsed?: boolean;
  onExpandSidebar?: () => void;
  canClose?: boolean;
}

const SETTLE_COLLAPSE_MS = 580;
const INBOX_ESCAPE_PRIORITY = 5;
const MODAL_SELECTOR = '[aria-modal="true"],dialog[open]:not(.standalone-view),[role="alertdialog"]';
const INTERACTIVE_OVERLAY_SELECTOR =
  '[role="dialog"],[role="alertdialog"],[role="menu"],[role="listbox"],[role="slider"],[aria-modal="true"],dialog[open]:not(.standalone-view)';

const GROUP_ORDER: ReadonlyArray<{ key: BotInboxGroup; titleKey: BotMessageKey }> = [
  { key: 'decide', titleKey: 'bot.inbox.groupDecide' },
  { key: 'fix', titleKey: 'bot.inbox.groupFix' },
  { key: 'suggest', titleKey: 'bot.inbox.groupSuggest' },
];

interface SettledEntry {
  item: BotInboxItem;
  label: string;
  revision: number;
}

function hasBlockingModal(target?: EventTarget | null): boolean {
  if (target instanceof Element && target.closest(INTERACTIVE_OVERLAY_SELECTOR)) return true;
  if (typeof document === 'undefined') return false;
  if (document.querySelector(MODAL_SELECTOR)) return true;
  const active = document.activeElement;
  return (
    active instanceof Element &&
    Boolean(active.closest('[role="dialog"],[role="alertdialog"],[aria-modal="true"],dialog[open]:not(.standalone-view)'))
  );
}

export function InboxView({
  sdk,
  data,
  client,
  onOpenConversation,
  onJumpToTask,
  onClose,
  onOpenSettings,
  onReplyTask,
  onOpenExchange,
  onInspectDetail,
  notificationButton,
  sidebarCollapsed = false,
  onExpandSidebar,
  canClose = true,
}: InboxViewProps): JSX.Element {
  const { bt } = useBotI18n();
  const [tab, setTab] = useState<InboxTab>('needs');
  const [sourceFilter, setSourceFilter] = useState<string>('all');
  const [focusedId, setFocusedId] = useState<string>('');
  const [detailId, setDetailId] = useState<string>('');
  const [settledMap, setSettledMap] = useState<Map<string, SettledEntry>>(() => new Map());
  const [dismissedMap, setDismissedMap] = useState<Map<string, number>>(() => new Map());

  const rootRef = useRef<HTMLElement>(null);
  const timersRef = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());

  useEffect(() => {
    const timers = timersRef.current;
    return () => {
      for (const handle of timers.values()) clearTimeout(handle);
      timers.clear();
    };
  }, []);

  const selectDetail = useCallback(
    (nextId: string) => {
      setDetailId(nextId);
      onInspectDetail?.(nextId);
    },
    [onInspectDetail],
  );

  const handleSettled = useCallback(
    (item: BotInboxItem, label: string) => {
      const existing = timersRef.current.get(item.id);
      if (existing) clearTimeout(existing);
      const rev = data.revision;
      setSettledMap((prev) => {
        const next = new Map(prev);
        next.set(item.id, { item, label, revision: rev });
        return next;
      });
      const handle = setTimeout(() => {
        timersRef.current.delete(item.id);
        setSettledMap((prev) => {
          if (!prev.has(item.id)) return prev;
          const next = new Map(prev);
          next.delete(item.id);
          return next;
        });
        setDismissedMap((prev) => {
          const next = new Map(prev);
          next.set(item.id, rev);
          return next;
        });
      }, SETTLE_COLLAPSE_MS);
      timersRef.current.set(item.id, handle);
    },
    [data.revision],
  );

  const rawItems = useMemo(
    () => (data.inbox ? data.inbox.items : deriveFallbackInboxItems(data)),
    [data],
  );

  const allNeedsItems = useMemo(() => {
    const visible: BotInboxItem[] = [];
    const seen = new Set<string>();
    for (const item of rawItems) {
      const dismissedRev = dismissedMap.get(item.id);
      if (dismissedRev !== undefined && data.revision <= dismissedRev && !settledMap.has(item.id)) {
        continue;
      }
      visible.push(item);
      seen.add(item.id);
    }
    for (const [id, entry] of settledMap) {
      if (!seen.has(id)) {
        visible.push(entry.item);
        seen.add(id);
      }
    }
    return visible;
  }, [rawItems, dismissedMap, settledMap, data.revision]);

  const sources = useMemo(
    () => buildSourceChips(allNeedsItems, data.bots, data.rooms),
    [allNeedsItems, data.bots, data.rooms],
  );

  const effectiveSourceFilter =
    sources.length > 1 && sourceFilter !== 'all' && sources.some((s) => s.key === sourceFilter)
      ? sourceFilter
      : 'all';

  const filteredNeedsItems = useMemo(
    () =>
      effectiveSourceFilter === 'all'
        ? allNeedsItems
        : allNeedsItems.filter((item) => item.conversation_id === effectiveSourceFilter),
    [allNeedsItems, effectiveSourceFilter],
  );

  const groupedNeeds = useMemo(
    () =>
      GROUP_ORDER.map((group) => ({
        ...group,
        items: filteredNeedsItems.filter((item) => item.group === group.key),
      })).filter((group) => group.items.length > 0),
    [filteredNeedsItems],
  );

  const prompts = useMemo(() => taskPrompts(data.messages, ''), [data.messages]);
  const unreadRows = useMemo(() => buildUnreadRows(data), [data]);
  const unreadTotal = useMemo(() => unreadRows.reduce((sum, row) => sum + row.unread, 0), [unreadRows]);
  const activeTasksCount = useMemo(
    () => groupRequests(data.tasks).filter((g) => g.active).length,
    [data.tasks],
  );
  const needsPendingCount = useMemo(
    () => allNeedsItems.filter((item) => !settledMap.has(item.id)).length,
    [allNeedsItems, settledMap],
  );

  useEscapeLayer(
    () => {
      if (tab === 'all' && detailId) selectDetail('');
      else if (canClose) onClose();
    },
    true,
    INBOX_ESCAPE_PRIORITY,
    () => {
      if (!(tab === 'all' && detailId) && !canClose) return false;
      if (hasBlockingModal(null)) return false;
      if (typeof document !== 'undefined' && isTypingTarget(document.activeElement)) return false;
      return true;
    },
  );

  useEffect(() => {
    if (typeof document === 'undefined') return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || isImeComposing(event)) return;
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
      if (isTypingTarget(event.target) || hasBlockingModal(event.target)) return;
      const container = rootRef.current;
      if (!container) return;
      const cards = Array.from(container.querySelectorAll<HTMLElement>('[data-inbox-focusable="true"]'));
      if (cards.length === 0) return;

      event.preventDefault();
      const active = document.activeElement;
      const currentIdx = cards.findIndex(
        (card) => card === active || (active instanceof Node && card.contains(active)),
      );
      const nextIdx =
        currentIdx === -1
          ? event.key === 'ArrowDown'
            ? 0
            : cards.length - 1
          : (currentIdx + (event.key === 'ArrowDown' ? 1 : -1) + cards.length) % cards.length;
      const nextCard = cards[nextIdx];
      if (!nextCard) return;
      const nextId = nextCard.getAttribute('data-inbox-id') ?? '';
      if (nextId) setFocusedId(nextId);
      nextCard.focus({ preventScroll: false });
      if (typeof nextCard.scrollIntoView === 'function') {
        nextCard.scrollIntoView({ block: 'nearest' });
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, []);

  const tabOptions: ReadonlyArray<SegmentedOption<InboxTab>> = [
    {
      value: 'needs',
      label: (
        <span className="bt-inbox-tab-label">
          <span>{bt('bot.inbox.tabNeedsYou')}</span>
          {needsPendingCount > 0 ? (
            <span className="bt-inbox-tab-count" data-tone="warn">
              {needsPendingCount}
            </span>
          ) : null}
        </span>
      ),
    },
    {
      value: 'unread',
      label: (
        <span className="bt-inbox-tab-label">
          <span>{bt('bot.inbox.tabUnread')}</span>
          {unreadTotal > 0 ? <span className="bt-inbox-tab-count">{unreadTotal}</span> : null}
        </span>
      ),
    },
    {
      value: 'all',
      label: (
        <span className="bt-inbox-tab-label">
          <span>{bt('bot.inbox.tabAllTasks')}</span>
          {activeTasksCount > 0 ? <span className="bt-inbox-tab-count">{activeTasksCount}</span> : null}
        </span>
      ),
    },
  ];

  const handleReplyTask = useCallback(
    (targetTask: BotTask) => {
      if (onReplyTask) onReplyTask(targetTask);
      else onOpenConversation(targetTask.conversation_id);
    },
    [onReplyTask, onOpenConversation],
  );

  return (
    <section ref={rootRef} className="bt-inbox" aria-label={bt('bot.workspace.taskCenter')}>
      <header className="bt-inbox-head">
        <div className="bt-inbox-head-lead">
          {sidebarCollapsed && onExpandSidebar ? (
            <button
              type="button"
              className="btn ghost icon-only"
              aria-label={bt('bot.sidebar.expandSidebar')}
              title={bt('bot.sidebar.expandSidebar')}
              onClick={onExpandSidebar}
            >
              <PanelLeftOpen size={17} />
            </button>
          ) : null}
          <h1>{bt('bot.inbox.title')}</h1>
        </div>

        <Segmented<InboxTab>
          label={bt('bot.inbox.tabsLabel')}
          value={tab}
          options={tabOptions}
          onChange={(next) => {
            setTab(next);
            if (next !== 'all' && detailId) selectDetail('');
          }}
        />

        <div className="bt-inbox-head-actions">
          {notificationButton}
          {canClose ? (
            <button
              type="button"
              className="btn ghost icon-only"
              aria-label={bt('bot.inbox.close')}
              title={bt('bot.inbox.close')}
              onClick={onClose}
            >
              <X size={16} />
            </button>
          ) : null}
        </div>
      </header>

      {tab === 'needs' && sources.length > 1 ? (
        <div className="bt-inbox-filters" role="group" aria-label={bt('bot.inbox.filterBySource')}>
          <button
            type="button"
            className="bt-inbox-chip"
            aria-pressed={effectiveSourceFilter === 'all'}
            onClick={() => setSourceFilter('all')}
          >
            <span>{bt('bot.inbox.filterAll')}</span>
            <span className="bt-inbox-chip-count">{allNeedsItems.length}</span>
          </button>
          {sources.map((source) => (
            <button
              key={source.key}
              type="button"
              className="bt-inbox-chip"
              aria-pressed={effectiveSourceFilter === source.key}
              onClick={() => setSourceFilter(source.key)}
            >
              {source.room ? (
                <RoomAvatar members={source.members} room={source.room} size={16} max={2} />
              ) : (
                <BotAvatar bot={source.bot} size={16} showBadge={false} />
              )}
              <span>{source.name}</span>
              <span className="bt-inbox-chip-count">{source.count}</span>
            </button>
          ))}
        </div>
      ) : null}

      <div className="bt-inbox-scroll">
        <div className="bt-inbox-body">
          {tab === 'needs' ? (
            groupedNeeds.length > 0 ? (
              groupedNeeds.map((group) => (
                <section key={group.key} className="bt-inbox-group" aria-label={bt(group.titleKey)}>
                  <header className="bt-inbox-group-head">
                    <h2>{bt(group.titleKey)}</h2>
                    <span className="bt-inbox-group-count">{group.items.length}</span>
                  </header>
                  {group.items.map((item) => (
                    <InboxItemCard
                      key={item.id}
                      item={item}
                      data={data}
                      client={client}
                      prompt={item.task_id ? prompts.get(item.task_id) : undefined}
                      focused={focusedId === item.id}
                      settledLabel={settledMap.get(item.id)?.label}
                      onFocusCard={setFocusedId}
                      onSettled={handleSettled}
                      onOpenConversation={onOpenConversation}
                      onJumpToTask={onJumpToTask}
                      onOpenSettings={onOpenSettings}
                      onReplyTask={onReplyTask}
                    />
                  ))}
                </section>
              ))
            ) : (
              <EmptyState
                icon={<CheckCircle2 size={24} />}
                title={
                  effectiveSourceFilter !== 'all'
                    ? bt('bot.inbox.filteredEmptyTitle')
                    : bt('bot.inbox.needsEmptyTitle')
                }
                description={bt('bot.inbox.needsEmptyDesc')}
              />
            )
          ) : tab === 'unread' ? (
            unreadRows.length > 0 ? (
              <div className="bt-inbox-unread-list">
                {unreadRows.map((row) => {
                  const elapsed = formatShortTime(row.latestAt, bt('bot.common.now'));
                  return (
                    <button
                      key={row.key}
                      type="button"
                      className="bt-inbox-unread-row"
                      data-inbox-focusable="true"
                      data-inbox-id={`unread:${row.key}`}
                      onClick={() => onOpenConversation(row.key)}
                    >
                      {row.room ? (
                        <RoomAvatar members={row.members} room={row.room} size={36} max={3} />
                      ) : (
                        <BotAvatar bot={row.bot} size={36} showBadge={false} />
                      )}
                      <span className="bt-inbox-unread-main">
                        <span className="bt-inbox-unread-top">
                          <span className="bt-inbox-unread-name">{row.name}</span>
                          {row.muted ? <BellOff size={12} aria-hidden="true" /> : null}
                        </span>
                        {row.preview ? (
                          <span className="bt-inbox-unread-preview">{row.preview}</span>
                        ) : null}
                      </span>
                      <span className="bt-inbox-unread-side">
                        {elapsed ? <time className="bt-inbox-time">{elapsed}</time> : null}
                        <span className="bt-inbox-unread-badge">
                          {row.unread > 99 ? '99+' : row.unread}
                        </span>
                      </span>
                    </button>
                  );
                })}
              </div>
            ) : (
              <EmptyState
                icon={<Inbox size={24} />}
                title={bt('bot.inbox.unreadEmptyTitle')}
                description={bt('bot.inbox.unreadEmptyDesc')}
              />
            )
          ) : (
            <InboxAllTasks
              sdk={sdk}
              data={data}
              client={client}
              detailId={detailId}
              onSelectDetail={selectDetail}
              onJumpToTask={onJumpToTask}
              onOpenSettings={onOpenSettings}
              onReplyTask={handleReplyTask}
              onOpenExchange={onOpenExchange}
            />
          )}
        </div>
      </div>
    </section>
  );
}
