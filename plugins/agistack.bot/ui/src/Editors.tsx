import { useEffect, useId, useRef, useState } from 'react';
import { Archive, ArrowLeft, ArrowRight, Check, Copy, FileUp, Plus, X } from 'lucide-react';

import { ModelSettings, useModelSummary } from './ModelSettings';
import { PrivateMemory } from './PrivateMemory';
import { Purpose } from './Purpose';
import { changedEndpoints, updateAccess } from './AcpAccess';
import { Permissions, PermissionSummary } from './Permissions';
import { Connections } from './Connections';
import { errorText, type BotClient } from './client';
import { Avatar, Modal, useCopy } from './shared';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';

interface EditorProps<T> {
  bots: BotDefinition[];
  initial: T;
  client: BotClient;
  select: (id: string) => void;
  close: () => void;
}

function toggle(list: string[], id: string) {
  return list.includes(id) ? list.filter(s => s !== id) : [...list, id];
}

export function RoomEditor({ initial, bots, select, close, client }: EditorProps<BotRoom>) {
  const copy = useCopy();
  const [value, setValue] = useState(initial);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const eligible = bots.filter(b => !b.disabled && !b.archived);
  const valid = eligible.some(b => b.id === value.host_id) && value.members.length <= 32 &&
    value.members.every(id => eligible.some(b => b.id === id));
  async function save(archived: boolean) {
    setSaving(true);
    try {
      const room = await client.saveRoom({ ...value, archived, name: value.name.trim() });
      select(room.archived ? '' : 'room:' + room.id);
    } catch (e) {
      setError(errorText(e));
      setSaving(false);
    }
  }
  const title = initial.id ? copy('群组设置', 'Group settings') : copy('新建群组', 'New group');
  return <Modal title={title} close={close}>
    <div className="bot-form bot-stack">
      <label>{copy('群组名称', 'Group name')}
        <input className="text-input" value={value.name} autoFocus maxLength={60}
          onChange={e => setValue({ ...value, name: e.target.value })} /></label>
      <label>{copy('主持 Bot', 'Coordinating Bot')}
        <select className="select-input" value={value.host_id}
          onChange={e => setValue({ ...value, host_id: e.target.value,
            members: [...new Set([...value.members, e.target.value])] })}>
          {!eligible.some(b => b.id === value.host_id) && <option value={value.host_id} disabled>{copy('请选择', 'Select')}</option>}
          {eligible.map(b => <option key={b.id} value={b.id}>{b.name}</option>)}
        </select></label>
      <p>{copy('主持 Bot 可在群内向成员委派工作，并负责验收和汇总。', 'The coordinator can delegate to group members, verify results and summarize the work.')}</p>
      <strong>{copy('群组成员', 'Members')} · {value.members.length} / 32</strong>
      {bots.filter(b => eligible.includes(b) || value.members.includes(b.id)).map(b =>
        <label key={b.id} className="bot-check">
          <input type="checkbox" checked={value.members.includes(b.id)} disabled={b.id === value.host_id}
            onChange={() => setValue({ ...value, members: toggle(value.members, b.id) })} />
          {b.name}{!eligible.includes(b) && copy('（已停用，请移除）', ' (unavailable, remove)')}</label>)}
    </div>
    {error && <div role="alert" className="bot-banner">{error}</div>}
    <footer className="bot-row">
      {initial.id && !initial.archived && <button className="btn ghost" disabled={!valid || saving} onClick={() => void save(true)}>
        <Archive size={15} />{copy('归档', 'Archive')}</button>}
      <button className="btn ghost" onClick={close}>{copy('取消', 'Cancel')}</button>
      <button className="btn primary" disabled={!value.name.trim() || !valid || saving} onClick={() => void save(false)}>
        {value.archived ? copy('恢复群组', 'Restore group') : copy('保存群组', 'Save group')}</button>
    </footer>
  </Modal>;
}

