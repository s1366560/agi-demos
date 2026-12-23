import {
  useEffect, useMemo, useRef, useState,
  type DragEvent, type JSX, type MouseEvent, type PointerEvent as ReactPointerEvent,
} from 'react';
import {
  ArrowLeft, ChevronRight, ChevronsLeft, FolderPlus, Inbox, MoreHorizontal,
  PanelLeftClose, PanelLeftOpen, Plus, Search, Settings2, Users, Bot,
} from 'lucide-react';

import { useBotI18n } from './i18n';
import { BotAvatar, type BotInkKey } from './ui/Avatar';
import { PopoverMenu, type PopoverMenuItem } from './ui/Controls';
import { isImeComposing } from './ui/motion';
import {
  SIDEBAR_COLLAPSE_THRESHOLD, SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH,
  SIDEBAR_MIN_WIDTH, SIDEBAR_RAIL_WIDTH, SIDEBAR_SNAP_THRESHOLD,
  buildSidebarModel, clampSidebarWidth,
  type SidebarContextAction, type SidebarItem, type SidebarMode,
} from './sidebarModel';
import {
  DRAG_ROW_MIME, DRAG_SECTION_MIME, FeaturedMainTile, RowContextMenu,
  TeamSidebarRow, formatUnread, type RowContextMenuState,
} from './TeamSidebarRow';
import { TeamSidebarDialogs, type SidebarDialogState } from './TeamSidebarDialogs';
import './TeamSidebar.css';

import type { BotSectionCommand } from '@agistack/bot-contracts/generated/BotSectionCommand';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

export type { SidebarContextAction, SidebarMode } from './sidebarModel';

export interface TeamSidebarProps {
  data: BotSnapshot | null;
  selectedKey: string;
  inboxOpen: boolean;
  width: number;
  mode: SidebarMode;
  onWidthChange: (width: number, mode: SidebarMode) => void;
  onSelect: (key: string) => void;
  onOpenInbox: () => void;
  onOpenSearch: () => void;
  onOpenConsole: () => void;
  onCreateBot: (sectionId?: string) => void;
  onCreateRoom: (sectionId?: string) => void;
  onSectionAction: (command: BotSectionCommand) => void | Promise<unknown>;
  onContextAction: (action: SidebarContextAction) => void | Promise<unknown>;
  onBack?: () => void;
  inert?: boolean;
}

type DragPayload =
  | { kind: 'row'; key: string; sectionId?: string; pinned: boolean }
  | { kind: 'section'; id: string };

