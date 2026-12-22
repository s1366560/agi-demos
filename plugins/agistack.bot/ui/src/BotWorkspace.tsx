import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ArrowLeft, Bot, ChevronRight, PanelLeftOpen, Plus, Search, Sparkles, Users } from 'lucide-react';

import './ui/tokens.css';
import './ui/DynamicIsland.css';
import './ui/DeepView.css';
import './TeamSidebar.css';
import './workspace.css';
import './TaskCenter.css';
import './InboxView.css';
import './DetailsDrawer.css';
import './MemorySide.css';

import { ResizeHandle } from '@agistack/ui-primitives';
import { FolderPicker } from './WorkspaceFolder';
import type { BotTarget } from './botNotices';
import { BotSettings } from './FailureNotice';
import { Conversation } from './Conversation';
import { DetailsDrawer, type DetailsDrawerMode } from './DetailsDrawer';
import { BotEditor, RoomEditor, type BotSection as BotEditorSection } from './Editors';
import { HeaderIsland } from './HeaderIsland';
import { InboxView } from './InboxView';
import { useBotI18n } from './i18n';
import { Inspector, type InspectorMode } from './Inspector';
import { MemoryModal } from './MemoryModal';
import { Routines } from './Routines';
import { Avatar, Modal } from './shared';
import { TeamSidebar } from './TeamSidebar';
import {
  SIDEBAR_RAIL_WIDTH, clampSidebarWidth, findFeaturedMainBotId,
  readStoredSidebarState, writeStoredSidebarState,
  type SidebarContextAction, type SidebarMode,
} from './sidebarModel';
import { isImeComposing } from './ui/motion';
import { useOutbox } from './useOutbox';
import { ActionSessions } from './ActionSessions';
import type { ExchangeTarget } from './Exchange';
import type { Bookmarks, Location } from './timeline';
import { groupRequests } from './requests';
import { draftBot, errorText, inChat, memberMentions, useBotClient } from './client';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSectionCommand } from '@agistack/bot-contracts/generated/BotSectionCommand';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

type Editor = BotDefinition | BotRoom | 'manage' | 'search';

const MODAL_DIALOG_SELECTOR = '[role="dialog"],[aria-modal="true"],dialog[open]';

function hasActiveModal(target: EventTarget | null): boolean {
  if (target instanceof Element && target.closest(MODAL_DIALOG_SELECTOR)) return true;
  return typeof document !== 'undefined' && Boolean(document.querySelector('[aria-modal="true"],dialog[open]'));
}

type WorkspaceProps = {
  pickWorkspace?: () => Promise<string | null>;
  sdk: ClientPluginViewProps['sdk'];
  host: Pick<ClientPluginViewProps['host'], 'onCloseView'> & Partial<Pick<ClientPluginViewProps['host'], 'onOpenSettings' | 'notificationButton'>>;
};

export default function BotWorkspace({ sdk, host, pickWorkspace }: WorkspaceProps) {
  const owner = sdk.auth.getPrincipal();
  return <FolderPicker.Provider value={pickWorkspace}>
    <BotSettings.Provider value={host.onOpenSettings}>
      <Workspace key={JSON.stringify([sdk.pluginId, owner?.tenant_id, owner?.project_id, owner?.user_id])} sdk={sdk} host={host} />
    </BotSettings.Provider>
  </FolderPicker.Provider>;
}