function Skills({ skills, update }: { skills: string[]; update: (skills: string[]) => void }) {
  const copy = useCopy();
  const [text, setText] = useState('');
  const [error, setError] = useState('');
  const fileInput = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState('');
  const [editing, setEditing] = useState<string>();
  async function read(file?: File) {
    if (!file) return;
    setError('');
    if (!/\.(md|txt)$/i.test(file.name) || file.size > 65536) {
      setError(copy('请选择小于等于 64 KB 的 .md 或 .txt 文件。', 'Choose a .md or .txt file up to 64 KB.'));
      return;
    }
    try {
      const source = await file.text();
      if (!source.trim() || source.includes('\0')) throw new Error();
      setText(source);
    } catch {
      setError(copy('文件不含可用文本。', 'Could not read text from this file.'));
    }
  }
  function add() {
    if (!text.trim()) return;
    update([...new Set([...skills.filter(item => item !== editing), text.trim()])]);
    setEditing(undefined);
    setText('');
  }
  return <div className="bot-stack">
    <div className="bot-row">
      <strong>{copy('技能指令', 'Skills')}</strong>
      <input type="file" accept=".md,.txt" hidden ref={fileInput}
        onChange={e => { void read(e.target.files?.[0]); e.target.value = ''; }} />
      <button className="btn sm" disabled={!!text.trim()} onClick={() => fileInput.current?.click()}>
        <FileUp size={13} />{copy('导入文本', 'Import text')}</button>
    </div>
    <p>{copy('导入本地 Markdown 或纯文本片段。请检查内容，点击添加后保存为指令。', 'Review local Markdown or text snippets before adding them as instructions.')}</p>
    {error && <p role="alert">{error}</p>}
    <div className="bot-row">
      <textarea className="text-area" aria-label={copy('技能指令', 'Skill instructions')}
        placeholder={copy('添加可复用的技能指令', 'Add reusable skill instructions')} rows={2}
        value={text} onChange={e => setText(e.target.value)} />
      <button className="btn" onClick={add} disabled={!text.trim()}><Plus size={14} />
        {editing ? copy('更新技能', 'Update skill') : copy('添加', 'Add')}</button>
      {editing && <button className="btn ghost sm" onClick={() => { setText(''); setEditing(undefined); }}>
        {copy('取消', 'Cancel')}</button>}
    </div>
    {!!skills.length && <input type="search" className="text-input" value={query} placeholder={copy('搜索技能', 'Search skills')}
      onChange={event => setQuery(event.target.value)} />}
    {skills.filter(s => s.toLocaleLowerCase().includes(query.toLocaleLowerCase())).map(s =>
      <div className="bot-row" key={s}>
        <button className="bot-entry bot-row" title={s} onClick={() => { setEditing(s); setText(s); }}>
          <span className="bot-cut">{s}</span>
        </button>
        <button className="btn ghost sm icon-only" aria-label={copy('移除技能', 'Remove skill')}
          onClick={() => {
            if (editing === s) { setEditing(undefined); setText(''); }
            update(skills.filter(t => t !== s));
          }}><X size={13} /></button>
      </div>)}
  </div>;
}

interface Fields {
  value: BotDefinition;
  patch: (next: Partial<BotDefinition>) => void;
}

