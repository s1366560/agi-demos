import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeft, BellOff, Bot, ChevronRight, CircleAlert, CloudOff, PanelRight, Plug, Search,
  Plus, Settings2, Users, X,
} from 'lucide-react';

import { ResizeHandle } from '@/host/layout/ResizeHandle';
import { useI18n } from '@/i18n/localeRuntime';
import { BotSettings } from './FailureNotice';
import { Conversation } from './Conversation';
import { BotEditor, RoomEditor } from './Editors';
import { Inspector, type InspectorMode } from './Inspector';
import { Avatar, Modal, useCopy } from './shared';
import { useOutbox } from './useOutbox';
import { draftBot, isActive, useBotClient } from './client';
import './workspace.css';

import type { BotDefinition } from '@/generated/BotDefinition';
import type { BotRoom } from '@/generated/BotRoom';
import type { BotTask } from '@/generated/BotTask';
import type { ClientPluginViewProps } from '@/host/PluginUiSdk';

type Editor = BotDefinition | BotRoom | 'manage' | 'search';

type WorkspaceProps = {
  sdk: ClientPluginViewProps['sdk'];
  host: Pick<ClientPluginViewProps['host'], 'onCloseView'> & Partial<Pick<ClientPluginViewProps['host'],'onOpenSettings'>>;
};

export default function BotWorkspace({ sdk, host }: WorkspaceProps) {
  const owner = sdk.auth.getPrincipal();
  return <BotSettings.Provider value={host.onOpenSettings}><Workspace key={JSON.stringify([owner?.tenant_id, owner?.user_id])} sdk={sdk} host={host} /></BotSettings.Provider>;
}

