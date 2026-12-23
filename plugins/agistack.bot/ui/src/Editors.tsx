import { useContext, useEffect, useId, useRef, useState } from 'react';
import { Archive, Check, Copy, TriangleAlert } from 'lucide-react';

import { ModelSettings, useModelSummary } from './ModelSettings';
import { PrivateMemory } from './PrivateMemory';
import { Purpose } from './Purpose';
import { changedEndpoints, updateAccess } from './AcpAccess';
import { Autonomy, Permissions, moveWorkspace } from './Permissions';
import { Connections } from './Connections';
import { Advanced, Skills, type SkillDraft } from './BotFields';
import { BotConflict, BotReview, needsReview, type Verification } from './BotReview';
import { draftBot, errorText, statusOf, type BotClient } from './client';
import { useBotI18n } from './i18n';
import { PageActions } from './recovery';
import { Avatar, Modal } from './shared';
import { Segmented } from './ui/Controls';
import { WorkspaceFolder } from './WorkspaceFolder';

import type { BotApprovalMode } from '@agistack/bot-contracts/generated/BotApprovalMode';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotRoomMode } from '@agistack/bot-contracts/generated/BotRoomMode';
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
  const { bt } = useBotI18n();
  const approvalGroupId = useId();
  const [value, setValue] = useState<BotRoom>(initial);
  const [catalog, setCatalog] = useState<BotCapabilities>();
  const [catalogError, setCatalogError] = useState('');
  const [autoConfirmed, setAutoConfirmed] = useState(false);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const activeRef = useRef(false);

  const capabilities = client.capabilities;
  const clientRef = useRef(client);
  clientRef.current = client;
  const closeRef = useRef(close);
  closeRef.current = close;
  useEffect(() => {
    activeRef.current = true;
    capabilities()
      .then((c) => {
        if (activeRef.current) setCatalog(c);
      })
      .catch((e) => {
        if (!activeRef.current) return;
        const status = statusOf(e);
        if (status === 401 || status === 403) {
          clientRef.current.setError(errorText(e, clientRef.current.getLocale()));
          closeRef.current();
          return;
        }
        setCatalogError(errorText(e, clientRef.current.getLocale()));
      });
    return () => {
      activeRef.current = false;
    };
  }, [capabilities]);

  const eligible = bots.filter(b => !b.disabled && !b.archived && !b.private);
  const valid = eligible.some(b => b.id === value.host_id) && value.members.length <= 32 &&
    value.members.every(id => eligible.some(b => b.id === id));

  const normalizedWs = value.workspace?.trim() || undefined;
  const initialWs = initial.workspace?.trim() || undefined;
  const hasWorkspace = Boolean(normalizedWs);
  const effectiveApproval: BotApprovalMode | undefined = hasWorkspace
    ? (value.approval_mode ?? 'ask_before_action')
    : undefined;
  const isAuto = effectiveApproval === 'auto';
  const wsChanged = !initial.id || normalizedWs !== initialWs;
  const enablingAuto = isAuto && (!initial.id || initial.approval_mode !== 'auto' || initial.archived);
  const addedMember = Boolean(initial.id) && value.members.some(m => !initial.members.includes(m));
  const needsAutoConfirm = isAuto && (enablingAuto || wsChanged || addedMember);
  const roomMode: BotRoomMode = value.mode ?? 'admin_first';

  function chooseWorkspace(nextPath: string) {
    const trimmed = nextPath.trim();
    if (!trimmed) {
      setAutoConfirmed(false);
      setValue(prev => ({ ...prev, workspace: undefined, approval_mode: undefined }));
      return;
    }
    if (trimmed === (value.workspace ?? '')) return;
    setAutoConfirmed(false);
    setValue(prev => ({
      ...prev,
      workspace: trimmed,
      approval_mode: prev.approval_mode === 'read_only' ? 'read_only' : 'ask_before_action',
    }));
  }

  function changeApproval(nextMode: BotApprovalMode) {
    if (nextMode !== 'auto') setAutoConfirmed(false);
    setValue(prev => ({ ...prev, approval_mode: nextMode }));
  }

  function toggleMember(memberId: string) {
    const nextMembers = toggle(value.members, memberId);
    if (nextMembers.length > value.members.length) setAutoConfirmed(false);
    setValue(prev => ({ ...prev, members: nextMembers }));
  }

  async function save(archived: boolean) {
    if (!archived && needsAutoConfirm && !autoConfirmed) return;
    setSaving(true);
    setError('');
    try {
      const notice = value.notice?.trim() || undefined;
      const payload: BotRoom = {
        ...value,
        archived,
        name: value.name.trim(),
        notice,
        mode: roomMode,
        workspace: normalizedWs,
        approval_mode: normalizedWs ? effectiveApproval : undefined,
      };
      const room = await client.saveRoom(payload, !archived && needsAutoConfirm && autoConfirmed);
      if (!activeRef.current) return;
      select(room.archived ? '' : 'room:' + room.id);
    } catch (e) {
      if (!activeRef.current) return;
      setError(errorText(e, client.getLocale()));
      setSaving(false);
    }
  }

  const approvalOptions: Array<[BotApprovalMode, string, string]> = [
    ['read_only', bt('bot.permissions.readOnlyLabel'), bt('bot.permissions.readOnlyDesc')],
    ['ask_before_action', bt('bot.permissions.askLabel'), bt('bot.permissions.askDesc')],
    ['auto', bt('bot.permissions.autoLabel'), bt('bot.permissions.autoDesc')],
  ];

  const title = initial.id ? bt('bot.workspace.groupSettings') : bt('bot.workspace.newGroup');
  return <Modal title={title} close={close}>
    <div className="bot-form bot-stack">
      {catalogError && <p role="alert">{catalogError}</p>}
      <label>{bt('bot.room.name')}
        <input className="text-input" value={value.name} autoFocus maxLength={60}
          onChange={e => setValue({ ...value, name: e.target.value })} /></label>

      <label>{bt('bot.room.notice')}
        <textarea className="text-area" rows={3} maxLength={2000} value={value.notice ?? ''}
          placeholder={bt('bot.room.noticePlaceholder')}
          onChange={e => setValue({ ...value, notice: e.target.value })} />
      </label>
      <small>{bt('bot.room.noticeHint')}</small>

      <div className="bot-stack">
        <strong>{bt('bot.room.modeLabel')}</strong>
        <Segmented<BotRoomMode>
          value={roomMode}
          label={bt('bot.room.modeLabel')}
          options={[
            { value: 'admin_first', label: bt('bot.room.modeAdminFirst') },
            { value: 'everyone', label: bt('bot.room.modeEveryone') },
          ]}
          onChange={mode => setValue(prev => ({ ...prev, mode }))}
        />
        <p>{roomMode === 'everyone' ? bt('bot.room.modeEveryoneDesc') : bt('bot.room.modeAdminFirstDesc')}</p>
      </div>

      <label>{bt('bot.room.coordinator')}
        <select className="select-input" value={value.host_id}
          onChange={e => {
            const nextHost = e.target.value;
            const nextMembers = [...new Set([...value.members, nextHost])];
            if (nextMembers.length > value.members.length) setAutoConfirmed(false);
            setValue({ ...value, host_id: nextHost, members: nextMembers });
          }}>
          {!eligible.some(b => b.id === value.host_id) && <option value={value.host_id} disabled>{bt('bot.room.select')}</option>}
          {eligible.map(b => <option key={b.id} value={b.id}>{b.name}</option>)}
        </select></label>
      <p>{bt('bot.room.coordinatorHint')}</p>
      <strong>{bt('bot.room.members')} · {value.members.length} / 32</strong>
      {bots.filter(b => eligible.includes(b) || value.members.includes(b.id)).map(b =>
        <label key={b.id} className="bot-check">
          <input type="checkbox" checked={value.members.includes(b.id)} disabled={b.id === value.host_id}
            onChange={() => toggleMember(b.id)} />
          {b.name}{!eligible.includes(b) && bt('bot.room.unavailableSuffix')}</label>)}

      <div className="bot-stack">
        <strong>{bt('bot.room.unifiedWorkspace')}</strong>
        <p>{bt('bot.room.unifiedWorkspaceHint')}</p>
        <WorkspaceFolder
          workspace={value.workspace ?? ''}
          root={catalog?.root}
          system={catalog?.system_folders === true}
          list={client.directories}
          choose={chooseWorkspace}
        />
        <fieldset className="bot-permission bot-modes" disabled={!hasWorkspace}>
          <legend>{bt('bot.permissions.approvalMode')}</legend>
          {!hasWorkspace && <p>{bt('bot.room.approvalDisabledHint')}</p>}
          {approvalOptions.map(([mode, name, detail]) => (
            <label className="bot-check bot-mode" key={mode}>
              <input
                type="radio"
                name={approvalGroupId}
                value={mode}
                checked={effectiveApproval === mode}
                aria-label={name}
                aria-describedby={approvalGroupId + mode}
                onChange={() => changeApproval(mode)}
              />
              <span><strong>{name}</strong><span id={approvalGroupId + mode}>{detail}</span></span>
            </label>
          ))}
        </fieldset>

        {needsAutoConfirm && (
          <div className="bt-danger-callout" role="alert">
            <div className="bt-danger-callout-head">
              <TriangleAlert size={15} aria-hidden="true" />
              <span>{bt('bot.room.autoDangerTitle')}</span>
            </div>
            <p>{bt('bot.room.autoDangerBody')}</p>
            <label className="bot-check">
              <input
                type="checkbox"
                checked={autoConfirmed}
                onChange={e => setAutoConfirmed(e.target.checked)}
              />
              <span>{bt('bot.room.autoConfirmCheckbox')}</span>
            </label>
          </div>
        )}
      </div>
    </div>
    {error && <div role="alert" className="bot-banner">{error}</div>}
    <footer className="bot-row">
      {initial.id && !initial.archived && <button className="btn ghost" disabled={!valid || saving} onClick={() => void save(true)}>
        <Archive size={15} />{bt('bot.room.archive')}</button>}
      <button className="btn ghost" onClick={close}>{bt('bot.common.cancel')}</button>
      <button className="btn primary" disabled={!value.name.trim() || !valid || saving || (needsAutoConfirm && !autoConfirmed)} onClick={() => void save(false)}>
        {value.archived ? bt('bot.room.restoreGroup') : bt('bot.room.saveGroup')}</button>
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
  const { bt } = useBotI18n();
  const roleHint = useId();
  const instructionsHint = useId();
  const [base, setBase] = useState(initial);
  const [value, setValue] = useState(initial);
  const [quick, setQuick] = useState(!initial.id && !initialSection);
  const [section, show] = useState<BotSection>(initialSection ?? 'general');
  const [confirmAuto, setConfirmAuto] = useState(false);
  const [confirm, prompt] = useState<'discard' | 'access' | 'once' | 'duplicate'>();
  const [suggested, setSuggested] = useState<string[]>(recommendations ?? []);
  const [skill, setSkill] = useState<SkillDraft>({ text: '' });
  const [saving, setSaving] = useState(false);
  const [verify, setVerify] = useState<Verification>();
  const [error, setError] = useState('');
  const [catalog, setCatalog] = useState<BotCapabilities>();
  const [catalogError, setCatalogError] = useState('');
  const model = useModelSummary(value, catalog?.models);
  const create = bt('bot.workspace.createBot');
  const copyPolicy = bt('bot.editor.copyPolicy');
  const saveLabel = value.id ? bt('bot.common.save') : create;
  const sections: [BotSection, string][] = [
    ['general', bt('bot.editor.sectionGeneral')],
    ['model', bt('bot.editor.sectionModel')],
    ['permissions', bt('bot.editor.sectionPermissions')],
    ['connections', bt('bot.editor.sectionConnections')],
    ['memory', bt('bot.editor.sectionMemory')],
    ['advanced', bt('bot.editor.sectionAdvanced')],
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
  const page = useContext(PageActions);
  useEffect(() => {
    if (!dirty && !saving) return;
    if (page) {
      page.changes(true);
      return ()=>page.changes(false);
    }
    function warn(event: BeforeUnloadEvent) { event.preventDefault(); }
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  }, [dirty, saving, page]);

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
    setVerify({ conflict, checked: !!snapshot, latest });
    setSaving(false);
  }
  function resolve(next: BotDefinition, latest: BotDefinition) {
    setBase(latest);
    setValue(next);
    if (next === latest || next.approval_mode !== 'auto' || next.workspace !== value.workspace) setConfirmAuto(false);
    if (next === latest) {
      setSuggested([]);
      setSkill({ text: '' });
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
      const bot = { ...value, introduce: !value.id && (value.introduce ?? true), name: value.name.trim(),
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
    setSkill({ text: '' });
    setError('');
    prompt(undefined);
    setValue({ ...empty, name: (value.name + bt('bot.editor.copySuffix')).slice(0, 60), avatar: value.avatar,
      description: value.description, role: value.role, instructions: value.instructions, greeting: value.greeting,
      provider: value.provider, model: value.model, reasoning: value.reasoning, context_tokens: value.context_tokens,
      skills: value.skills, concurrency: value.concurrency, max_depth: value.max_depth, acp_grants: [] });
    show('general');
  }

  if (confirm && confirm !== 'access') return <Modal title={bt('bot.editor.unsavedTitle')} close={dismiss}>
    <div className="bot-form">
      {confirm === 'duplicate' ? <>{bt('bot.editor.duplicateConfirm')} <p>{copyPolicy}</p></>
        : bt('bot.editor.discardConfirm')}
    </div>
    <footer className="bot-row">
      <button autoFocus className="btn" onClick={dismiss}>{bt('bot.editor.backToEditing')}</button>
      <button className="btn primary" onClick={confirm === 'duplicate' ? duplicate :
        confirm === 'once' ? () => onSelectOnce?.(value.workspace) : close}>
        {confirm === 'duplicate' ? bt('bot.editor.createCopy') : bt('bot.editor.discardChanges')}</button>
    </footer>
  </Modal>;
  if (confirm === 'access') return <Modal title={bt('bot.editor.confirmPermissionsTitle')} close={dismiss}>
    <BotReview base={base} value={value} bots={bots} root={catalog?.root} />
    <footer className="bot-row">
      <button autoFocus className="btn" disabled={saving} onClick={dismiss}>{bt('bot.editor.backToEditing')}</button>
      <button className="btn primary" disabled={saveDisabled} onClick={() => void save()}>
        {bt('bot.editor.confirmAndSave')}</button>
    </footer>
  </Modal>;

  const feedback = <>
    {error && <div role="alert" className="bot-banner">{error}</div>}
    {verify && <BotConflict base={base} value={value} state={verify} resolve={resolve}
      retry={() => void check(verify.conflict)} />}
  </>;
  const identity = <div className="bot-row bot-identity">
    <Avatar bot={value} />
    <label>{bt('bot.editor.botName')}<input autoFocus className="text-input" maxLength={60}
      value={value.name} onChange={e => patch({ name: e.target.value })} /></label>
    <label>{bt('bot.editor.monogram')}<input className="text-input" value={value.avatar} maxLength={2}
      onChange={e => patch({ avatar: e.target.value })} /></label>
  </div>;
  if (quick) return <Modal title={create} close={dismiss}>
    <form className="bot-stack" onSubmit={e => { e.preventDefault(); if (!saveDisabled) void save(); }}>
      <div className="bot-form bot-stack" inert={saving}>
        {identity}
        <label>{bt('bot.editor.purposeOptional')}
          <textarea className="text-area" rows={3} value={value.description}
            placeholder={bt('bot.editor.purposeQuickPlaceholder')}
            onChange={e => patch({ description: e.target.value })} />
        </label>
        <Autonomy value={value} change={patch} />
        <p>{bt('bot.editor.quickHint')}</p>
      </div>
      {feedback}
      <footer className="bot-row bot-wrap">
        <button type="button" className="btn ghost" disabled={saving} onClick={() => setQuick(false)}>
          {bt('bot.editor.templatesAndAdvanced')}</button>
        <button type="button" className="btn ghost" onClick={dismiss}>{bt('bot.common.cancel')}</button>
        <button type="submit" className="btn primary" disabled={saveDisabled}>{create}</button>
      </footer>
    </form>
  </Modal>;
  return <Modal title={value.id ? bt('bot.workspace.botSettings') : create} close={dismiss}>
    <div className="bot-editor" inert={saving}>
      <nav aria-label={bt('bot.editor.sectionsAria')}>
        {sections.map(([id, label]) => <button key={id} aria-pressed={section === id} onClick={() => show(id)}>
          {label}</button>)}
      </nav>
      <div className="bot-form bot-stack" key={section}>
        {catalogError && <p role="alert">{catalogError}</p>}
        {section === 'general' && <>
          {identity}
          {!value.id && <Autonomy value={value} change={patch} />}
          <small className="bot-text">{model}</small>
          <Purpose key={JSON.stringify([value.id, value.provider, value.model, value.reasoning])}
            value={value} patch={patch} suggest={client.suggest} recommend={setSuggested} />
          <label>{bt('bot.editor.role')}<input className="text-input" aria-describedby={roleHint}
            value={value.role} onChange={e => patch({ role: e.target.value })} /></label>
          <small id={roleHint}>{bt('bot.editor.roleHint')}</small>
          <label>{bt('bot.editor.behaviorInstructions')}<textarea className="text-area" rows={4} aria-describedby={instructionsHint} value={value.instructions}
            onChange={e => patch({ instructions: e.target.value })} /></label>
          <small id={instructionsHint}>
            {bt('bot.editor.instructionsHint')}
            {value.id && bt('bot.editor.instructionsEditHint')}
          </small>
          <label>{bt('bot.editor.greeting')}<input className="text-input" value={value.greeting} onChange={e => patch({ greeting: e.target.value })} /></label>
        </>}
        {section === 'model' && <>
          <ModelSettings value={value} patch={patch} models={catalog?.models} />
          <label>{bt('bot.editor.contextWindow')}
            <input className="text-input" type="number" value={value.context_tokens || ''} min={1024} max={128000}
              onChange={e => patch({ context_tokens: Number(e.target.value) })}
              onBlur={() => patch({ context_tokens: Math.max(1024, Math.min(128000, Math.floor(value.context_tokens))) })} />
          </label>
          <small>{bt('bot.editor.contextWindowHint')}</small>
        </>}
        {section === 'permissions' && <Permissions value={value} root={catalog?.root} system={catalog?.system_folders === true} list={client.directories}
          change={(fields, confirmed) => { setConfirmAuto(confirmed); patch(fields); }} />}
        {section === 'permissions' && onSelectOnce && value.id && !base.workspace && !!value.workspace &&
          <div className="bot-proposal bot-stack">
            <strong>{bt('bot.editor.justThisRequest')}</strong>
            <p>{bt('bot.editor.justThisRequestHint')}</p>
            <button className="btn" disabled={saving} onClick={() => {
              const expected = updateAccess(base, moveWorkspace(base, value.workspace), catalog);
              if (pendingSkill || JSON.stringify(expected) !== JSON.stringify(value)) prompt('once');
              else onSelectOnce(value.workspace);
            }}>
              {bt('bot.conversation.readOnlyForRequest')}</button>
          </div>}
        {section === 'connections' && <Connections value={value} catalog={catalog} patch={patch} bots={bots}
          permissions={() => show('permissions')}
          moved={!!base.id && base.workspace !== value.workspace} suggested={suggested} />}
        {section === 'memory' && <>
          <Skills skills={value.skills} update={skills => patch({ skills })} draft={skill} setDraft={setSkill} />
          <label>{bt('bot.editor.longTermMemory')}<textarea className="text-area" rows={2} value={value.memory}
            onChange={e => patch({ memory: e.target.value })} /></label>
          <small>{bt('bot.editor.longTermMemoryHint')}</small>
          {value.id && <PrivateMemory key={value.id} bot={value.id} client={client} />}
        </>}
        {section === 'advanced' && <Advanced value={value} patch={patch} />}
      </div>
    </div>
    {stale && section !== 'connections' && <div className="bot-alert bot-row bot-wrap">
      {bt('bot.editor.staleEndpoint')}
      <button className="btn sm" onClick={() => show('connections')}>{bt('bot.editor.manageConnections')}</button>
    </div>}
    {pendingSkill && <button className="btn ghost sm" onClick={() => show('memory')}>
      {bt('bot.editor.finishSkillFirst')}</button>}
    {feedback}
    <footer className="bot-row">
      {value.id && !value.private && !base.private && <button className="btn ghost" onClick={() => dirty ? prompt('duplicate') : duplicate()} disabled={saving || !!verify}
        title={copyPolicy}>
        <Copy size={14} />{bt('bot.editor.duplicate')}</button>}
      <button className="btn ghost" disabled={saving} onClick={dismiss}>{bt('bot.common.cancel')}</button>
      <button className="btn primary" disabled={saveDisabled} onClick={() => void save()}>
        <Check size={14} />{saveLabel}</button>
    </footer>
  </Modal>;
}