function Review({ value, patch, catalog }: Fields & { catalog?: BotCapabilities }) {
  const copy = useCopy();
  const introductionHint = useId();
  const model = useModelSummary(value, catalog?.models);
  return <>
    <div className="bot-row"><Avatar bot={value} /><strong>{value.name}</strong></div>
    <p className="bot-text">{[value.role, model].filter(Boolean).join(' · ')}</p>
    {!value.id && <>
      <label className="bot-check">
        <input type="checkbox" aria-describedby={introductionHint} checked={value.introduce ?? true}
          onChange={e => patch({ introduce: e.target.checked })} />
        {copy('创建后介绍职责和可用能力', 'Introduce this Bot after creation')}
      </label>
      <p id={introductionHint}>{copy('首次介绍会参考用途、角色、行为指令和开场白，不读取长期记忆或技能正文。',
        'The introduction uses the purpose, role, behavior instructions and greeting. It excludes long-term memory and skill content.')}</p>
    </>}
    <label className="bot-check"><input type="checkbox" checked={!!value.muted}
      onChange={e => patch({ muted: e.target.checked })} />{copy('静音通知', 'Mute notifications')}</label>
    <p>{copy('静音后不再显示未读提醒。待审批的操作仍会单独提示。',
      'Muting hides unread notifications. Pending approvals still appear separately.')}</p>
    <strong>{copy('协作与上下文', 'Collaboration and context')}</strong>
    <div className="bot-fields">
      {([
        ['concurrency', copy('并发数', 'Parallel tasks'), 1, 8],
        ['max_depth', copy('委派深度', 'Delegation depth'), 1, 6],
        ['context_tokens', copy('上下文窗口（token）', 'Context window (tokens)'), 1024, 128000],
      ] as const).map(([key, label, min, max]) => <label key={key}>{label}
        <input className="text-input" type="number" value={value[key] || ''} min={min} max={max}
          onChange={e => patch({ [key]: Number(e.target.value) })}
          onBlur={() => patch({ [key]: Math.max(min, Math.min(max, Math.floor(value[key]))) })} />
      </label>)}
    </div>
    <small>{copy('上下文窗口决定模型每次能处理的内容量，实际大小以模型支持的范围为准。',
      'The context window applies to one request at a time, up to the model’s supported size.')}</small>
    <PermissionSummary value={value} root={catalog?.root} />
    {value.id && <>
      <label className="bot-check"><input type="checkbox" checked={value.disabled}
        onChange={e => patch({disabled: e.target.checked})} />{copy('停用 Bot', 'Disable Bot')}</label>
      <label className="bot-check"><input type="checkbox" checked={value.archived}
        onChange={e => patch({archived: e.target.checked})} />{copy('归档 Bot', 'Archive Bot')}</label>
      {(value.archived || value.disabled) && <p>{copy('保存后将取消该 Bot 的进行中任务。', 'Saving will cancel this Bot’s active tasks.')}</p>}
    </>}
  </>;
}

interface BotEditorProps extends EditorProps<BotDefinition> {
  initialStep?: number;
  onSelectOnce?: (root: string) => void;
  access?: boolean;
  recommendations?: string[];
  remember?: (id: string, suggestions: string[]) => void;
}

