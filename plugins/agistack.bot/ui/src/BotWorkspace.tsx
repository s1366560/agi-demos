import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ArrowLeft, Bot, PanelLeftOpen, Plus, Sparkles } from 'lucide-react';

import './ui/tokens.css';
import './ui/DynamicIsland.css';
import './ui/DeepView.css';
import './TeamSidebar.css';
import './workspace.css';
import './TaskCenter.css';
import './InboxView.css';
import './DetailsDrawer.css';
import './MemorySide.css';
import './TeamConsole.css';

import { ResizeHandle } from '@agistack/ui-primitives';
import { FolderPicker } from './WorkspaceFolder';
import type { BotTarget } from './botNotices';
import { BotSettings } from './FailureNotice';
import { CommandPalette } from './CommandPalette';
import { Conversation } from './Conversation';
import { DetailsDrawer, type DetailsDrawerMode } from './DetailsDrawer';
import { BotEditor, RoomEditor, type BotSection as BotEditorSection } from './Editors';
import { HeaderIsland } from './HeaderIsland';
import { InboxView } from './InboxView';
import { useBotI18n } from './i18n';
import { Inspector, type InspectorMode } from './Inspector';
import { MemoryModal } from './MemoryModal';
import { Routines } from './Routines';
import { executeSidebarContextAction, hasActiveModal } from './sidebarActions';
import { TeamConsole, type TeamConsoleTab } from './TeamConsole';
import { TeamSidebar } from './TeamSidebar';
import {
  SIDEBAR_RAIL_WIDTH, clampSidebarWidth,
  readStoredSidebarState, writeStoredSidebarState,
  type SidebarContextAction, type SidebarMode,
} from './sidebarModel';
import { isImeComposing } from './ui/motion';
import { useOutbox } from './useOutbox';
import { ActionSessions } from './ActionSessions';
import type { ExchangeTarget } from './Exchange';
import type { Bookmarks, Location } from './timeline';
import { groupRequests } from './requests';
import { draftBot, errorText, memberMentions, useBotClient } from './client';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSectionCommand } from '@agistack/bot-contracts/generated/BotSectionCommand';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

type Editor = BotDefinition | BotRoom;

type WorkspaceProps = {
  visible?:boolean;
  pickWorkspace?: () => Promise<string | null>;
  sdk: ClientPluginViewProps['sdk'];
  host: Pick<ClientPluginViewProps['host'], 'onCloseView'> & Partial<Pick<ClientPluginViewProps['host'], 'onOpenSettings' | 'notificationButton'>>;
};

export default function BotWorkspace({ sdk, host, pickWorkspace, visible }: WorkspaceProps) {
  const owner = sdk.auth.getPrincipal();
  return <FolderPicker.Provider value={pickWorkspace}>
    <BotSettings.Provider value={host.onOpenSettings}>
      <Workspace visible={visible} key={JSON.stringify([sdk.pluginId, owner?.tenant_id, owner?.project_id, owner?.user_id])} sdk={sdk} host={host} />
    </BotSettings.Provider>
  </FolderPicker.Provider>;
}