function Workspace({ sdk, host }: WorkspaceProps) {
  const { bt } = useBotI18n();
  const client = useBotClient(sdk);
  const { data, control, notices } = client;
  const [selected, setSelected] = useState('');
  const [center, setCenter] = useState(false);
  const [centerMode, setCenterMode] = useState<InspectorMode>('activity');
  const [centerDetail, setCenterDetail] = useState('');
  const [bootstrapping, setBootstrapping] = useState(false);
  const centerTitle = bt('bot.workspace.taskCenter');
  const allGroups = useMemo(() => groupRequests(data?.tasks ?? []), [data?.tasks]);
  const [editor, edit] = useState<Editor>();
  // Suggestions belong to the current user and never grant a connection.
  const [suggestions, setSuggestions] = useState(() => new Map<string, string[]>());
  const [mode, setMode] = useState<DetailsDrawerMode | null>(null);
  const [detail, setDetail] = useState('');
  const [guide, setGuide] = useState(() => window.innerWidth >= 900);
  const [width, setWidth] = useState(320);
  const [routinesOpen, setRoutinesOpen] = useState(false);
  const [memoryOpen, setMemoryOpen] = useState(false);
  const [pendingSideAsk, setPendingSideAsk] = useState<{ botId: string; question: string; seq: number } | null>(null);
  const [showGoalSeq, setShowGoalSeq] = useState(0);
  const [narrow, setNarrow] = useState(() => window.innerWidth < 900);
  const [sidebar, setSidebar] = useState(() => readStoredSidebarState(window.innerWidth < 900));
  const [query, setQuery] = useState('');
  const [exchangeTarget, setExchange] = useState<ExchangeTarget>();
  const forward = useRef<ExchangeTarget | undefined>(undefined);
  const [jump, setJump] = useState<Location>();
  const [bookmarks] = useState<Bookmarks>(() => new Map());
  const opener = useRef<HTMLElement | undefined>(undefined);
  const [section, setSection] = useState<BotEditorSection>();
  useEffect(() => {
    if (client.offline === 'auth' || client.offline === 'permission') {
      edit(undefined);
      setSection(undefined);
      setRoutinesOpen(false);
      setMemoryOpen(false);
      setPendingSideAsk(null);
      setOnce(undefined);
      setSuggestions(new Map());
    }
  }, [client.offline]);
  const [once, setOnce] = useState<{ scope: string; root: string }>();
  const input = useRef<HTMLTextAreaElement>(null);
  const inspector = useRef<HTMLElement>(null);
  const returnFocus = useRef<HTMLElement>(null);
  const entries = useMemo(() => [
    ...data?.bots.filter(b => !b.archived).map(b => ({ key: 'bot:' + b.id, bot: b, room: undefined })) ?? [],
    ...data?.rooms.filter(r => !r.archived).map(r => ({ key: 'room:' + r.id, room: r, bot: undefined })) ?? [],
  ], [data]);
  // A stale deep link must never open (or acknowledge reads in) another chat.
  const defaultEntry = entries.find(item => item.bot?.is_main) ?? entries[0];
  const entry = selected ? entries.find(item => item.key === selected) : defaultEntry;
  const key = entry?.key ?? '';
  const room = entry?.room;
  const bot = entry?.bot ?? data?.bots.find(item => item.id === room?.host_id);
  const members = data?.bots.filter(b => !b.archived && !b.disabled && room?.members.includes(b.id)) ?? [];
  const messages = useMemo(() => data?.messages.filter(e => e.conversation_id === key) ?? [], [data?.messages, key]);
  const tasks = useMemo(() => data?.tasks.filter(t => t.conversation_id === key)
    .sort((a, b) => b.created_at - a.created_at) ?? [], [data, key]);
  const outbox = useOutbox(client, key, data?.messages);
  const authorized = room ? members.filter(m => m.id !== bot?.id) : data?.bots.filter(item =>
    !item.disabled && !item.archived && item.id !== bot?.id && (bot?.autonomous || bot?.targets.includes('bot:' + item.id))) ?? [];
  const mentions = memberMentions(outbox.draft.text.trim(), authorized);
  const canChooseOnce = !room && !bot?.workspace && !outbox.draft.reply && !outbox.draft.remember &&
    (!outbox.draft.nonce || outbox.requiresWorkspace) && !mentions.length;
  const groups = useMemo(() => groupRequests(tasks), [tasks]);
  const opened = useRef(false);
  useLayoutEffect(() => {
    if (!key || opened.current || !input.current) return;
    opened.current = true;
    if (document.activeElement === document.body) input.current.focus({ preventScroll: true });
  }, [key]);
  useLayoutEffect(() => {
    if (!center && narrow && guide && key) inspector.current?.focus({ preventScroll: true });
  }, [narrow, guide, key, center]);
  function closeInspector() {
    setGuide(false);
    const target = returnFocus.current;
    if (narrow) requestAnimationFrame(() => {
      if (target?.isConnected) target.focus({ preventScroll: true });
      else input.current?.focus({ preventScroll: true });
    });
  }
  useLayoutEffect(() => {
    if (!exchangeTarget && opener.current) {
      const target = opener.current;
      opener.current = undefined;
      if (target.isConnected) target.focus({ preventScroll: true });
      else input.current?.focus({ preventScroll: true });
    }
  }, [exchangeTarget]);
  function exchange(target?: ExchangeTarget) {
    // Restore the reader's bookmark on forward. Only a new receipt click
    // explicitly jumps to the original event.
    forward.current = !target && exchangeTarget
      ? { taskId: exchangeTarget.taskId, opener: exchangeTarget.opener } : undefined;
    if (target) {
      opener.current = target.opener;
      if (narrow) setGuide(false);
    }
    setExchange(target);
  }
  function jumpToMessage(task: BotTask) {
    if (center && !openSource(task.conversation_id)) return;
    opener.current = undefined;
    setExchange(undefined);
    setJump({ taskId: task.parent_task_id && center ? task.root_task_id : task.task_id });
    if (narrow) setGuide(false);
  }
  function openContextSettings(owner: BotDefinition, area: 'model' | 'permissions' = 'model') {
    setSection(area);
    edit(owner);
  }
  function openWorkspace() {
    if (!entry?.bot) return;
    setSection('permissions');
    edit(entry.bot);
  }
  useEffect(() => {
    const resize = () => {
      const nextNarrow = window.innerWidth < 900;
      setNarrow(nextNarrow);
      if (nextNarrow) {
        setSidebar(prev => (prev.mode === 'wide' ? { ...prev, mode: 'rail' } : prev));
      }
    };
    window.addEventListener('resize', resize);
    return () => window.removeEventListener('resize', resize);
  }, []);

  function handleSidebarWidth(nextWidth: number, nextMode: SidebarMode) {
    setSidebar(prev => {
      const storedWidth = nextMode === 'wide' ? clampSidebarWidth(nextWidth) : prev.width;
      writeStoredSidebarState(storedWidth, nextMode);
      return { width: storedWidth, mode: nextMode };
    });
  }

  function select(next: string) {
    setCenter(false);
    forward.current = undefined;
    edit(undefined);
    setRoutinesOpen(false);
    setMemoryOpen(false);
    setPendingSideAsk(null);
    setSelected(next);
    opener.current = undefined;
    setExchange(undefined);
    setJump(undefined);
    setSection(undefined);
    if (next !== key) setOnce(undefined);
    setDetail('');
    setMode(null);
    client.setError('');
    if (window.innerWidth < 900) setGuide(false);
  }
  const sideAskSeqRef = useRef(0);
  function handleSideCommand(question?: string) {
    if (!entry?.bot || room) return;
    setMode('side');
    setDetail('');
    setGuide(true);
    const trimmed = question?.trim();
    if (trimmed) {
      setPendingSideAsk({ botId: entry.bot.id, question: trimmed, seq: ++sideAskSeqRef.current });
    }
  }
  function openSource(source: string) {
    if (!entries.some(item => item.key === source)) {
      client.setError(bt('bot.workspace.restoreArchivedFirst'));
      return false;
    }
    select(source);
    return true;
  }
  const [pendingReply, setPendingReply] = useState<BotTask>();
  useLayoutEffect(() => {
    if (!pendingReply || center) return;
    setPendingReply(undefined);
    if (key === pendingReply.conversation_id && tasks.some(t => t.task_id === pendingReply.task_id)) reply(pendingReply);
  }, [center, key, pendingReply, tasks]);
  const target = useRef<(notice: BotTarget) => void>(() => {});
  target.current = notice => {
    if (notice.kind === 'sync') {
      if (client.offline) void client.refresh(true);
      return;
    }
    if (notice.kind === 'control') {
      client.checkControls();
      return;
    }
    if (!notice.conversation) return;
    select(notice.conversation);
    if (notice.taskId) {
      setMode('tasks');
      setDetail(notice.taskId);
      setGuide(true);
    }
  };
  useLayoutEffect(() => notices.mount(notice => target.current(notice)), [notices]);
  useEffect(() => {
    notices.visible(center || editor || exchangeTarget ? '' : key);
  }, [notices, key, center, editor, exchangeTarget]);
  useEffect(() => {
    if (client.offline) notices.sync(true, ['auth', 'permission'].includes(client.offline));
    else if (data) {
      notices.sync(false);
      notices.snapshot(data);
    }
  }, [notices, data, client.offline]);
  useEffect(() => {
    if (editor) return;
    const shown = center ? data?.tasks.find(task => task.task_id === centerDetail)
      : guide && tasks.find(task => task.task_id === detail);
    if (shown) notices.viewed(shown.conversation_id, shown.task_id);
  }, [notices, editor, center, centerDetail, data, guide, detail, tasks]);

  function reply(task: BotTask) {
    if (center) {
      if (openSource(task.conversation_id)) setPendingReply(task);
      return;
    }
    opener.current = undefined;
    setExchange(undefined);
    setOnce(undefined);
    outbox.setDraft({ reply: task.task_id });
    if (window.innerWidth < 900) setGuide(false);
    requestAnimationFrame(() => input.current?.focus());
  }
  function inspect(task: BotTask) {
    setMode('tasks');
    setGuide(true);
    setDetail(task.task_id);
  }
  function createBot(sectionId?: string) {
    edit(sectionId ? { ...draftBot(), section_id: sectionId } : draftBot());
  }
  function createRoom(sectionId?: string) {
    const hostId = members[0]?.id ?? data?.bots.find(b => !b.disabled && !b.archived)?.id ?? '';
    edit({
      id: '', name: '', host_id: hostId, members: hostId ? [hostId] : [],
      archived: false, version: 0, section_id: sectionId,
    });
  }
  function openConnections() {
    if (entry?.bot) { setSection('connections'); edit(entry.bot); }
  }

  async function handleBootstrapChief() {
    if (bootstrapping) return;
    setBootstrapping(true);
    client.setError('');
    try {
      const chief = await client.bootstrap();
      select('bot:' + chief.id);
    } catch (e) {
      client.setError(errorText(e, client.getLocale()));
    } finally {
      setBootstrapping(false);
    }
  }

  async function handleSectionAction(command: BotSectionCommand) {
    try {
      client.setError('');
      await client.saveSections(command);
    } catch (e) {
      client.setError(errorText(e, client.getLocale()));
    }
  }

  async function handleContextAction(action: SidebarContextAction) {
    if (!data) return;
    const isRoom = action.key.startsWith('room:');
    const id = action.key.slice(isRoom ? 5 : 4);
    const targetBot = isRoom ? undefined : data.bots.find(b => b.id === id);
    const targetRoom = isRoom ? data.rooms.find(r => r.id === id) : undefined;
    if (!targetBot && !targetRoom) return;

    if (action.kind === 'settings') {
      edit(targetRoom ?? targetBot);
      return;
    }

    try {
      client.setError('');
      if (action.kind === 'pin' || action.kind === 'unpin') {
        const pinned = action.kind === 'pin';
        const maxOrder = Math.max(
          0,
          ...data.bots.map(b => b.pin_order ?? 0),
          ...data.rooms.map(r => r.pin_order ?? 0),
        );
        const pin_order = pinned ? maxOrder + 1 : undefined;
        if (targetBot) await client.saveBot({ ...targetBot, pinned, pin_order });
        else if (targetRoom) await client.saveRoom({ ...targetRoom, pinned, pin_order });
      } else if (action.kind === 'reorder_pin') {
        const scopeSection = (targetBot?.section_id ?? targetRoom?.section_id) || '';
        const featuredMainId = findFeaturedMainBotId(data.bots);
        const latestAtByKey = new Map<string, number>();
        for (const m of data.messages) {
          if (!inChat(m)) continue;
          const prev = latestAtByKey.get(m.conversation_id) ?? 0;
          if (m.created_at > prev) latestAtByKey.set(m.conversation_id, m.created_at);
        }
        for (const t of data.tasks) {
          if (t.control) continue;
          const prev = latestAtByKey.get(t.conversation_id) ?? 0;
          if (t.updated_at > prev) latestAtByKey.set(t.conversation_id, t.updated_at);
        }
        const pinnedBots = data.bots.filter(
          b => !b.archived && b.pinned && (b.section_id || '') === scopeSection && b.id !== featuredMainId,
        );
        const pinnedRooms = data.rooms.filter(
          r => !r.archived && r.pinned && (r.section_id || '') === scopeSection,
        );
        const combined = [
          ...pinnedBots.map(b => ({
            key: 'bot:' + b.id,
            order: b.pin_order ?? Number.MAX_SAFE_INTEGER,
            latestAt: latestAtByKey.get('bot:' + b.id) ?? 0,
            bot: b,
            room: undefined as BotRoom | undefined,
          })),
          ...pinnedRooms.map(r => ({
            key: 'room:' + r.id,
            order: r.pin_order ?? Number.MAX_SAFE_INTEGER,
            latestAt: latestAtByKey.get('room:' + r.id) ?? 0,
            bot: undefined as BotDefinition | undefined,
            room: r,
          })),
        ].sort((a, b) => a.order - b.order || b.latestAt - a.latestAt);
        const fromIdx = combined.findIndex(item => item.key === action.key);
        const toIdx = combined.findIndex(item => item.key === action.targetKey);
        if (fromIdx >= 0 && toIdx >= 0 && fromIdx !== toIdx) {
          const [moved] = combined.splice(fromIdx, 1);
          combined.splice(toIdx, 0, moved);
          for (let i = 0; i < combined.length; i += 1) {
            const nextOrder = i + 1;
            const entryItem = combined[i];
            if (entryItem.order === nextOrder) continue;
            if (entryItem.bot) await client.saveBot({ ...entryItem.bot, pin_order: nextOrder });
            else if (entryItem.room) await client.saveRoom({ ...entryItem.room, pin_order: nextOrder });
          }
        }
      } else if (action.kind === 'move_section') {
        const section_id = action.sectionId || undefined;
        if (targetBot) await client.saveBot({ ...targetBot, section_id });
        else if (targetRoom) await client.saveRoom({ ...targetRoom, section_id });
      } else if (action.kind === 'rename') {
        const nextName = action.name.trim();
        if (!nextName) return;
        if (targetBot) await client.saveBot({ ...targetBot, name: nextName });
        else if (targetRoom) await client.saveRoom({ ...targetRoom, name: nextName });
      } else if ((action.kind === 'mute' || action.kind === 'unmute') && targetBot) {
        await client.saveBot({ ...targetBot, muted: action.kind === 'mute' });
      }
    } catch (e) {
      client.setError(errorText(e, client.getLocale()));
    }
  }

  const create = bt('bot.workspace.createBot');
  const search = bt('bot.workspace.search');
  const matches = entries.filter(({ bot: b, room: r }) => [b?.name, b?.description, b?.role, r?.name]
    .join(' ').toLocaleLowerCase().includes(query.toLocaleLowerCase().trim()));
  const manage = bt('bot.workspace.manage');
  const details = bt('bot.workspace.showDetails');
  const side = !center && guide && !!key;
  const isLegacySnapshot = data !== null && data.inbox === undefined && data.sections === undefined;
  const hasVisibleTasks = tasks.some(item => !item.control);
  const effectiveMode: DetailsDrawerMode = mode ?? (isLegacySnapshot && hasVisibleTasks ? 'activity' : 'details');
  const sidebarPx = sidebar.mode === 'collapsed'
    ? '0px'
    : sidebar.mode === 'rail'
      ? `${SIDEBAR_RAIL_WIDTH}px`
      : `${sidebar.width}px`;

  return <ActionSessions tasks={data?.tasks}><div
    className={'bot-app' + (side ? ' bot-guide-open' : '') + (sidebar.mode === 'collapsed' ? ' bot-sidebar-collapsed' : '')}
    data-sidebar-mode={sidebar.mode}
    onKeyDown={event => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k' &&
          !event.defaultPrevented && !isImeComposing(event) && !editor && entries.length > 0 &&
          !hasActiveModal(event.target)) {
        event.preventDefault();
        setQuery('');
        edit('search');
        return;
      }
      if (center || editor || exchangeTarget || event.defaultPrevented || isImeComposing(event) ||
          (narrow && guide) || !forward.current || (event.target as HTMLElement).closest('input,textarea,[contenteditable]')) return;
      const next = (event.altKey && event.key === 'ArrowRight') || (event.metaKey && event.key === ']');
      if (!next || !tasks.some(task => task.task_id === forward.current?.taskId)) return;
      event.preventDefault();
      exchange(forward.current);
    }}
    style={{ '--bot-width': width + 'px', '--bot-sidebar-width': sidebarPx } as React.CSSProperties}>
    <TeamSidebar
      data={data}
      selectedKey={key}
      inboxOpen={center}
      width={sidebar.width}
      mode={sidebar.mode}
      inert={narrow && side}
      onWidthChange={handleSidebarWidth}
      onSelect={select}
      onOpenInbox={() => { setCenter(true); setCenterDetail(''); setExchange(undefined); }}
      onOpenSearch={() => { setQuery(''); edit('search'); }}
      onOpenConsole={() => edit('manage')}
      onCreateBot={createBot}
      onCreateRoom={createRoom}
      onSectionAction={handleSectionAction}
      onContextAction={handleContextAction}
      onBack={host.onCloseView}
    />

    <main className="bot-main" inert={narrow && side}
      onFocusCapture={event => { returnFocus.current = event.target; }}>
      {!center ? (
        <HeaderIsland
          bot={bot}
          room={room}
          members={members}
          tasks={tasks}
          client={client}
          detailsOpen={guide}
          memoryUpdatedAt={client.memoryUpdatedAt}
          openGoalSignal={showGoalSeq}
          onToggleDetails={() => {
            if (guide) {
              closeInspector();
            } else {
              setMode('details');
              setDetail('');
              setGuide(true);
            }
          }}
          onOpenSettings={() => edit(room ?? bot)}
          onInspectTask={inspect}
          onSelectConversation={select}
          notificationButton={host.notificationButton}
          onOpenConnections={entry?.bot ? openConnections : undefined}
          allBots={data?.bots}
          sidebarCollapsed={sidebar.mode === 'collapsed'}
          onExpandSidebar={() => handleSidebarWidth(sidebar.width, 'wide')}
        />
      ) : (
        <HeaderIsland
          statusOnly
          bot={bot}
          room={room}
          members={members}
          tasks={[]}
          client={client}
          detailsOpen={false}
          onToggleDetails={() => {}}
          onOpenSettings={() => {}}
          onInspectTask={inspect}
          onSelectConversation={select}
        />
      )}
      {!data ? !client.offline && <p role="status" className="bot-empty">{bt('bot.workspace.syncing')}</p>
        : center && data.inbox !== undefined ? (
          <InboxView
            sdk={sdk}
            data={data}
            client={client}
            onOpenConversation={select}
            onJumpToTask={jumpToMessage}
            onClose={() => { setCenter(false); setCenterDetail(''); }}
            onOpenSettings={openContextSettings}
            onReplyTask={reply}
            onOpenExchange={target => {
              const item = data.tasks.find(t => t.task_id === target?.taskId);
              if (item && openSource(item.conversation_id)) exchange(target);
            }}
            onInspectDetail={setCenterDetail}
            notificationButton={host.notificationButton}
            sidebarCollapsed={sidebar.mode === 'collapsed'}
            onExpandSidebar={() => handleSidebarWidth(sidebar.width, 'wide')}
            canClose={Boolean(entry)}
          />
        )
        : center ? <section className="bot-center" aria-label={centerTitle}
          onKeyDown={e => {
            if (e.key === 'Escape' && centerDetail && !isImeComposing(e) && !e.defaultPrevented && !hasActiveModal(e.target)) {
              e.preventDefault();
              e.stopPropagation();
              setCenterDetail('');
            }
          }}>
          <header className="bot-center-head bot-row">
            <div className="bot-row">
              {sidebar.mode === 'collapsed' && (
                <button
                  type="button"
                  className="btn ghost icon-only"
                  aria-label={bt('bot.sidebar.expandSidebar')}
                  title={bt('bot.sidebar.expandSidebar')}
                  onClick={() => handleSidebarWidth(sidebar.width, 'wide')}
                >
                  <PanelLeftOpen size={17} />
                </button>
              )}
              <div><h1>{centerTitle}</h1><span>{bt('bot.workspace.allBots')} · {data.bots.filter(b => !b.archived).length}</span></div>
            </div>
            <div className="bot-row">
              {host.notificationButton}
              {entry && <button className="btn ghost sm" onClick={() => setCenter(false)}>
                <ArrowLeft size={14} />{bt('bot.workspace.backToChat')}</button>}
            </div>
          </header>
          <Inspector center sdk={sdk} conversation="" client={client} data={data} tasks={data.tasks} messages={data.messages}
            members={[]} mode={centerMode} change={next => { setCenterMode(next); setCenterDetail(''); }}
            control={control} detail={centerDetail} setDetail={setCenterDetail} reply={reply} settings={openContextSettings}
            groups={allGroups} jumpToMessage={jumpToMessage} close={() => setCenter(false)} edit={() => edit('manage')}
            exchange={target => {
              const item = data.tasks.find(t => t.task_id === target?.taskId);
              if (item && openSource(item.conversation_id)) exchange(target);
            }} />
        </section>
        : selected && !key ? <div className="bot-welcome">
          <p role="status">{bt('bot.workspace.conversationUnavailable')}</p>
          <button className="btn sm" onClick={() => edit('manage')}>{manage}</button>
        </div>
        : !key ? <div className="bot-welcome">
          <div className="bot-mark"><Bot size={30} /></div>
          <h1>{bt('bot.workspace.welcomeTitle')}</h1>
          <p>{bt('bot.workspace.welcomeBody')}</p>
          <div className="bt-welcome-actions">
            {data.bots.length === 0 ? (
              <>
                <button
                  type="button"
                  className="btn primary"
                  disabled={bootstrapping}
                  onClick={() => void handleBootstrapChief()}
                >
                  <Sparkles size={16} />
                  {bootstrapping ? bt('bot.workspace.startingChief') : bt('bot.workspace.startWithChief')}
                </button>
                <button type="button" className="btn" onClick={() => createBot()}>
                  <Plus size={16} />{create}
                </button>
              </>
            ) : (
              <>
                <button type="button" className="btn primary" onClick={() => createBot()}>
                  <Plus size={16} />{create}
                </button>
                <button type="button" className="btn ghost" onClick={() => edit('manage')}>{manage}</button>
              </>
            )}
          </div>
        </div>
        : <Conversation key={key} conversation={key} bot={bot} data={data} client={client}
            tasks={tasks} messages={messages} room={room} authorized={authorized} mentions={mentions}
            connections={openConnections} edit={() => edit(room ?? bot)}
            inspect={inspect} reply={reply} input={input} outbox={outbox} foreground={!editor && !memoryOpen && !(narrow && guide)}
            exchangeTarget={exchangeTarget} exchange={exchange} select={select} settings={openContextSettings}
            bookmarks={bookmarks} jump={jump} workspace={openWorkspace}
            workspaceOnce={once?.scope === key ? once.root : undefined} clearOnce={() => setOnce(undefined)}
            onSideCommand={handleSideCommand}
            onRoutineCommand={() => setRoutinesOpen(true)}
            library={() => { setMode('library'); setDetail(''); setGuide(true); }} />}
    </main>

    {side && data && <aside ref={inspector} className="bot-inspector" tabIndex={-1}
      aria-label={details} onKeyDown={event => {
        if (event.key !== 'Escape' || event.defaultPrevented || isImeComposing(event) ||
            hasActiveModal(event.target)) return;
        event.preventDefault();
        event.stopPropagation();
        closeInspector();
      }}>
      <ResizeHandle side="right" label={bt('bot.workspace.resizeDetails')}
        onDragDelta={dx => setWidth(w => Math.min(Math.round(window.innerWidth * 0.48), Math.max(300, w + dx)))} />
      <DetailsDrawer
        key={key}
        sdk={sdk}
        conversation={key}
        client={client}
        data={data}
        bot={bot}
        room={room}
        members={members}
        tasks={tasks}
        messages={messages}
        groups={groups}
        mode={effectiveMode}
        detail={detail}
        onChangeMode={next => { setMode(next); setDetail(''); }}
        onSetDetail={setDetail}
        onOpenEditor={area => {
          if (room) edit(room);
          else if (bot) {
            setSection(area);
            edit(bot);
          }
        }}
        onOpenMemoryModal={() => setMemoryOpen(true)}
        onOpenRoutines={() => setRoutinesOpen(true)}
        onReply={reply}
        onExchange={exchange}
        onJumpToMessage={jumpToMessage}
        onClose={closeInspector}
        onSelectConversation={select}
        onShowGoal={() => setShowGoalSeq(n => n + 1)}
        settings={openContextSettings}
        pendingSideQuestion={pendingSideAsk && entry?.bot?.id === pendingSideAsk.botId ? pendingSideAsk : null}
        onConsumedPendingSide={() => setPendingSideAsk(null)}
      />
    </aside>}

    {memoryOpen && data && (entry?.bot || room) && (
      <MemoryModal
        bot={room ? undefined : entry?.bot}
        room={room}
        client={client}
        onClose={() => setMemoryOpen(false)}
      />
    )}

    {routinesOpen && data && key && (
      <Routines
        sdk={sdk}
        conversation={key}
        data={data}
        tasks={tasks}
        inspect={inspect}
        refresh={client.refresh}
        controlledOpen={routinesOpen}
        onControlledClose={() => setRoutinesOpen(false)}
        hideTrigger
      />
    )}

    {editor && data && (editor === 'search'
      ? <Modal title={search} close={() => edit(undefined)}>
        <div className="bot-stack bot-manage">
          <label className="bot-row bot-search">
            <Search size={15} />
            <input type="search" autoFocus placeholder={bt('bot.workspace.searchPlaceholder')}
              value={query} onChange={event => setQuery(event.target.value)}
              onKeyDown={event => {
                if (event.key === 'Enter' && !isImeComposing(event) && matches[0]) select(matches[0].key);
              }} />
          </label>
          {!matches.length && <div className="bot-empty">{bt('bot.workspace.noMatchingConversations')}</div>}
          {matches.map(item => <button className="bot-entry bot-row" key={item.key} onClick={() => select(item.key)}>
            <Avatar bot={item.bot} group={!!item.room} />
            <strong className="bot-cut">{item.bot?.name ?? item.room?.name}</strong>
            <span className="bot-cut">{item.bot?.role || item.bot?.description}</span>
            <ChevronRight size={14} />
          </button>)}
        </div>
      </Modal>
      : editor === 'manage'
      ? <Modal title={manage} close={() => edit(undefined)}>
        <div className="bot-stack bot-manage">
          <div className="bot-row">
            <button className="btn" onClick={() => createBot()}><Plus size={14} />{create}</button>
            <button className="btn" onClick={() => createRoom()} disabled={!data.bots.some(b => !b.disabled && !b.archived)}>
              <Users size={15} />{bt('bot.workspace.newGroup')}
            </button>
          </div>
          {[...data.bots, ...data.rooms].map(item => <button className="bot-entry bot-row"
            key={item.id} onClick={() => edit(item)}>
            <Avatar bot={'role' in item ? item : undefined} group={'members' in item} />
            <strong className="bot-cut">{item.name}</strong>
            {'disabled' in item && !item.archived && !item.disabled && <span className="pill">
              {item.autonomous ? bt('bot.permissions.autonomousMode') : bt('bot.workspace.customPermissions')}
            </span>}
            {item.archived && <span className="pill">{bt('bot.workspace.archived')}</span>}
            {'disabled' in item && item.disabled && <span className="pill">{bt('bot.workspace.disabled')}</span>}
            <ChevronRight size={15} />
          </button>)}
        </div>
      </Modal>
      : 'host_id' in editor
        ? <RoomEditor initial={editor} bots={data.bots} client={client} select={select} close={() => edit(undefined)} />
        : <BotEditor initial={editor} bots={data.bots} client={client} key={editor.id}
          initialSection={section}
          select={next => {
            if ((section !== 'model' && section !== 'permissions') || next !== 'bot:' + editor.id) return select(next);
            // A member's context window may be edited from a group conversation.
            // Do not switch into that Bot's private chat on save.
            edit(undefined);
            setSection(undefined);
            client.setError('');
          }}
          onSelectOnce={key === 'bot:' + editor.id && canChooseOnce ? (root: string) => {
            setOnce({ scope: key, root });
            edit(undefined);
            setSection(undefined);
            requestAnimationFrame(() => input.current?.focus({ preventScroll: true }));
          } : undefined}
          recommendations={suggestions.get(editor.id)}
          remember={(id, list) => setSuggestions(previous => {
            const next = new Map(previous);
            if (list.length) next.set(id, list);
            else next.delete(id);
            return next;
          })}
          close={() => { setSection(undefined); edit(undefined); }} />)}
  </div></ActionSessions>;
}