export function BotEditor({ initial, bots, client, close, select, access, recommendations, remember, initialStep, onSelectOnce }: BotEditorProps) {
  const copy = useCopy();
  const roleHint = useId();
  const instructionsHint = useId();
  const [value, setValue] = useState(initial);
  const [quick, setQuick] = useState(!initial.id && initialStep === undefined && !access);
  const [step, setStep] = useState(initialStep ?? 0);
  const [confirmAuto, setConfirmAuto] = useState(false);
  const [resolveEndpoint, setResolveEndpoint] = useState(false);
  const [suggested, setSuggested] = useState<string[]>(recommendations ?? []);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const create = copy('新建 Bot', 'Create Bot');
  const steps = [copy('身份与模型', 'Identity & model'), copy('权限', 'Permissions'), copy('检查与保存', 'Review & save')];
  const [catalog, setCatalog] = useState<BotCapabilities>();
  const [catalogError, setCatalogError] = useState('');
  const patch = (change: Partial<BotDefinition>) => setValue(prev => updateAccess(prev, change, catalog));
  const stale = changedEndpoints(value, catalog).length > 0;
  const capabilities = client.capabilities;
  useEffect(() => {
    let current = true;
    capabilities().then(c => { if (current) setCatalog(c); })
      .catch(e => { if (current) setCatalogError(errorText(e)); });
    return () => { current = false; };
  }, [capabilities]);
  async function save() {
    setSaving(true);
    try {
      if (value.acp_grants?.length && !value.disabled && !value.archived) {
        const current = await capabilities();
        setCatalog(current);
        if (changedEndpoints(value, current).length) {
          setResolveEndpoint(true);
          setSaving(false);
          return;
        }
      }
      const bot = access ? value : { ...value, introduce: !value.id && (value.introduce ?? true), name: value.name.trim(),
        provider: value.provider.trim(), model: value.model.trim() };
      const saved = await client.saveBot(bot, !!value.id && confirmAuto && value.approval_mode === 'auto');
      remember?.(saved.id, suggested);
      select(saved.archived ? '' : 'bot:' + saved.id);
    } catch (e) {
      setError(errorText(e));
      setSaving(false);
    }
  }
  function copyBot() {
    setSuggested([]);
    setConfirmAuto(false);
    patch({ id: '', version: 0, introduce: true, muted: false, name: value.name + copy(' 副本', ' copy'), workspace: '', approval_mode:'ask_before_action', disabled: false,
      archived: false, tools: [], preapproved: [], allow_network: false, allow_public_links: false, targets: [], acp_grants:[], memory: '' });
    setStep(0);
  }
  const identity = <div className="bot-row bot-identity">
    <Avatar bot={value} />
    <label>{copy('名称', 'Bot name')}<input autoFocus className="text-input" maxLength={60}
      value={value.name} onChange={e => patch({ name: e.target.value })} /></label>
    <label>{copy('头像缩写', 'Monogram')}<input className="text-input" value={value.avatar} maxLength={2}
      onChange={e => patch({ avatar: e.target.value })} /></label>
  </div>;
  const saveDisabled = saving || !value.name.trim() || (stale && !value.disabled && !value.archived);
  if (quick) return <Modal title={create} close={close}>
    <form className="bot-stack" onSubmit={e => { e.preventDefault(); if (!saveDisabled) void save(); }}>
      <div className="bot-form bot-stack">
        {identity}
        <label>{copy('用途（可选）', 'Purpose (optional)')}
          <textarea className="text-area" rows={3} value={value.description}
            placeholder={copy('你希望它帮你做什么？', 'What should this Bot help with?')}
            onChange={e => patch({description:e.target.value})}/>
        </label>
        <p>{copy('仅自己可见，使用系统默认模型。需要读文件时再选择工作区。',
          'Private to you. Uses the system default model. Select a workspace later to read files.')}</p>
      </div>
      {error && <div role="alert" className="bot-banner">{error}</div>}
      <footer className="bot-row bot-wrap">
        <button type="button" className="btn ghost" disabled={saving} onClick={() => setQuick(false)}>
          {copy('模板与高级设置', 'Templates & advanced settings')}</button>
        <button type="button" className="btn ghost" onClick={close}>{copy('取消', 'Cancel')}</button>
        <button type="submit" className="btn primary" disabled={saveDisabled}>{create}</button>
      </footer>
    </form>
  </Modal>;
  if (access || resolveEndpoint) return <Modal title={copy('连接', 'Connections')} close={close}>
    <div className="bot-form bot-stack">
      <div className="bot-row"><Avatar bot={value} /><strong>{value.name}</strong></div>
      {catalogError && <p role="alert">{catalogError}</p>}
      <Connections value={value} catalog={catalog} patch={patch} bots={bots} suggested={suggested} />
    </div>
    {error && <div role="alert" className="bot-banner">{error}</div>}
    <footer className="bot-row">
      <button className="btn ghost" onClick={close}>{copy('取消', 'Cancel')}</button>
      {access ? <button className="btn primary" disabled={saveDisabled} onClick={() => void save()}>
        <Check size={14} />{copy('保存', 'Save')}</button>
        : <button className="btn primary" disabled={stale} onClick={() => setResolveEndpoint(false)}>
          {copy('返回检查', 'Back to review')}</button>}
    </footer>
  </Modal>;
  return <Modal title={value.id ? copy('Bot 设置', 'Bot settings') : create} close={close}>
    <div className="bot-tabs bot-row">
      {steps.map((text, i) => <button key={i} aria-pressed={step === i} disabled={i > 0 && !value.name.trim()}
        onClick={() => setStep(i)}>{i + 1}. {text}</button>)}
    </div>
    <div key={step} className="bot-form bot-stack">
      {catalogError && <p role="alert">{catalogError}</p>}
      {step === 0 && <>
        <ModelSettings value={value} patch={patch} models={catalog?.models} />
        <Purpose key={JSON.stringify([value.provider, value.model, value.reasoning])}
          value={value} patch={patch} suggest={client.suggest} recommend={setSuggested} />
        {identity}
        <label>{copy('角色', 'Role')}<input className="text-input" aria-describedby={roleHint}
          value={value.role} onChange={e => patch({ role: e.target.value })} /></label>
        <small id={roleHint}>{copy('说明 Bot 首次介绍时的身份和执行任务时的职责。',
          'Define how this Bot introduces itself and what responsibilities it takes on.')}</small>
        <label>{copy('行为指令', 'Behavior instructions')}<textarea className="text-area" rows={4} aria-describedby={instructionsHint} value={value.instructions}
          onChange={e => patch({ instructions: e.target.value })} /></label>
        <small id={instructionsHint}>
          {copy('说明如何处理任务和验收结果。平台规则优先，工具和连接需单独授权。',
            'Specify how to handle tasks and review results. Platform rules take precedence. Tools and connections require separate permission.')}
          {value.id && copy('修改适用于新任务。收紧权限立即生效。',
            ' Edits apply to new tasks. Permission restrictions take effect immediately.')}
        </small>
        <label>{copy('开场白', 'Greeting')}<input className="text-input" value={value.greeting} onChange={e => patch({ greeting: e.target.value })} /></label>
        <label>{copy('长期记忆', 'Long-term memory')}<textarea className="text-area" rows={2} value={value.memory}
          onChange={e => patch({ memory: e.target.value })} /></label>
        <small>{copy('这条手动记忆随设置保存，仅用于本 Bot 私聊。清空并保存即可移除。', 'This manual note is private to this Bot. Save settings to apply it or clear and save to remove it.')}</small>
        {value.id && <PrivateMemory key={value.id} bot={value.id} client={client} />}
        <Skills skills={value.skills} update={skills => patch({skills})} />
      </>}
      {step === 1 && <Permissions value={value} root={catalog?.root} system={catalog?.system_folders === true} list={client.directories}
        change={(fields, confirmed) => { setConfirmAuto(confirmed); patch(fields); }} />}
      {step === 1 && onSelectOnce && value.id && !initial.workspace && !!value.workspace &&
        <div className="bot-proposal bot-stack">
          <strong>{copy('仅当前请求', 'Just this request')}</strong>
          <p>{copy('仅允许读取所选目录，不使用连接或联网。返回对话后，由你确认发送。不会保存以上设置。',
            'Read this folder without connections or network access. Send when ready. These settings will not be saved.')}</p>
          <button className="btn" disabled={saving} onClick={() => onSelectOnce(value.workspace)}>
            {copy('仅本次只读', 'Read only for this request')}</button>
        </div>}
      {step === 2 && <>
        <Review catalog={catalog} value={value} patch={patch} />
        {stale && !value.disabled && !value.archived && <div className="bot-alert bot-stack">
          {copy('端点已变更，请先在连接中重新授权或移除。','Endpoint changed. Reauthorize or remove this target in Connections.')}
          <button className="btn sm" onClick={() => setResolveEndpoint(true)}>{copy('管理连接','Manage connections')}</button>
        </div>}
      </>}
    </div>
    {error && <div role="alert" className="bot-banner">{error}</div>}
    <footer className="bot-row">
      {value.id && <button className="btn ghost" onClick={copyBot} disabled={saving}
        title={copy('副本不继承记忆或授权', 'Copies start without memory or grants')}>
        <Copy size={14} />{copy('复制', 'Duplicate')}</button>}
      <button className="btn ghost" onClick={close}>{copy('取消', 'Cancel')}</button>
      {step > 0 && <button className="btn" onClick={() => setStep(step - 1)}><ArrowLeft size={14} />{copy('上一步', 'Back')}</button>}
      {step < 2 ? <button className="btn primary" disabled={!value.name.trim()} onClick={() => setStep(step + 1)}>
        {copy('下一步', 'Next')}<ArrowRight size={14} /></button> :
        <button className="btn primary" disabled={saveDisabled} onClick={() => void save()}>
          <Check size={14} />{value.id ? copy('保存', 'Save') : create}</button>}
    </footer>
  </Modal>;
}