function Workspace({ sdk, host }: WorkspaceProps) {
  const copy = useCopy();
  const { t } = useI18n();
  const client = useBotClient(sdk);
  const { data, control } = client;
  const [selected, setSelected] = useState('');
  const [editor, edit] = useState<Editor>();
  const [access, setAccess] = useState(false);
  // Suggestions belong to the current user and never grant a connection.
  const [suggestions, setSuggestions] = useState(() => new Map<string, string[]>());
  const [mode, setMode] = useState<InspectorMode>('activity');
  const [detail, setDetail] = useState('');
  const [guide, setGuide] = useState(() => window.innerWidth >= 900);
  const [width, setWidth] = useState(334);
  const [query, setQuery] = useState('');
  const [exchangeId, exchange] = useState('');
  const [narrow, setNarrow] = useState(() => window.innerWidth < 900);
  const input = useRef<HTMLTextAreaElement>(null);
  const entries = useMemo(() => [
    ...data?.bots.filter(b => !b.archived).map(b => ({ key: 'bot:' + b.id, bot: b, room: undefined })) ?? [],
    ...data?.rooms.filter(r => !r.archived).map(r => ({ key: 'room:' + r.id, room: r, bot: undefined })) ?? [],
  ], [data]);
  const entry = entries.find(item => item.key === selected) ?? entries[0];
  const key = entry?.key ?? '';
  const room = entry?.room;
  const bot = entry?.bot ?? data?.bots.find(item => item.id === room?.host_id);
  const members = data?.bots.filter(b => !b.archived && !b.disabled && room?.members.includes(b.id)) ?? [];
  const messages = useMemo(() => data?.messages.filter(e => e.conversation_id === key) ?? [], [data?.messages, key]);
  const tasks = useMemo(() => data?.tasks.filter(t => t.conversation_id === key)
    .sort((a, b) => b.created_at - a.created_at) ?? [], [data, key]);
  const outbox = useOutbox(client, key, data?.messages);
  const name = room?.name ?? bot?.name;
  const pending = tasks.filter(task => task.state === 'waiting_approval').length;

  const running = tasks.some(task => isActive(task) && !task.control);
  useEffect(() => {
    const resize = () => setNarrow(window.innerWidth < 900);
    window.addEventListener('resize', resize);
    return () => window.removeEventListener('resize', resize);
  }, []);

  function select(next: string) {
    edit(undefined);
    setAccess(false);
    setSelected(next);
    exchange('');
    setDetail('');
    setMode('activity');
    client.setError('');
    if (window.innerWidth < 900) setGuide(false);
  }
  function reply(task: BotTask) {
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
    if (entry?.bot) { setAccess(true); edit(entry.bot); }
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
  return <div className={'bot-app' + (guide && key ? ' bot-guide-open' : '')}
    style={{ '--bot-width': width + 'px' } as React.CSSProperties}>
    <nav className="bot-rail" inert={narrow && guide && !!key} aria-label={manage}>
      <button className="btn ghost icon-only" title={back} aria-label={back} onClick={host.onCloseView}><ArrowLeft size={18} /></button>
      <button className="btn ghost icon-only" aria-label={search} title={search} disabled={!entries.length}
        onClick={() => { setQuery(''); edit('search'); }}><Search size={17} /></button>
      <div className="bot-rail-scroll">
        {entries.map(item => {
          const target = item.bot ?? item.room;
          const warning = data?.tasks.some(x => x.conversation_id === item.key &&
            !x.tracking_stopped && ['waiting_input', 'waiting_approval', 'unknown'].includes(x.state));
          return <button key={item.key} className="bot-switch" aria-current={item.key === key}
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
      {entry?.bot && <button className="btn ghost icon-only" aria-label={connections} title={connections}
        onClick={openConnections}><Plug size={17} /></button>}
      <button className="btn ghost icon-only" aria-label={manage} title={manage}
        onClick={() => edit('manage')} disabled={!data}><Settings2 size={17} /></button>
    </nav>

    <main className="bot-main" inert={narrow && guide && !!key && !exchangeId}>
      <header className="bot-top bot-row">
        <div className="bot-row">
          <strong className="bot-cut">{name || copy('我的 Bot', 'My Bots')}</strong>
          {bot?.muted && <span className="bot-muted" title={copy('通知已静音', 'Notifications muted')}><BellOff size={14} /></span>}
          {running && <i className="status-dot ok" aria-label={copy('任务进行中', 'Work in progress')} />}
          {room && <span className="pill"><Users size={13} />{members.length}</span>}
        </div>
        {key && <div className="bot-row">
          {pending > 0 && <button className="btn sm" onClick={() => inspect(tasks.find(x => x.state === 'waiting_approval')!)}>
            <CircleAlert size={14} /> {pending} {copy('待审批', 'pending')}
          </button>}
          <button className="btn ghost icon-only" aria-label={settings} title={settings}
            onClick={() => edit(room ?? bot)}><Settings2 size={16} /></button>
          <button className="btn ghost icon-only" title={details} aria-label={details}
            aria-expanded={guide} onClick={() => setGuide(!guide)}><PanelRight size={16} /></button>
        </div>}
      </header>
      {client.offline && <div role="alert" className="bot-banner">
        <CloudOff size={17} /><span>{
          client.offline === 'auth' ? copy('请重新登录以恢复同步。','Sign in again to resume sync.')
          : client.offline === 'permission' ? copy('无权访问此 Bot。','Access to this Bot is denied.')
          : client.offline === 'rate' ? copy('请求过于频繁，请稍后重试。','Too many requests. Try again later.')
          : client.offline === 'reconnecting' ? copy('连接中断，正在重连。','Connection lost. Reconnecting.')
          : client.offline === 'service' ? copy('服务暂时不可用，显示上次同步的数据。','Service unavailable. Showing the last synced data.')
          : copy('无法同步，请检查连接。','Unable to sync. Check your connection.')}</span>
        <button className="btn sm" onClick={() => void client.refresh(true)}>{copy('重试', 'Retry')}</button>
      </div>}
      {client.error && <div role="alert" className="bot-banner">
        <CircleAlert size={17} /><span>{client.error}</span>
        <button className="btn ghost icon-only" aria-label={t('common.dismiss')} onClick={() => client.setError('')}><X size={16} /></button>
      </div>}
      {!data ? <p className="bot-empty">{copy('正在同步…', 'Syncing…')}</p>
        : !key ? <div className="bot-welcome">
          <div className="bot-mark"><Bot size={30} /></div>
          <h1>{copy('创建你的第一位助手', 'Create your first Bot')}</h1>
          <p>{copy('为它设定职责、选择模型，按需绑定工作区。', 'Set a role, choose a model and optionally select a workspace.')}</p>
          <button className="btn primary" onClick={() => edit(draftBot())}><Plus size={16} />{create}</button>
          {data.bots.length > 0 && <button className="btn ghost" onClick={() => edit('manage')}>{manage}</button>}
        </div>
        : <Conversation key={key} conversation={key} bot={bot} data={data} client={client}
            tasks={tasks} messages={messages} room={room} members={members} connections={openConnections} edit={() => edit(room ?? bot)}
            inspect={inspect} reply={reply} input={input} outbox={outbox} foreground={!editor && !(narrow && guide)}
            exchangeId={exchangeId} exchange={exchange}
            library={() => { setMode('library'); setDetail(''); setGuide(true); }} />}
    </main>

    {guide && key && data && <aside className="bot-inspector">
      <ResizeHandle side="right" label={copy('调整详情栏宽度', 'Resize details')}
        onDragDelta={dx => setWidth(w => Math.min(Math.round(window.innerWidth * 0.48), Math.max(300, w + dx)))} />
      <Inspector key={key} sdk={sdk} conversation={key} client={client} exchange={exchange} data={data} tasks={tasks} messages={messages} bot={bot} room={room} members={members}
        mode={mode} change={next => { setMode(next); setDetail(''); }} control={control}
        edit={() => edit(room ?? bot)} close={() => setGuide(false)}
        detail={detail} setDetail={setDetail} reply={reply} />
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
            {item.archived && <span className="pill">{copy('已归档', 'Archived')}</span>}
            {'disabled' in item && item.disabled && <span className="pill">{copy('已停用', 'Disabled')}</span>}
            <ChevronRight size={15} />
          </button>)}
        </div>
      </Modal>
      : 'host_id' in editor
        ? <RoomEditor initial={editor} bots={data.bots} client={client} select={select} close={() => edit(undefined)} />
        : <BotEditor initial={editor} bots={data.bots} client={client} select={select} access={access}
          recommendations={suggestions.get(editor.id)}
          remember={(id, list) => setSuggestions(previous => {
            const next = new Map(previous);
            if (list.length) next.set(id, list);
            else next.delete(id);
            return next;
          })}
          close={() => { setAccess(false); edit(undefined); }} />)}
  </div>;
}
