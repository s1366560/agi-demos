import { useEffect, useRef, type DragEvent, type JSX, type MouseEvent } from 'react';
import { BellOff, Pin, Settings2 } from 'lucide-react';

import { useBotI18n } from './i18n';
import { BotAvatar, RoomAvatar } from './ui/Avatar';
import { ESCAPE_PRIORITY, getFocusableElements, hasBlockingModal, isImeComposing, useEscapeLayer, useOutsidePointerDown } from './ui/motion';
import { formatShortTime, type SidebarContextAction, type SidebarItem } from './sidebarModel';

import type { BotSection } from '@agistack/bot-contracts/generated/BotSection';

export const DRAG_ROW_MIME = 'application/x-agistack-bot-row';
export const DRAG_SECTION_MIME = 'application/x-agistack-bot-section';

export function formatUnread(count: number): string {
  return count > 99 ? '99+' : String(count);
}

export interface FeaturedMainTileProps {
  item: SidebarItem;
  selected: boolean;
  onSelect: (key: string) => void;
  onContextMenu: (event: MouseEvent, item: SidebarItem) => void;
}

export function FeaturedMainTile({
  item,
  selected,
  onSelect,
  onContextMenu,
}: FeaturedMainTileProps): JSX.Element {
  const { bt } = useBotI18n();
  const roleLabel = item.bot?.role?.trim() || bt('bot.sidebar.mainBot');

  return (
    <div className="bt-sb-featured-wrap" data-featured-main="true">
      <button
        type="button"
        className="bt-sb-featured"
        aria-label={item.name}
        aria-current={selected ? 'true' : undefined}
        onClick={() => onSelect(item.key)}
        onContextMenu={(e) => onContextMenu(e, item)}
      >
        <BotAvatar bot={item.bot} size={60} state={item.status} main />
        <span className="bt-sb-featured-name">{item.name}</span>
        <span className="bt-sb-role-chip">{roleLabel}</span>
        {item.subtitleTone === 'live' ? (
          <span className="bt-sb-row-live bt-sb-featured-live" data-shimmer="true">
            {item.subtitle}
          </span>
        ) : null}
        {item.unread > 0 ? (
          <span className="bt-sb-unread bt-sb-featured-unread" aria-label={bt('bot.sidebar.unreadCount', { count: item.unread })}>
            {formatUnread(item.unread)}
          </span>
        ) : null}
      </button>
    </div>
  );
}

export interface TeamSidebarRowProps {
  item: SidebarItem;
  selected: boolean;
  rail: boolean;
  onSelect: (key: string) => void;
  onContextMenu: (event: MouseEvent, item: SidebarItem) => void;
  onDragStartRow: (event: DragEvent, item: SidebarItem) => void;
  onDropOnRow: (event: DragEvent, target: SidebarItem) => void;
}

export function TeamSidebarRow({
  item,
  selected,
  rail,
  onSelect,
  onContextMenu,
  onDragStartRow,
  onDropOnRow,
}: TeamSidebarRowProps): JSX.Element {
  const { bt } = useBotI18n();
  const shortTime = formatShortTime(item.latestAt, bt('bot.common.now'));

  if (rail) {
    return (
      <div
        className="bt-sb-rail-item"
        draggable
        onDragStart={(e) => onDragStartRow(e, item)}
        onDragOver={(e) => { e.preventDefault(); }}
        onDrop={(e) => onDropOnRow(e, item)}
      >
        <button
          type="button"
          className="bt-sb-rail-btn"
          title={item.name}
          aria-label={item.name}
          aria-current={selected ? 'true' : undefined}
          onClick={() => onSelect(item.key)}
          onContextMenu={(e) => onContextMenu(e, item)}
        >
          {item.kind === 'room' ? (
            <RoomAvatar members={item.members} room={item.room} size={36} max={3} />
          ) : (
            <BotAvatar bot={item.bot} size={36} state={item.status} main={item.isMain} />
          )}
          <span className="bt-sb-rail-label">{item.name}</span>
          {item.unread > 0 ? (
            <span className="bt-sb-unread bt-sb-rail-unread">{formatUnread(item.unread)}</span>
          ) : null}
        </button>
      </div>
    );
  }

  return (
    <div
      className="bt-sb-row-wrap"
      draggable
      data-row-key={item.key}
      onDragStart={(e) => onDragStartRow(e, item)}
      onDragOver={(e) => { e.preventDefault(); }}
      onDrop={(e) => onDropOnRow(e, item)}
    >
      <button
        type="button"
        className="bt-sb-row"
        aria-label={item.name}
        title={item.name}
        aria-current={selected ? 'true' : undefined}
        onClick={() => onSelect(item.key)}
        onContextMenu={(e) => onContextMenu(e, item)}
      >
        {item.kind === 'room' ? (
          <RoomAvatar members={item.members} room={item.room} size={36} max={3} />
        ) : (
          <BotAvatar bot={item.bot} size={36} state={item.status} main={item.isMain} />
        )}
        <span className="bt-sb-row-body">
          <span className="bt-sb-row-top">
            <span className="bt-sb-row-name">{item.name}</span>
            {item.pinned ? <Pin size={11} className="bt-sb-pin-ico" aria-hidden="true" /> : null}
            {item.muted ? <BellOff size={11} className="bt-sb-mute-ico" aria-hidden="true" /> : null}
            {shortTime ? <time className="bt-sb-row-time">{shortTime}</time> : null}
          </span>
          <span className="bt-sb-row-sub">
            {item.subtitleTone === 'live' ? (
              <span className="bt-sb-row-live" data-shimmer="true">{item.subtitle}</span>
            ) : item.subtitleTone === 'wait' ? (
              <span className="bt-sb-row-wait">{item.subtitle}</span>
            ) : item.subtitleTone === 'fail' ? (
              <span className="bt-sb-row-fail">{item.subtitle}</span>
            ) : (
              <span className="bt-sb-row-preview">{item.subtitle}</span>
            )}
          </span>
        </span>
        {item.unread > 0 ? (
          <span className="bt-sb-unread" aria-label={bt('bot.sidebar.unreadCount', { count: item.unread })}>
            {formatUnread(item.unread)}
          </span>
        ) : null}
      </button>
    </div>
  );
}