export function TeamSidebar({
  data,
  selectedKey,
  inboxOpen,
  width,
  mode,
  onWidthChange,
  onSelect,
  onOpenInbox,
  onOpenSearch,
  onOpenConsole,
  onCreateBot,
  onCreateRoom,
  onSectionAction,
  onContextAction,
  onBack,
  inert = false,
}: TeamSidebarProps): JSX.Element | null {
  const { bt } = useBotI18n();
  const model = useMemo(() => buildSidebarModel(data, bt), [data, bt]);
  const [ctxMenu, setCtxMenu] = useState<RowContextMenuState | null>(null);
  const [dialog, setDialog] = useState<SidebarDialogState | null>(null);
  const [dropTarget, setDropTarget] = useState<string | null>(null);
  const dragRef = useRef<DragPayload | null>(null);
  const cleanupResizeRef = useRef<(() => void) | null>(null);

  useEffect(() => () => { cleanupResizeRef.current?.(); }, []);

  if (mode === 'collapsed') return null;

  const isRail = mode === 'rail';
  const backLabel = bt('bot.workspace.backToWorkbench');
  const searchLabel = bt('bot.workspace.search');
  const inboxLabel = bt('bot.workspace.taskCenter');
  const manageLabel = bt('bot.workspace.manage');

  const openContextMenu = (event: MouseEvent, item: SidebarItem) => {
    event.preventDefault();
    event.stopPropagation();
    const maxX = typeof window !== 'undefined' ? Math.max(8, window.innerWidth - 220) : event.clientX;
    const maxY = typeof window !== 'undefined' ? Math.max(8, window.innerHeight - 260) : event.clientY;
    setCtxMenu({
      item,
      x: Math.min(Math.max(8, event.clientX), maxX),
      y: Math.min(Math.max(8, event.clientY), maxY),
    });
  };

  const handleDragStartRow = (event: DragEvent, item: SidebarItem) => {
    dragRef.current = { kind: 'row', key: item.key, sectionId: item.sectionId, pinned: item.pinned };
    event.dataTransfer?.setData(DRAG_ROW_MIME, item.key);
    if (event.dataTransfer) event.dataTransfer.effectAllowed = 'move';
  };

  const handleDragStartSection = (event: DragEvent, sectionId: string) => {
    dragRef.current = { kind: 'section', id: sectionId };
    event.dataTransfer?.setData(DRAG_SECTION_MIME, sectionId);
    if (event.dataTransfer) event.dataTransfer.effectAllowed = 'move';
  };

  const resolveDraggedSectionId = (event: DragEvent): string => {
    const dt = event.dataTransfer?.getData(DRAG_SECTION_MIME);
    if (dt) return dt;
    return dragRef.current?.kind === 'section' ? dragRef.current.id : '';
  };

  const resolveDraggedRowKey = (event: DragEvent): string => {
    const dt = event.dataTransfer?.getData(DRAG_ROW_MIME);
    if (dt) return dt;
    return dragRef.current?.kind === 'row' ? dragRef.current.key : '';
  };

  const reorderSections = (sourceId: string, targetId: string) => {
    if (!sourceId || !targetId || sourceId === targetId) return;
    const ids = model.sections.map((s) => s.id);
    const fromIdx = ids.indexOf(sourceId);
    const toIdx = ids.indexOf(targetId);
    if (fromIdx < 0 || toIdx < 0) return;
    ids.splice(fromIdx, 1);
    ids.splice(toIdx, 0, sourceId);
    void onSectionAction({ action: 'reorder', section_ids: ids });
  };

  const handleDropOnSection = (event: DragEvent, targetSectionId: string) => {
    event.preventDefault();
    event.stopPropagation();
    setDropTarget(null);
    const secId = resolveDraggedSectionId(event);
    if (secId) {
      dragRef.current = null;
      reorderSections(secId, targetSectionId);
      return;
    }
    const rowKey = resolveDraggedRowKey(event);
    if (rowKey) {
      const source = model.allItems.find((i) => i.key === rowKey);
      dragRef.current = null;
      if (source && source.sectionId !== targetSectionId) {
        void onContextAction({ kind: 'move_section', key: rowKey, sectionId: targetSectionId });
      }
    }
  };

  const handleDropOnUngrouped = (event: DragEvent) => {
    event.preventDefault();
    setDropTarget(null);
    const rowKey = resolveDraggedRowKey(event);
    if (!rowKey) return;
    const source = model.allItems.find((i) => i.key === rowKey);
    dragRef.current = null;
    if (source?.sectionId) {
      void onContextAction({ kind: 'move_section', key: rowKey, sectionId: '' });
    }
  };

  const handleDropOnRow = (event: DragEvent, target: SidebarItem) => {
    const rowKey = resolveDraggedRowKey(event);
    if (!rowKey || rowKey === target.key) return;
    const source = model.allItems.find((i) => i.key === rowKey);
    if (!source) return;
    if (source.pinned && target.pinned && source.sectionId === target.sectionId) {
      event.preventDefault();
      event.stopPropagation();
      dragRef.current = null;
      setDropTarget(null);
      void onContextAction({ kind: 'reorder_pin', key: rowKey, targetKey: target.key });
    }
  };

  const restoreWideWidth = width >= SIDEBAR_MIN_WIDTH ? clampSidebarWidth(width) : SIDEBAR_DEFAULT_WIDTH;

  const handleResizeDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    cleanupResizeRef.current?.();
    const startX = e.clientX;
    const startWidth = isRail ? SIDEBAR_RAIL_WIDTH : width;
    const handle = e.currentTarget;
    const pointerId = e.pointerId;
    handle.setPointerCapture?.(pointerId);
    const onMove = (ev: PointerEvent) => {
      const raw = startWidth + (ev.clientX - startX);
      if (raw < SIDEBAR_COLLAPSE_THRESHOLD) {
        onWidthChange(0, 'collapsed');
      } else if (raw < SIDEBAR_SNAP_THRESHOLD) {
        onWidthChange(SIDEBAR_RAIL_WIDTH, 'rail');
      } else {
        onWidthChange(clampSidebarWidth(raw), 'wide');
      }
    };
    const cleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', cleanup);
      window.removeEventListener('pointercancel', cleanup);
      if (handle.hasPointerCapture?.(pointerId)) {
        handle.releasePointerCapture?.(pointerId);
      }
      if (cleanupResizeRef.current === cleanup) cleanupResizeRef.current = null;
    };
    cleanupResizeRef.current = cleanup;
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', cleanup);
    window.addEventListener('pointercancel', cleanup);
  };

  const newMenuItems: PopoverMenuItem[] = [
    { id: 'new-bot', label: bt('bot.sidebar.newBot'), icon: <Bot size={14} />, disabled: !data, onSelect: () => onCreateBot() },
    { id: 'new-group', label: bt('bot.sidebar.newGroup'), icon: <Users size={14} />, disabled: !data || !model.hasActiveBots, onSelect: () => onCreateRoom() },
    { id: 'new-section', label: bt('bot.sidebar.newSection'), icon: <FolderPlus size={14} />, disabled: !data, separatorBefore: true, onSelect: () => setDialog({ kind: 'create_section', name: '', color: 'blue' }) },
  ];

  const submitDialog = () => {
    if (!dialog) return;
    if (dialog.kind === 'create_section') {
      const trimmed = dialog.name.trim();
      if (!trimmed) return;
      void onSectionAction({ action: 'create', name: trimmed, color: dialog.color });
      setDialog(null);
    } else if (dialog.kind === 'rename_section') {
      const trimmed = dialog.name.trim();
      if (!trimmed) return;
      void onSectionAction({ action: 'rename', id: dialog.section.id, name: trimmed });
      setDialog(null);
    } else if (dialog.kind === 'recolor_section') {
      void onSectionAction({ action: 'recolor', id: dialog.section.id, color: dialog.color });
      setDialog(null);
    } else if (dialog.kind === 'rename_item') {
      const trimmed = dialog.name.trim();
      if (!trimmed) return;
      void onContextAction({ kind: 'rename', key: dialog.item.key, name: trimmed });
      setDialog(null);
    }
  };

  const railItems = model.featuredMain ? [model.featuredMain, ...model.allItems.filter((i) => i.key !== model.featuredMain?.key)] : model.allItems;

  return (
    <nav className="bt-sidebar" data-mode={mode} inert={inert} aria-label={manageLabel}>
      <div className="bt-sb-head">
        <button type="button" className="btn ghost icon-only" title={backLabel} aria-label={backLabel} onClick={onBack}>
          <ArrowLeft size={17} />
        </button>
        <div className="bt-sb-head-actions">
          <button
            type="button" className="btn ghost icon-only"
            title={`${searchLabel} (Ctrl+K)`} aria-label={searchLabel}
            disabled={!model.allItems.length} onClick={onOpenSearch}
          >
            <Search size={16} />
          </button>
          <button
            type="button" className="btn ghost icon-only bt-sb-inbox-btn"
            title={inboxLabel} aria-label={inboxLabel}
            aria-current={inboxOpen ? 'true' : undefined} onClick={onOpenInbox}
          >
            <Inbox size={16} />
            {model.inboxCount > 0 ? <span className="bt-sb-inbox-badge">{formatUnread(model.inboxCount)}</span> : null}
          </button>
          <PopoverMenu
            label={bt('bot.sidebar.newItem')}
            align={isRail ? 'start' : 'end'}
            items={newMenuItems}
            trigger={({ open, toggle, ref }) => (
              <button
                ref={ref} type="button" className="btn ghost icon-only"
                title={bt('bot.sidebar.newItem')} aria-label={bt('bot.sidebar.newItem')}
                aria-expanded={open} disabled={!data} onClick={toggle}
              >
                <Plus size={17} />
              </button>
            )}
          />
        </div>
      </div>

      <div className="bt-sb-scroll" onDragEnd={() => { dragRef.current = null; setDropTarget(null); }}>
        {isRail ? (
          <div className="bt-sb-rail-list">
            {railItems.map((item) => (
              <TeamSidebarRow
                key={item.key} item={item} rail selected={!inboxOpen && item.key === selectedKey}
                onSelect={onSelect} onContextMenu={openContextMenu}
                onDragStartRow={handleDragStartRow} onDropOnRow={handleDropOnRow}
              />
            ))}
          </div>
        ) : (
          <>
            {model.featuredMain ? (
              <FeaturedMainTile
                item={model.featuredMain}
                selected={!inboxOpen && model.featuredMain.key === selectedKey}
                onSelect={onSelect}
                onContextMenu={openContextMenu}
              />
            ) : null}

            <div
              className="bt-sb-group"
              data-drop-zone="ungrouped"
              data-drop-active={dropTarget === 'ungrouped' ? 'true' : undefined}
              onDragOver={(e) => { e.preventDefault(); setDropTarget('ungrouped'); }}
              onDragLeave={() => setDropTarget((prev) => (prev === 'ungrouped' ? null : prev))}
              onDrop={handleDropOnUngrouped}
            >
              {model.ungrouped.map((item) => (
                <TeamSidebarRow
                  key={item.key} item={item} rail={false} selected={!inboxOpen && item.key === selectedKey}
                  onSelect={onSelect} onContextMenu={openContextMenu}
                  onDragStartRow={handleDragStartRow} onDropOnRow={handleDropOnRow}
                />
              ))}
            </div>

            {model.sectionGroups.map(({ section, items, clusterMembers, clusterBadge }, index) => {
              const secMenuItems: PopoverMenuItem[] = [
                { id: 'rename', label: bt('bot.sidebar.renameSection'), onSelect: () => setDialog({ kind: 'rename_section', section, name: section.name }) },
                { id: 'color', label: bt('bot.sidebar.changeColor'), onSelect: () => setDialog({ kind: 'recolor_section', section, color: (section.color as BotInkKey) || 'blue' }) },
                {
                  id: 'up', label: bt('bot.sidebar.moveUp'), disabled: index === 0,
                  onSelect: () => reorderSections(section.id, model.sections[index - 1]?.id ?? ''),
                },
                {
                  id: 'down', label: bt('bot.sidebar.moveDown'), disabled: index === model.sectionGroups.length - 1,
                  onSelect: () => reorderSections(section.id, model.sections[index + 1]?.id ?? ''),
                },
                {
                  id: 'dissolve', label: bt('bot.sidebar.dissolveSection'), danger: true, separatorBefore: true,
                  onSelect: () => void onSectionAction({ action: 'dissolve', id: section.id }),
                },
              ];

              const addItems: PopoverMenuItem[] = [
                { id: 'add-bot', label: bt('bot.sidebar.newBot'), icon: <Bot size={14} />, onSelect: () => onCreateBot(section.id) },
                { id: 'add-group', label: bt('bot.sidebar.newGroup'), icon: <Users size={14} />, disabled: !model.hasActiveBots, onSelect: () => onCreateRoom(section.id) },
              ];

              const shownCluster = clusterMembers.slice(0, 3);
              const overflow = clusterMembers.length - shownCluster.length;

              return (
                <section
                  key={section.id}
                  className="bt-sb-section"
                  data-section-id={section.id}
                  data-collapsed={section.collapsed ? 'true' : undefined}
                  data-drop-active={dropTarget === section.id ? 'true' : undefined}
                  onDragOver={(e) => { e.preventDefault(); e.stopPropagation(); setDropTarget(section.id); }}
                  onDragLeave={() => setDropTarget((prev) => (prev === section.id ? null : prev))}
                  onDrop={(e) => handleDropOnSection(e, section.id)}
                >
                  <div
                    className="bt-sb-sec-head"
                    draggable
                    data-section-drag={section.id}
                    onDragStart={(e) => handleDragStartSection(e, section.id)}
                  >
                    <button
                      type="button"
                      className="bt-sb-sec-toggle"
                      aria-expanded={!section.collapsed}
                      onClick={() => void onSectionAction({ action: 'collapse', id: section.id, collapsed: !section.collapsed })}
                    >
                      <ChevronRight size={13} className="bt-sb-sec-chev" aria-hidden="true" />
                      {section.color ? <span className="bt-sb-sec-dot" data-ink={section.color} aria-hidden="true" /> : null}
                      <span className="bt-sb-sec-name">{section.name}</span>
                      <span className="bt-sb-sec-count">{items.length}</span>
                    </button>

                    <div className="bt-sb-sec-actions">
                      <PopoverMenu
                        label={bt('bot.sidebar.addToSection', { name: section.name })}
                        align="end"
                        items={addItems}
                        trigger={({ open, toggle, ref }) => (
                          <button
                            ref={ref} type="button" className="bt-sb-sec-btn"
                            aria-label={bt('bot.sidebar.addToSection', { name: section.name })}
                            aria-expanded={open} onClick={toggle}
                          >
                            <Plus size={13} />
                          </button>
                        )}
                      />
                      <PopoverMenu
                        label={bt('bot.sidebar.sectionActions', { name: section.name })}
                        align="end"
                        items={secMenuItems}
                        trigger={({ open, toggle, ref }) => (
                          <button
                            ref={ref} type="button" className="bt-sb-sec-btn"
                            aria-label={bt('bot.sidebar.sectionActions', { name: section.name })}
                            aria-expanded={open} onClick={toggle}
                          >
                            <MoreHorizontal size={13} />
                          </button>
                        )}
                      />
                    </div>
                  </div>

                  {section.collapsed ? (
                    items.length > 0 ? (
                      <div
                        className="bt-sb-cluster"
                        onClick={() => void onSectionAction({ action: 'collapse', id: section.id, collapsed: false })}
                      >
                        <span className="bt-sb-cluster-faces">
                          {shownCluster.map((m) => (
                            <span key={m.id} className="bt-sb-cluster-face">
                              <BotAvatar bot={m} size={18} showBadge={false} />
                            </span>
                          ))}
                          {overflow > 0 ? <span className="bt-sb-cluster-more">+{overflow}</span> : null}
                        </span>
                        {clusterBadge ? (
                          <span
                            className="bt-sb-cluster-badge"
                            data-cluster-badge={clusterBadge.kind}
                            aria-label={
                              clusterBadge.kind === 'waiting'
                                ? bt('bot.sidebar.waitingStatus')
                                : clusterBadge.kind === 'working'
                                  ? bt('bot.sidebar.workingStatus')
                                  : bt('bot.sidebar.unreadCount', { count: clusterBadge.count })
                            }
                          >
                            {clusterBadge.kind === 'unread' ? formatUnread(clusterBadge.count) : clusterBadge.count}
                          </span>
                        ) : null}
                      </div>
                    ) : null
                  ) : (
                    <div className="bt-sb-sec-body">
                      {items.map((item) => (
                        <TeamSidebarRow
                          key={item.key} item={item} rail={false} selected={!inboxOpen && item.key === selectedKey}
                          onSelect={onSelect} onContextMenu={openContextMenu}
                          onDragStartRow={handleDragStartRow} onDropOnRow={handleDropOnRow}
                        />
                      ))}
                    </div>
                  )}
                </section>
              );
            })}
          </>
        )}
      </div>

      <div className="bt-sb-foot">
        <button
          type="button"
          className="bt-sb-console-btn"
          aria-label={manageLabel}
          title={manageLabel}
          disabled={!data}
          onClick={onOpenConsole}
        >
          <Settings2 size={16} aria-hidden="true" />
          {!isRail ? <span className="bt-sb-console-label">{manageLabel}</span> : null}
          {model.consoleAttention ? <span className="bt-sb-attention-dot" aria-label={bt('bot.workspace.needsAttention')} /> : null}
        </button>
        <button
          type="button"
          className="btn ghost icon-only"
          aria-label={isRail ? bt('bot.sidebar.expandSidebar') : bt('bot.sidebar.collapseRail')}
          title={isRail ? bt('bot.sidebar.expandSidebar') : bt('bot.sidebar.collapseRail')}
          onClick={() => onWidthChange(isRail ? restoreWideWidth : SIDEBAR_RAIL_WIDTH, isRail ? 'wide' : 'rail')}
        >
          {isRail ? <PanelLeftOpen size={16} /> : <PanelLeftClose size={16} />}
        </button>
        {isRail ? (
          <button
            type="button"
            className="btn ghost icon-only"
            aria-label={bt('bot.sidebar.hideSidebar')}
            title={bt('bot.sidebar.hideSidebar')}
            onClick={() => onWidthChange(0, 'collapsed')}
          >
            <ChevronsLeft size={16} />
          </button>
        ) : null}
      </div>

      <div
        role="separator"
        aria-orientation="vertical"
        aria-label={bt('bot.sidebar.resize')}
        aria-valuemin={0}
        aria-valuemax={SIDEBAR_MAX_WIDTH}
        aria-valuenow={isRail ? SIDEBAR_RAIL_WIDTH : width}
        tabIndex={0}
        className="bt-sb-resize"
        onPointerDown={handleResizeDown}
        onDoubleClick={() => onWidthChange(isRail ? restoreWideWidth : SIDEBAR_RAIL_WIDTH, isRail ? 'wide' : 'rail')}
        onKeyDown={(e) => {
          if (isImeComposing(e)) return;
          if (e.key === 'ArrowLeft') {
            e.preventDefault();
            if (isRail) {
              onWidthChange(0, 'collapsed');
              return;
            }
            const next = width - 16;
            if (next < SIDEBAR_MIN_WIDTH) onWidthChange(SIDEBAR_RAIL_WIDTH, 'rail');
            else onWidthChange(next, 'wide');
          } else if (e.key === 'ArrowRight') {
            e.preventDefault();
            if (isRail) onWidthChange(restoreWideWidth, 'wide');
            else onWidthChange(clampSidebarWidth(width + 16), 'wide');
          }
        }}
      />

      <RowContextMenu
        menu={ctxMenu}
        sections={model.sections}
        onClose={() => setCtxMenu(null)}
        onAction={(action) => void onContextAction(action)}
        onRequestRename={(item) => setDialog({ kind: 'rename_item', item, name: item.name })}
      />

      <TeamSidebarDialogs dialog={dialog} onChange={setDialog} onSubmit={submitDialog} />
    </nav>
  );
}