function Workspace({ sdk, host, visible = true }: WorkspaceProps) {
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
  const [consoleTab, setConsoleTab] = useState<TeamConsoleTab | null>(null);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [exchangeTarget, setExchange] = useState<ExchangeTarget>();
  const forward = useRef<ExchangeTarget | undefined>(undefined);
  const [jump, setJump] = useState<Location>();
  const [bookmarks] = useState<Bookmarks>(() => new Map());
  const opener = useRef<HTMLElement | undefined>(undefined);
  const [section, setSection] = useState<BotEditorSection>();
  useEffect(() => {
    if (client.offline === 'auth' || client.offline === 'permission') {
      edit(undefined);
      setConsoleTab(null);
      setPaletteOpen(false);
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
    !item.disabled && !item.archived && !item.private && item.id !== bot?.id && (bot?.autonomous || bot?.targets.includes('bot:' + item.id))) ?? [];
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
  function jumpToSearchHit(conversationId: string, seq: number, messageId?: string) {
    if (!openSource(conversationId)) return;
    opener.current = undefined;
    setExchange(undefined);
    setJump({ seq, ...(messageId ? { messageId } : {}) });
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

  const shortcutStateRef = useRef({
    hasData: false,
    blocked: false,
  });
  shortcutStateRef.current = {
    hasData: Boolean(data),
    blocked: Boolean(editor || consoleTab || paletteOpen || memoryOpen || routinesOpen),
  };

  useEffect(() => {
    function onGlobalKeyDown(event: KeyboardEvent) {
      const { hasData, blocked } = shortcutStateRef.current;
      if (
        (event.metaKey || event.ctrlKey)
        && !event.altKey
        && event.key.toLowerCase() === 'k'
        && !event.defaultPrevented
        && !isImeComposing(event)
        && hasData
        && !blocked
        && !hasActiveModal(event.target)
      ) {
        event.preventDefault();
        setPaletteOpen(true);
      }
    }
    window.addEventListener('keydown', onGlobalKeyDown);
    return () => window.removeEventListener('keydown', onGlobalKeyDown);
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
    setConsoleTab(null);
    setPaletteOpen(false);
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
  async function handleGoalCommand(args?: string): Promise<boolean> {
    if (!room) return false;
    const hasActiveAdmin = Boolean(
      room.host_id &&
      room.members.includes(room.host_id) &&
      data?.bots.some(b => b.id === room.host_id && !b.archived && !b.disabled && !b.private),
    );
    if (!hasActiveAdmin) return false;
    const trimmed = args?.trim();
    if (trimmed) {
      try {
        client.setError('');
        const drafted = await client.mutateRoomGoal({
          room_id: room.id,
          action: 'draft',
          title: trimmed.slice(0, 120),
          objective: trimmed,
        });
        setMode('details');
        setDetail('');
        setGuide(true);
        if (drafted) setShowGoalSeq(n => n + 1);
        return true;
      } catch (e) {
        client.setError(errorText(e, client.getLocale()));
        return false;
      }
    }
    setMode('details');
    setDetail('');
    setGuide(true);
    if (room.goal) setShowGoalSeq(n => n + 1);
    return true;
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
    notices.visible(!visible || center || editor || consoleTab || paletteOpen || exchangeTarget ? '' : key);
  }, [notices, key, center, editor, consoleTab, paletteOpen, exchangeTarget, visible]);
  useEffect(() => {
    if (client.offline) notices.sync(true, ['auth', 'permission'].includes(client.offline));
    else if (data) {
      notices.sync(false);
      notices.snapshot(data);
    }
  }, [notices, data, client.offline]);
  useEffect(() => {
    if (!visible || editor || consoleTab || paletteOpen) return;
    const shown = center ? data?.tasks.find(task => task.task_id === centerDetail)
      : guide && tasks.find(task => task.task_id === detail);
    if (shown) notices.viewed(shown.conversation_id, shown.task_id);
  }, [notices, visible, editor, consoleTab, paletteOpen, center, centerDetail, data, guide, detail, tasks]);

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
    const hostId = members.find(b => !b.private)?.id ?? data?.bots.find(b => !b.disabled && !b.archived && !b.private)?.id ?? '';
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
    await executeSidebarContextAction({ action, data, client, onEdit: item => edit(item) });
  }

  const create = bt('bot.workspace.createBot');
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

  return <ActionSessions tasks={data?.tasks}><div className={'bot-app' + (side ? ' bot-guide-open' : '') + (sidebar.mode === 'collapsed' ? ' bot-sidebar-collapsed' : '')}
    data-sidebar-mode={sidebar.mode}
    onKeyDown={event => {
      if (center || editor || consoleTab || paletteOpen || exchangeTarget || event.defaultPrevented || isImeComposing(event) ||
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
      onOpenSearch={() => setPaletteOpen(true)}
      onOpenConsole={() => setConsoleTab('overview')}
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
            onOpenConversation={openSource}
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
            groups={allGroups} jumpToMessage={jumpToMessage} close={() => setCenter(false)} edit={() => setConsoleTab('overview')}
            exchange={target => {
              const item = data.tasks.find(t => t.task_id === target?.taskId);
              if (item && openSource(item.conversation_id)) exchange(target);
            }} />
        </section>
        : selected && !key ? <div className="bot-welcome">
          <p role="status">{bt('bot.workspace.conversationUnavailable')}</p>
          <button className="btn sm" onClick={() => setConsoleTab('overview')}>{manage}</button>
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
                <button type="button" className="btn ghost" onClick={() => setConsoleTab('overview')}>{manage}</button>
              </>
            )}
          </div>
        </div>
        : <Conversation key={key} conversation={key} bot={bot} data={data} client={client}
            tasks={tasks} messages={messages} room={room} authorized={authorized} mentions={mentions}
            connections={openConnections} edit={() => edit(room ?? bot)}
            inspect={inspect} reply={reply} input={input} outbox={outbox} foreground={visible && !editor && !consoleTab && !paletteOpen && !memoryOpen && !(narrow && guide)}
            exchangeTarget={exchangeTarget} exchange={exchange} select={select} settings={openContextSettings}
            bookmarks={bookmarks} jump={jump} workspace={openWorkspace}
            workspaceOnce={once?.scope === key ? once.root : undefined} clearOnce={() => setOnce(undefined)}
            onGoalCommand={handleGoalCommand}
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

    {consoleTab && data && (
      <TeamConsole
        open
        sdk={sdk}
        data={data}
        client={client}
        initialTab={consoleTab}
        onSelectConversation={select}
        onEditBot={item => { setConsoleTab(null); edit(item); }}
        onEditRoom={item => { setConsoleTab(null); edit(item); }}
        onCreateBot={sectionId => { setConsoleTab(null); createBot(sectionId); }}
        onCreateRoom={sectionId => { setConsoleTab(null); createRoom(sectionId); }}
        onOpenRoutines={conversationKey => {
          if (!entries.some(item => item.key === conversationKey)) return false;
          select(conversationKey);
          setConsoleTab(null);
          setRoutinesOpen(true);
          return true;
        }}
        onClose={() => setConsoleTab(null)}
      />
    )}

    {data && (
      <CommandPalette
        open={paletteOpen}
        data={data}
        client={client}
        onSelectConversation={select}
        onOpenConsole={tab => setConsoleTab(tab ?? 'overview')}
        onJumpMessage={jumpToSearchHit}
        onClose={() => setPaletteOpen(false)}
      />
    )}

    {editor && data && ('host_id' in editor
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
