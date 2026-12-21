import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeft, BellOff, Bot, ChevronRight, CircleAlert, CloudOff, PanelRight, Plug, Search,
  ListChecks, Plus, Settings2, Users, X,
} from 'lucide-react';

import { FolderPicker } from './WorkspaceFolder';
import { ResizeHandle } from '@agistack/ui-primitives';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { BotTarget } from './botNotices';
import { BotSettings } from './FailureNotice';
import { Conversation } from './Conversation';
import { BotEditor, RoomEditor, type BotSection } from './Editors';
import { Inspector, type InspectorMode } from './Inspector';
import { Avatar, Modal, useCopy } from './shared';
import { useOutbox } from './useOutbox';
import { ActionSessions } from './ActionSessions';
import type { ExchangeTarget } from './Exchange';
import type { Bookmarks, Location } from './timeline';
import { groupRequests } from './requests';
import { draftBot, memberMentions, useBotClient } from './client';
import './workspace.css';
import './TaskCenter.css';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

type Editor = BotDefinition | BotRoom | 'manage' | 'search';

type WorkspaceProps = {
  pickWorkspace?: () => Promise<string | null>;
  sdk: ClientPluginViewProps['sdk'];
  host: Pick<ClientPluginViewProps['host'], 'onCloseView'> & Partial<Pick<ClientPluginViewProps['host'],'onOpenSettings' | 'notificationButton'>>;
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
  const copy = useCopy();
  const { t } = useI18n();
  const client = useBotClient(sdk);
  const { data, control, notices } = client;
  const [selected, setSelected] = useState('');
  const [center, setCenter] = useState(false);
  const [centerMode, setCenterMode] = useState<InspectorMode>('activity');
  const [centerDetail, setCenterDetail] = useState('');
  const centerTitle = copy('任务中心', 'Task center');
  const allGroups = useMemo(() => groupRequests(data?.tasks ?? []), [data?.tasks]);
  const affectedSources = useMemo(() => new Set(allGroups.filter(g => g.attention).map(g => g.root.conversation_id)), [allGroups]);
  const needingAttention = allGroups.filter(g => g.attention).length;
  const [editor, edit] = useState<Editor>();
  // Suggestions belong to the current user and never grant a connection.
  const [suggestions, setSuggestions] = useState(() => new Map<string, string[]>());
  const [mode, setMode] = useState<InspectorMode>('activity');
  const [detail, setDetail] = useState('');
  const [guide, setGuide] = useState(() => window.innerWidth >= 900);
  const [width, setWidth] = useState(334);
  const [query, setQuery] = useState('');
  const [exchangeTarget, setExchange] = useState<ExchangeTarget>();
  const forward = useRef<ExchangeTarget | undefined>(undefined);
  const [jump, setJump] = useState<Location>();
  const [bookmarks] = useState<Bookmarks>(() => new Map());
  const opener = useRef<HTMLElement | undefined>(undefined);
  const [section, setSection] = useState<BotSection>();
  useEffect(() => {
    if (client.offline === 'auth' || client.offline === 'permission') {
      edit(undefined);
      setSection(undefined);
      setOnce(undefined);
      setSuggestions(new Map());
    }
  }, [client.offline]);
  const [once, setOnce] = useState<{scope:string; root:string}>();
  const [narrow, setNarrow] = useState(() => window.innerWidth < 900);
  const input = useRef<HTMLTextAreaElement>(null);
  const inspector = useRef<HTMLElement>(null);
  const returnFocus = useRef<HTMLElement>(null);
  const entries = useMemo(() => [
    ...data?.bots.filter(b => !b.archived).map(b => ({ key: 'bot:' + b.id, bot: b, room: undefined })) ?? [],
    ...data?.rooms.filter(r => !r.archived).map(r => ({ key: 'room:' + r.id, room: r, bot: undefined })) ?? [],
  ], [data]);
  // A stale deep link must never open (or acknowledge reads in) another chat.
  const entry = selected ? entries.find(item => item.key === selected) : entries[0];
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
  const name = room?.name ?? bot?.name;
  const groups = useMemo(() => groupRequests(tasks), [tasks]);
  const pending = tasks.filter(task => task.state === 'waiting_approval');
  const affected = new Set(pending.map(task => task.root_task_id)).size;
  const opened = useRef(false);
  useLayoutEffect(() => {
    if (!key || opened.current || !input.current) return;
    opened.current = true;
    if (document.activeElement === document.body) input.current.focus({preventScroll:true});
  }, [key]);
  const running = groups.some(group => group.active && !group.attention);
  useLayoutEffect(() => {
    if (!center && narrow && guide && key) inspector.current?.focus({preventScroll:true});
  },[narrow, guide, key, center]);
  function closeInspector() {
    setGuide(false);
    const target = returnFocus.current;
    if (narrow) requestAnimationFrame(() => {
      if (target?.isConnected) target.focus({preventScroll:true});
      else input.current?.focus({preventScroll:true});
    });
  }
  useLayoutEffect(() => {
    if (!exchangeTarget && opener.current) {
      const target = opener.current;
      opener.current = undefined;
      if (target.isConnected) target.focus({preventScroll:true});
      else input.current?.focus({preventScroll:true});
    }
  }, [exchangeTarget]);
  function exchange(target?: ExchangeTarget) {
    // Restore the reader's bookmark on forward. Only a new receipt click
    // explicitly jumps to the original event.
    forward.current = !target && exchangeTarget
      ? {taskId:exchangeTarget.taskId, opener:exchangeTarget.opener} : undefined;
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
    setJump({taskId:task.parent_task_id && center ? task.root_task_id : task.task_id});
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
    const resize = () => setNarrow(window.innerWidth < 900);
    window.addEventListener('resize', resize);
    return () => window.removeEventListener('resize', resize);
  }, []);

  function select(next: string) {
    setCenter(false);
    forward.current = undefined;
    edit(undefined);
    setSelected(next);
    opener.current = undefined;
    setExchange(undefined);
    setJump(undefined);
    setSection(undefined);
    if (next !== key) setOnce(undefined);
    setDetail('');
    setMode('activity');
    client.setError('');
    if (window.innerWidth < 900) setGuide(false);
  }
  function openSource(source: string) {
    if (!entries.some(item => item.key === source)) {
      client.setError(copy('原对话已归档，请先在管理中恢复。', 'Restore the archived conversation in Manage first.'));
      return false;
    }
    select(source);
    return true;
  }
  const [pendingReply,setPendingReply] = useState<BotTask>();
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
  useLayoutEffect(() => notices.mount(notice => target.current(notice)),[notices]);
  useEffect(() => {
    notices.visible(center || editor || exchangeTarget ? '' : key);
  }, [notices, key, center, editor, exchangeTarget]);
  useEffect(() => {
    if (client.offline) notices.sync(true,['auth','permission'].includes(client.offline));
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
  function createRoom() {
    const hostId = members[0]?.id ?? data?.bots.find(b => !b.disabled && !b.archived)?.id ?? '';
    edit({ id: '', name: '', host_id: hostId, members: hostId ? [hostId] : [], archived: false, version: 0 });
  }
  function openConnections() {
    if (entry?.bot) { setSection('connections'); edit(entry.bot); }
  }
  const connections = copy('连接', 'Connections');
  const create = copy('新建 Bot', 'Create Bot');
  const search = copy('搜索 Bot 和群组', 'Search Bots and groups');
  const matches = entries.filter(({ bot, room }) => [bot?.name, bot?.description, bot?.role, room?.name]
    .join(' ').toLocaleLowerCase().includes(query.toLocaleLowerCase().trim()));
  const manage = copy('管理 Bot 和群组', 'Manage Bots and groups');
  const back = copy('返回工作台', 'Back to workbench');
  const settings = room ? copy('群组设置', 'Group settings') : copy('Bot 设置', 'Bot settings');
  const details = copy('查看动态、任务和资料库', 'Show activity, tasks and library');
  const side = !center && guide && !!key;
  return <ActionSessions tasks={data?.tasks}><div className={'bot-app' + (side ? ' bot-guide-open' : '')}
    onKeyDown={event => {
      if (center || editor || exchangeTarget || event.defaultPrevented || event.nativeEvent.isComposing ||
          (narrow && guide) || !forward.current || (event.target as HTMLElement).closest('input,textarea,[contenteditable]')) return;
      const next = (event.altKey && event.key === 'ArrowRight') || (event.metaKey && event.key === ']');
      if (!next || !tasks.some(task => task.task_id === forward.current?.taskId)) return;
      event.preventDefault();
      exchange(forward.current);
    }}
    style={{ '--bot-width': width + 'px' } as React.CSSProperties}>
    <nav className="bot-rail" inert={narrow && side} aria-label={manage}>
      <button className="btn ghost icon-only" title={back} aria-label={back} onClick={host.onCloseView}><ArrowLeft size={18} /></button>
      <button className="btn ghost icon-only" aria-label={search} title={search} disabled={!entries.length}
        onClick={() => { setQuery(''); edit('search'); }}><Search size={17} /></button>
      <button className="bot-switch bot-center-switch" aria-label={centerTitle} title={centerTitle} aria-current={center}
        onClick={() => { setCenter(true); setCenterDetail(''); setExchange(undefined); }}>
        <span className="bot-avatar"><ListChecks size={19}/></span>
        <span>{centerTitle}</span>
        {!!needingAttention && <span className="count-badge">{needingAttention}</span>}
      </button>
      <div className="bot-rail-scroll">
        {entries.map(item => {
          const target = item.bot ?? item.room;
          const warning = affectedSources.has(item.key);
          return <button key={item.key} className="bot-switch" aria-current={!center && item.key === key}
            title={target.name} aria-label={target.name} onClick={() => select(item.key)}>
            <Avatar bot={item.bot} group={!!item.room} />
            <span className="bot-cut">{target.name}</span>
            {warning && <i className="status-dot warn" aria-label={copy('待处理', 'Needs attention')} />}
          </button>;
        })}
      </div>
      <button className="btn icon-only" onClick={() => edit(draftBot())} title={create} aria-label={create} disabled={!data}>
        <Plus size={18} />
      </button>
      {!center && entry?.bot && <button className="btn ghost icon-only" aria-label={connections} title={connections}
        onClick={openConnections}><Plug size={17} /></button>}
      <button className="btn ghost icon-only" aria-label={manage} title={manage}
        onClick={() => edit('manage')} disabled={!data}><Settings2 size={17} /></button>
    </nav>

    <main className="bot-main" inert={narrow && side}
      onFocusCapture={event => { returnFocus.current = event.target; }}>
      {!center && <header className="bot-top bot-row">
        <div className="bot-row">
          <strong className="bot-cut">{name || copy('我的 Bot', 'My Bots')}</strong>
          {bot?.muted && <span className="bot-muted" title={copy('通知已静音', 'Notifications muted')}><BellOff size={14} /></span>}
          {running && <i className="status-dot ok" aria-label={copy('任务进行中', 'Work in progress')} />}
          {room ? <span className="pill"><Users size={13} aria-hidden="true" />
            {copy(`群聊 · ${members.length} 名成员`, `Group · ${members.length} ${members.length === 1 ? 'member' : 'members'}`)}
          </span> : bot && <span className="pill">{copy('私聊', 'Direct chat')}</span>}
        </div>
        <div className="bot-row">
          {host.notificationButton}
          {key && <>
            {pending.length > 0 && <button className="btn sm" onClick={() => {
              const index = pending.findIndex(task => guide && task.task_id === detail);
              inspect(pending[(index + 1) % pending.length]);
            }}>
              <CircleAlert size={14} /> {copy(`${pending.length} 待审批 · ${affected} 个请求`,
                `${pending.length} pending · ${affected} ${affected === 1 ? 'request' : 'requests'}`)}
            </button>}
            <button className="btn ghost icon-only" aria-label={settings} title={settings}
              onClick={() => edit(room ?? bot)}><Settings2 size={16} /></button>
            <button className="btn ghost icon-only" title={details} aria-label={details}
              aria-expanded={guide} onClick={() => setGuide(!guide)}><PanelRight size={16} /></button>
          </>}
        </div>
      </header>}
      {client.syncing && !client.offline && <div role="status" className="bot-banner">{copy('正在同步消息和任务…','Syncing messages and tasks…')}</div>}
      {client.offline && <div role={data ? 'status' : 'alert'} className="bot-banner">
        <CloudOff size={17} /><span>{
          client.offline === 'auth' ? copy('请重新登录以恢复同步。','Sign in again to resume sync.')
          : client.offline === 'permission' ? copy('无权访问此 Bot。','Access to this Bot is denied.')
          : client.offline === 'rate' ? copy('请求过于频繁，请稍后重试。','Too many requests. Try again later.')
          : client.offline === 'reconnecting' ? copy('连接中断，正在重连。','Connection lost. Reconnecting.')
          : client.offline === 'service' && data ? copy('服务暂时不可用，显示上次同步的数据。','Service unavailable. Showing the last synced data.')
          : copy('无法同步，请检查连接。','Unable to sync. Check your connection.')}</span>
        <button className="btn sm" onClick={() => void client.refresh(true)}>{copy('重试', 'Retry')}</button>
      </div>}
      {(client.unchecked > 0 || client.missing) && <div role="status" className="bot-banner">
        <CircleAlert size={16} /><span>{copy('未收到操作回执，请核对任务状态。','Control not acknowledged. Check task status.')}</span>
        {client.unchecked > 0
          ? <button type="button" className="btn sm" onClick={client.checkControls}>{copy('核对回执','Check receipts')}</button>
          : <button className="btn ghost icon-only" aria-label={t('common.dismiss')} onClick={() => client.setMissing(false)}><X size={16} /></button>}
      </div>}
      {client.error && <div role="alert" className="bot-banner">
        <CircleAlert size={17} /><span>{client.error}</span>
        <button className="btn ghost icon-only" aria-label={t('common.dismiss')} onClick={() => client.setError('')}><X size={16} /></button>
      </div>}
      {!data ? !client.offline && <p role="status" className="bot-empty">{copy('正在同步…', 'Syncing…')}</p>
        : center ? <section className="bot-center" aria-label={centerTitle}
          onKeyDown={e => {
            if (e.key === 'Escape' && centerDetail && !e.nativeEvent.isComposing && !e.defaultPrevented) {
              e.preventDefault();
              e.stopPropagation();
              setCenterDetail('');
            }
          }}>
          <header className="bot-center-head bot-row">
            <div><h1>{centerTitle}</h1><span>{copy('全部机器人', 'All Bots')} · {data.bots.filter(b => !b.archived).length}</span></div>
            <div className="bot-row">
              {host.notificationButton}
              {entry && <button className="btn ghost sm" onClick={() => setCenter(false)}>
                <ArrowLeft size={14}/>{copy('返回对话','Back to chat')}</button>}
            </div>
          </header>
          <Inspector center sdk={sdk} conversation="" client={client} data={data} tasks={data.tasks} messages={data.messages}
            members={[]} mode={centerMode} change={next => { setCenterMode(next); setCenterDetail(''); }}
            control={control} detail={centerDetail} setDetail={setCenterDetail} reply={reply} settings={openContextSettings}
            groups={allGroups} jumpToMessage={jumpToMessage} close={() => setCenter(false)} edit={() => edit('manage')}
            exchange={target => {
              const item = data.tasks.find(t => t.task_id === target?.taskId);
              if (item && openSource(item.conversation_id)) exchange(target);
            }}/>
        </section>
        : selected && !key ? <div className="bot-welcome">
          <p role="status">{copy('这条会话已不可用。','This conversation is no longer available.')}</p>
          <button className="btn sm" onClick={() => edit('manage')}>{manage}</button>
        </div>
        : !key ? <div className="bot-welcome">
          <div className="bot-mark"><Bot size={30} /></div>
          <h1>{copy('创建你的第一位助手', 'Create your first Bot')}</h1>
          <p>{copy('说明你希望它完成的工作。它会在客户端已授权的范围内选择工作区和工具。',
            'Describe the work you want done. Your Bot can choose from authorized workspaces and tools.')}</p>
          <button className="btn primary" onClick={() => edit(draftBot())}><Plus size={16} />{create}</button>
          {data.bots.length > 0 && <button className="btn ghost" onClick={() => edit('manage')}>{manage}</button>}
        </div>
        : <Conversation key={key} conversation={key} bot={bot} data={data} client={client}
            tasks={tasks} messages={messages} room={room} authorized={authorized} mentions={mentions}
            connections={openConnections} edit={() => edit(room ?? bot)}
            inspect={inspect} reply={reply} input={input} outbox={outbox} foreground={!editor && !(narrow && guide)}
            exchangeTarget={exchangeTarget} exchange={exchange} select={select} settings={openContextSettings}
            bookmarks={bookmarks} jump={jump} workspace={openWorkspace}
            workspaceOnce={once?.scope === key ? once.root : undefined} clearOnce={() => setOnce(undefined)}
            library={() => { setMode('library'); setDetail(''); setGuide(true); }} />}
    </main>

    {side && data && <aside ref={inspector} className="bot-inspector" tabIndex={-1}
      aria-label={details} onKeyDown={event => {
        if (event.key !== 'Escape' || event.defaultPrevented || event.nativeEvent.isComposing ||
            (event.target as HTMLElement).closest('dialog[open]')) return;
        event.preventDefault();
        event.stopPropagation();
        closeInspector();
      }}>
      <ResizeHandle side="right" label={copy('调整详情栏宽度', 'Resize details')}
        onDragDelta={dx => setWidth(w => Math.min(Math.round(window.innerWidth * 0.48), Math.max(300, w + dx)))} />
      <Inspector key={key} sdk={sdk} conversation={key} client={client} exchange={exchange} data={data} tasks={tasks} messages={messages} bot={bot} room={room} members={members}
        mode={mode} change={next => { setMode(next); setDetail(''); }} control={control}
        edit={() => edit(room ?? bot)} close={closeInspector}
        detail={detail} setDetail={setDetail} reply={reply} settings={openContextSettings} groups={groups} jumpToMessage={jumpToMessage}/>
    </aside>}

    {editor && data && (editor === 'search'
      ? <Modal title={search} close={() => edit(undefined)}>
        <div className="bot-stack bot-manage">
          <label className="bot-row bot-search">
            <Search size={15} />
            <input type="search" autoFocus placeholder={copy('按名称、角色或用途搜索', 'Find by name, role or purpose')}
              value={query} onChange={event => setQuery(event.target.value)}
              onKeyDown={event => {
                if (event.key === 'Enter' && !event.nativeEvent.isComposing && matches[0]) select(matches[0].key);
              }} />
          </label>
          {!matches.length && <div className="bot-empty">{copy('没有匹配的会话', 'No matching conversations')}</div>}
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
            <button className="btn" onClick={() => edit(draftBot())}><Plus size={14} />{create}</button>
            <button className="btn" onClick={createRoom} disabled={!data.bots.some(b => !b.disabled && !b.archived)}>
              <Users size={15} />{copy('新建群组', 'New group')}
            </button>
          </div>
          {[...data.bots, ...data.rooms].map(item => <button className="bot-entry bot-row"
            key={item.id} onClick={() => edit(item)}>
            <Avatar bot={'role' in item ? item : undefined} group={'members' in item} />
            <strong className="bot-cut">{item.name}</strong>
            {'disabled' in item && !item.archived && !item.disabled && <span className="pill">
              {item.autonomous ? copy('自主执行','Autonomous mode') : copy('自定义权限','Custom permissions')}
            </span>}
            {item.archived && <span className="pill">{copy('已归档', 'Archived')}</span>}
            {'disabled' in item && item.disabled && <span className="pill">{copy('已停用', 'Disabled')}</span>}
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
          onSelectOnce={key === 'bot:' + editor.id && canChooseOnce ? (root:string) => {
            setOnce({scope:key,root});
            edit(undefined);
            setSection(undefined);
            requestAnimationFrame(() => input.current?.focus({preventScroll:true}));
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
