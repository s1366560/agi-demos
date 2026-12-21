import { useEffect, useId, useRef, useState } from 'react';
import { Archive, Check, Copy } from 'lucide-react';

import { ModelSettings, useModelSummary } from './ModelSettings';
import { PrivateMemory } from './PrivateMemory';
import { Purpose } from './Purpose';
import { changedEndpoints, updateAccess } from './AcpAccess';
import { Autonomy, Permissions, moveWorkspace } from './Permissions';
import { Connections } from './Connections';
import { Advanced, Skills, type SkillDraft } from './BotFields';
import { BotConflict, BotReview, needsReview, type Verification } from './BotReview';
import { draftBot, errorText, statusOf, type BotClient } from './client';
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

export type BotSection = 'general' | 'model' | 'permissions' | 'connections' | 'memory' | 'advanced';

interface BotEditorProps extends EditorProps<BotDefinition> {
  initialSection?: BotSection;
  onSelectOnce?: (root: string) => void;
  recommendations?: string[];
  remember?: (id: string, suggestions: string[]) => void;
}

export function BotEditor({ initial, bots, client, close, select, recommendations, remember, initialSection, onSelectOnce }: BotEditorProps) {
  const copy = useCopy();
  const roleHint = useId();
  const instructionsHint = useId();
  const [base, setBase] = useState(initial);
  const [value, setValue] = useState(initial);
  const [quick, setQuick] = useState(!initial.id && !initialSection);
  const [section, show] = useState<BotSection>(initialSection ?? 'general');
  const [confirmAuto, setConfirmAuto] = useState(false);
  const [confirm, prompt] = useState<'discard' | 'access' | 'once' | 'duplicate'>();
  const [suggested, setSuggested] = useState<string[]>(recommendations ?? []);
  const [skill, setSkill] = useState<SkillDraft>({text:''});
  const [saving, setSaving] = useState(false);
  const [verify, setVerify] = useState<Verification>();
  const [error, setError] = useState('');
  const [catalog, setCatalog] = useState<BotCapabilities>();
  const [catalogError, setCatalogError] = useState('');
  const model = useModelSummary(value, catalog?.models);
  const create = copy('新建 Bot', 'Create Bot');
  const copyPolicy = copy('副本默认自主执行，使用客户端已授权的能力。不会复制原 Bot 的记忆、固定目录或单独授权的工具和连接。',
    'Copies use autonomous mode by default with the client’s authorized capabilities. Memory, pinned folders and individual tool and connection grants stay with the original Bot.');
  const saveLabel = value.id ? copy('保存', 'Save') : create;
  const sections: [BotSection, string][] = [
    ['general', copy('基本信息', 'Basic info')],
    ['model', copy('模型与上下文', 'Model & context')],
    ['permissions', copy('工作区与权限', 'Workspace & permissions')],
    ['connections', copy('连接与协作', 'Connections & collaboration')],
    ['memory', copy('技能与记忆', 'Skills & memory')],
    ['advanced', copy('高级', 'Advanced')],
  ];
  const patch = (change: Partial<BotDefinition>) => setValue(prev => updateAccess(prev, change, catalog));
  const stale = !value.disabled && !value.archived && changedEndpoints(value, catalog).length > 0;
  const pendingSkill = skill.text !== (skill.editing ?? '');
  const dirty = pendingSkill || JSON.stringify(base) !== JSON.stringify(value);
  const saveDisabled = saving || !!verify || !value.name.trim() || stale || pendingSkill;
  const capabilities = client.capabilities;
  const active = useRef(false);
  const catalogRequest = useRef(0);
  function closeIfDenied(error: unknown) {
    const status = statusOf(error);
    if (status !== 401 && status !== 403) return false;
    client.setError(errorText(error));
    close();
    return true;
  }
  useEffect(() => {
    active.current = true;
    const request = ++catalogRequest.current;
    capabilities().then(c => { if (request === catalogRequest.current) setCatalog(c); })
      .catch(e => { if (request === catalogRequest.current && !closeIfDenied(e)) setCatalogError(errorText(e)); });
    return () => { catalogRequest.current++; active.current = false; };
  }, [capabilities]);
  useEffect(() => {
    if (!dirty && !saving) return;
    function warn(event: BeforeUnloadEvent) { event.preventDefault(); }
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  }, [dirty, saving]);

  function dismiss() {
    if (saving) return;
    if (confirm) prompt(undefined);
    else if (dirty) prompt('discard');
    else close();
  }
  async function check(conflict: boolean) {
    setSaving(true);
    const snapshot = await client.refresh(true);
    const latest = snapshot?.bots.find(b => b.id === value.id && b.version >= base.version);
    setVerify({conflict, checked:!!snapshot, latest});
    setSaving(false);
  }
  function resolve(next: BotDefinition, latest: BotDefinition) {
    setBase(latest);
    setValue(next);
    if (next === latest || next.approval_mode !== 'auto' || next.workspace !== value.workspace) setConfirmAuto(false);
    if (next === latest) {
      setSuggested([]);
      setSkill({text:''});
    }
    setVerify(undefined);
  }
  async function save() {
    if (saveDisabled) return;
    if (!confirm && (confirmAuto || needsReview(base, value))) {
      prompt('access');
      return;
    }
    setSaving(true);
    setError('');
    let submitted = false;
    try {
      if (value.acp_grants?.length && !value.disabled && !value.archived) {
        // The opening read may still be pending when the operator binding is rechecked.
        catalogRequest.current++;
        const current = await capabilities();
        if (!active.current) return;
        setCatalog(current);
        setCatalogError('');
        if (changedEndpoints(value, current).length) {
          prompt(undefined);
          show('connections');
          setSaving(false);
          return;
        }
      }
      const bot = {...value, introduce: !value.id && (value.introduce ?? true), name: value.name.trim(),
        provider: value.provider.trim(), model: value.model.trim() };
      submitted = true;
      const saved = await client.saveBot(bot, !!value.id && confirmAuto && value.approval_mode === 'auto');
      if (!active.current) return;
      remember?.(saved.id, suggested);
      select(saved.archived ? '' : 'bot:' + saved.id);
    } catch (e) {
      if (!active.current) return;
      prompt(undefined);
      const status = statusOf(e);
      if (closeIfDenied(e)) return;
      if (submitted && (!status || status === 409 || status === 408 || status >= 500)) {
        await check(status === 409);
        return;
      }
      setError(errorText(e));
      setSaving(false);
    }
  }
  function duplicate() {
    const empty = draftBot();
    setBase(empty);
    setSuggested([]);
    setConfirmAuto(false);
    setSkill({text:''});
    setError('');
    prompt(undefined);
    setValue({...empty, name:(value.name + copy(' 副本', ' copy')).slice(0,60), avatar:value.avatar,
      description:value.description, role:value.role, instructions:value.instructions, greeting:value.greeting,
      provider:value.provider, model:value.model, reasoning:value.reasoning, context_tokens:value.context_tokens,
      skills:value.skills, concurrency:value.concurrency, max_depth:value.max_depth, acp_grants:[]});
    show('general');
  }

  if (confirm && confirm !== 'access') return <Modal title={copy('有未保存的更改', 'Unsaved changes')} close={dismiss}>
    <div className="bot-form">
      {confirm === 'duplicate' ? <>{copy('将从当前草稿创建副本，原 Bot 的更改不会保存。',
        'The copy will use this draft. Edits to the original Bot will be discarded.')} <p>{copyPolicy}</p></>
        : copy('放弃对 Bot 设置的更改？', 'Discard changes to this Bot?')}
    </div>
    <footer className="bot-row">
      <button autoFocus className="btn" onClick={dismiss}>{copy('返回编辑', 'Back to editing')}</button>
      <button className="btn primary" onClick={confirm === 'duplicate' ? duplicate :
        confirm === 'once' ? () => onSelectOnce?.(value.workspace) : close}>
        {confirm === 'duplicate' ? copy('创建副本', 'Create copy') : copy('放弃更改', 'Discard changes')}</button>
    </footer>
  </Modal>;
  if (confirm === 'access') return <Modal title={copy('确认授权变更', 'Confirm permission changes')} close={dismiss}>
    <BotReview base={base} value={value} bots={bots} root={catalog?.root} />
    <footer className="bot-row">
      <button autoFocus className="btn" disabled={saving} onClick={dismiss}>{copy('返回编辑', 'Back to editing')}</button>
      <button className="btn primary" disabled={saveDisabled} onClick={() => void save()}>
        {copy('确认并保存', 'Confirm and save')}</button>
    </footer>
  </Modal>;

  const feedback = <>
    {error && <div role="alert" className="bot-banner">{error}</div>}
    {verify && <BotConflict base={base} value={value} state={verify} resolve={resolve}
      retry={() => void check(verify.conflict)} />}
  </>;
  const identity = <div className="bot-row bot-identity">
    <Avatar bot={value} />
    <label>{copy('名称', 'Bot name')}<input autoFocus className="text-input" maxLength={60}
      value={value.name} onChange={e => patch({ name: e.target.value })} /></label>
    <label>{copy('头像缩写', 'Monogram')}<input className="text-input" value={value.avatar} maxLength={2}
      onChange={e => patch({ avatar: e.target.value })} /></label>
  </div>;
  if (quick) return <Modal title={create} close={dismiss}>
    <form className="bot-stack" onSubmit={e => { e.preventDefault(); if (!saveDisabled) void save(); }}>
      <div className="bot-form bot-stack" inert={saving}>
        {identity}
        <label>{copy('用途（可选）', 'Purpose (optional)')}
          <textarea className="text-area" rows={3} value={value.description}
            placeholder={copy('你希望它帮你做什么？', 'What should this Bot help with?')}
            onChange={e => patch({description:e.target.value})}/>
        </label>
        <Autonomy value={value} change={patch}/>
        <p>{copy('仅自己可见，使用系统默认模型。额外 Agent 和 ACP 连接需单独授权。',
          'Private to you. Uses the system default model. Additional Agent and ACP connections require separate permission.')}</p>
      </div>
      {feedback}
      <footer className="bot-row bot-wrap">
        <button type="button" className="btn ghost" disabled={saving} onClick={() => setQuick(false)}>
          {copy('模板与高级设置', 'Templates & advanced settings')}</button>
        <button type="button" className="btn ghost" onClick={dismiss}>{copy('取消', 'Cancel')}</button>
        <button type="submit" className="btn primary" disabled={saveDisabled}>{create}</button>
      </footer>
    </form>
  </Modal>;
  return <Modal title={value.id ? copy('Bot 设置', 'Bot settings') : create} close={dismiss}>
    <div className="bot-editor" inert={saving}>
      <nav aria-label={copy('设置分组', 'Settings sections')}>
        {sections.map(([id, label]) => <button key={id} aria-pressed={section === id} onClick={() => show(id)}>
          {label}</button>)}
      </nav>
      <div className="bot-form bot-stack" key={section}>
        {catalogError && <p role="alert">{catalogError}</p>}
        {section === 'general' && <>
          {identity}
          {!value.id && <Autonomy value={value} change={patch}/>}
          <small className="bot-text">{model}</small>
          <Purpose key={JSON.stringify([value.id, value.provider, value.model, value.reasoning])}
            value={value} patch={patch} suggest={client.suggest} recommend={setSuggested} />
          <label>{copy('角色', 'Role')}<input className="text-input" aria-describedby={roleHint}
            value={value.role} onChange={e => patch({ role: e.target.value })} /></label>
          <small id={roleHint}>{copy('说明 Bot 首次介绍时的身份和执行任务时的职责。',
            'Define how this Bot introduces itself and what responsibilities it takes on.')}</small>
          <label>{copy('行为指令', 'Behavior instructions')}<textarea className="text-area" rows={4} aria-describedby={instructionsHint} value={value.instructions}
            onChange={e => patch({ instructions: e.target.value })} /></label>
          <small id={instructionsHint}>
            {copy('说明如何处理任务和验收结果。平台规则优先，额外 Agent 和 ACP 连接需单独授权。',
              'Specify how to handle tasks and review results. Platform rules take precedence. Additional Agent and ACP connections require separate permission.')}
            {value.id && copy('修改适用于新任务。收紧权限立即生效。',
              ' Edits apply to new tasks. Permission restrictions take effect immediately.')}
          </small>
          <label>{copy('开场白', 'Greeting')}<input className="text-input" value={value.greeting} onChange={e => patch({ greeting: e.target.value })} /></label>
        </>}
        {section === 'model' && <>
          <ModelSettings value={value} patch={patch} models={catalog?.models} />
          <label>{copy('上下文窗口（token）', 'Context window (tokens)')}
            <input className="text-input" type="number" value={value.context_tokens || ''} min={1024} max={128000}
              onChange={e => patch({ context_tokens: Number(e.target.value) })}
              onBlur={() => patch({ context_tokens: Math.max(1024, Math.min(128000, Math.floor(value.context_tokens))) })} />
          </label>
          <small>{copy('上下文窗口决定模型每次能处理的内容量，实际大小以模型支持的范围为准。',
            'The context window applies to one request at a time, up to the model’s supported size.')}</small>
        </>}
        {section === 'permissions' && <Permissions value={value} root={catalog?.root} system={catalog?.system_folders === true} list={client.directories}
          change={(fields, confirmed) => { setConfirmAuto(confirmed); patch(fields); }} />}
        {section === 'permissions' && onSelectOnce && value.id && !base.workspace && !!value.workspace &&
          <div className="bot-proposal bot-stack">
            <strong>{copy('仅当前请求', 'Just this request')}</strong>
            <p>{copy('仅允许读取所选目录，不使用连接或联网。返回对话后，由你确认发送。不会保存以上设置。',
              'Read this folder without connections or network access. Send when ready. These settings will not be saved.')}</p>
            <button className="btn" disabled={saving} onClick={() => {
              const expected = updateAccess(base, moveWorkspace(base,value.workspace), catalog);
              if (pendingSkill || JSON.stringify(expected) !== JSON.stringify(value)) prompt('once');
              else onSelectOnce(value.workspace);
            }}>
              {copy('仅本次只读', 'Read only for this request')}</button>
          </div>}
        {section === 'connections' && <Connections value={value} catalog={catalog} patch={patch} bots={bots}
          permissions={() => show('permissions')}
          moved={!!base.id && base.workspace !== value.workspace} suggested={suggested} />}
        {section === 'memory' && <>
          <Skills skills={value.skills} update={skills => patch({skills})} draft={skill} setDraft={setSkill} />
          <label>{copy('长期记忆', 'Long-term memory')}<textarea className="text-area" rows={2} value={value.memory}
            onChange={e => patch({ memory: e.target.value })} /></label>
          <small>{copy('这条手动记忆随设置保存，仅用于本 Bot 私聊。清空并保存即可移除。', 'This manual note is private to this Bot. Save settings to apply it or clear and save to remove it.')}</small>
          {value.id && <PrivateMemory key={value.id} bot={value.id} client={client} />}
        </>}
        {section === 'advanced' && <Advanced value={value} patch={patch} />}
      </div>
    </div>
    {stale && section !== 'connections' && <div className="bot-alert bot-row bot-wrap">
      {copy('端点已变更，请先在连接中重新授权或移除。','Endpoint changed. Reauthorize or remove this target in Connections.')}
      <button className="btn sm" onClick={() => show('connections')}>{copy('管理连接','Manage connections')}</button>
    </div>}
    {pendingSkill && <button className="btn ghost sm" onClick={() => show('memory')}>
      {copy('请先完成技能编辑', 'Finish editing the skill first')}</button>}
    {feedback}
    <footer className="bot-row">
      {value.id && <button className="btn ghost" onClick={() => dirty ? prompt('duplicate') : duplicate()} disabled={saving || !!verify}
        title={copyPolicy}>
        <Copy size={14} />{copy('复制', 'Duplicate')}</button>}
      <button className="btn ghost" disabled={saving} onClick={dismiss}>{copy('取消', 'Cancel')}</button>
      <button className="btn primary" disabled={saveDisabled} onClick={() => void save()}>
        <Check size={14} />{saveLabel}</button>
    </footer>
  </Modal>;
}