export interface RowContextMenuState {
  item: SidebarItem;
  x: number;
  y: number;
}

export interface RowContextMenuProps {
  menu: RowContextMenuState | null;
  sections: BotSection[];
  onClose: () => void;
  onAction: (action: SidebarContextAction) => void;
  onRequestRename: (item: SidebarItem) => void;
}

export function RowContextMenu({
  menu,
  sections,
  onClose,
  onAction,
  onRequestRename,
}: RowContextMenuProps): JSX.Element | null {
  const { bt } = useBotI18n();
  const ref = useRef<HTMLDivElement>(null);

  useEscapeLayer(onClose, Boolean(menu), ESCAPE_PRIORITY.MENU, () => !hasBlockingModal(ref.current));
  useOutsidePointerDown(ref, Boolean(menu), onClose);

  useEffect(() => {
    if (!menu) return;
    const first = ref.current?.querySelector<HTMLButtonElement>('button[role="menuitem"]');
    first?.focus({ preventScroll: true });
  }, [menu]);

  if (!menu) return null;
  const { item, x, y } = menu;
  const moveTargets = sections.filter((s) => s.id !== item.sectionId);

  return (
    <div
      ref={ref}
      role="menu"
      aria-label={item.name}
      className="bt-menu bt-sb-ctx-menu"
      style={{ left: x, top: y }}
      onKeyDown={(event) => {
        if (isImeComposing(event) || (event.key !== 'ArrowDown' && event.key !== 'ArrowUp')) return;
        const items = getFocusableElements(ref.current);
        if (items.length === 0) return;
        event.preventDefault();
        const idx = items.indexOf(document.activeElement as HTMLElement);
        const nextIdx = idx === -1
          ? (event.key === 'ArrowDown' ? 0 : items.length - 1)
          : (idx + (event.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
        items[nextIdx]?.focus();
      }}
    >
      <button
        type="button"
        role="menuitem"
        className="bt-menu-item"
        onClick={() => {
          onClose();
          onAction({ kind: item.pinned ? 'unpin' : 'pin', key: item.key });
        }}
      >
        <span>{item.pinned ? bt('bot.sidebar.unpin') : bt('bot.sidebar.pin')}</span>
        <Pin size={13} aria-hidden="true" />
      </button>

      {moveTargets.length > 0 || item.sectionId ? <div className="bt-menu-sep" role="separator" /> : null}

      {moveTargets.map((sec) => (
        <button
          key={sec.id}
          type="button"
          role="menuitem"
          className="bt-menu-item"
          onClick={() => {
            onClose();
            onAction({ kind: 'move_section', key: item.key, sectionId: sec.id });
          }}
        >
          <span>{bt('bot.sidebar.moveToSection', { name: sec.name })}</span>
        </button>
      ))}

      {item.sectionId ? (
        <button
          type="button"
          role="menuitem"
          className="bt-menu-item"
          onClick={() => {
            onClose();
            onAction({ kind: 'move_section', key: item.key, sectionId: '' });
          }}
        >
          <span>{bt('bot.sidebar.removeFromSection')}</span>
        </button>
      ) : null}

      <div className="bt-menu-sep" role="separator" />

      <button
        type="button"
        role="menuitem"
        className="bt-menu-item"
        onClick={() => {
          onClose();
          onRequestRename(item);
        }}
      >
        <span>{bt('bot.sidebar.renameItem')}</span>
      </button>

      {item.kind === 'bot' ? (
        <button
          type="button"
          role="menuitem"
          className="bt-menu-item"
          onClick={() => {
            onClose();
            onAction({ kind: item.muted ? 'unmute' : 'mute', key: item.key });
          }}
        >
          <span>{item.muted ? bt('bot.sidebar.unmute') : bt('bot.sidebar.mute')}</span>
          <BellOff size={13} aria-hidden="true" />
        </button>
      ) : null}

      <div className="bt-menu-sep" role="separator" />

      <button
        type="button"
        role="menuitem"
        className="bt-menu-item"
        onClick={() => {
          onClose();
          onAction({ kind: 'settings', key: item.key });
        }}
      >
        <span>{bt('bot.sidebar.settings')}</span>
        <Settings2 size={13} aria-hidden="true" />
      </button>
    </div>
  );
}
