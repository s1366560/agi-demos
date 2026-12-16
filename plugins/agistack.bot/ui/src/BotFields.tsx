import { useEffect, useId, useRef, useState } from 'react';
import { FileUp, Plus, X } from 'lucide-react';

import { useCopy } from './shared';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

export type SkillDraft = { text:string; editing?:string };

export function Skills({ skills, update, draft, setDraft }: {
  skills:string[];
  update:(skills:string[]) => void;
  draft:SkillDraft;
  setDraft:(next:SkillDraft) => void;
}) {
  const copy = useCopy();
  const { text, editing } = draft;
  const [error, setError] = useState('');
  const fileInput = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState('');
  const request = useRef(0);
  useEffect(() => () => { request.current++; }, []);
  async function read(file?: File) {
    if (!file) return;
    const id = ++request.current;
    setError('');
    if (!/\.(md|txt)$/i.test(file.name) || file.size > 65536) {
      setError(copy('请选择小于等于 64 KB 的 .md 或 .txt 文件。', 'Choose a .md or .txt file up to 64 KB.'));
      return;
    }
    try {
      const source = await file.text();
      if (!source.trim() || source.includes('\0')) throw new Error();
      if (request.current === id) setDraft({text:source});
    } catch {
      setError(copy('文件不含可用文本。', 'Could not read text from this file.'));
    }
  }
  function add() {
    if (!text.trim()) return;
    update([...new Set([...skills.filter(item => item !== editing), text.trim()])]);
    setDraft({text:''});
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
        value={text} onChange={e => { request.current++; setDraft({editing, text:e.target.value}); }} />
      <button className="btn" onClick={add} disabled={!text.trim()}><Plus size={14} />
        {editing ? copy('更新技能', 'Update skill') : copy('添加', 'Add')}</button>
      {(editing || text) && <button className="btn ghost sm" onClick={() => setDraft({text:''})}>
        {copy('取消编辑', 'Cancel edit')}</button>}
    </div>
    {!!skills.length && <input type="search" className="text-input" value={query} placeholder={copy('搜索技能', 'Search skills')}
      onChange={event => setQuery(event.target.value)} />}
    {skills.filter(s => s.toLocaleLowerCase().includes(query.toLocaleLowerCase())).map(s =>
      <div className="bot-row" key={s}>
        <button className="bot-entry bot-row" title={s} disabled={!!text && text !== editing} onClick={() => { request.current++; setDraft({editing:s,text:s}); }}>
          <span className="bot-cut">{s}</span>
        </button>
        <button className="btn ghost sm icon-only" aria-label={copy('移除技能', 'Remove skill')}
          onClick={() => {
            if (editing === s) setDraft({text:''});
            update(skills.filter(t => t !== s));
          }}><X size={13} /></button>
      </div>)}
  </div>;
}

interface Fields {
  value: BotDefinition;
  patch: (next: Partial<BotDefinition>) => void;
}

export function Advanced({ value, patch }: Fields) {
  const copy = useCopy();
  const introductionHint = useId();
  return <>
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
    <strong>{copy('协作', 'Collaboration')}</strong>
    <div className="bot-fields">
      {([
        ['concurrency', copy('并发数', 'Parallel tasks'), 1, 8],
        ['max_depth', copy('委派深度', 'Delegation depth'), 1, 6],
      ] as const).map(([key, label, min, max]) => <label key={key}>{label}
        <input className="text-input" type="number" value={value[key] || ''} min={min} max={max}
          onChange={e => patch({ [key]: Number(e.target.value) })}
          onBlur={() => patch({ [key]: Math.max(min, Math.min(max, Math.floor(value[key]))) })} />
      </label>)}
    </div>
    {value.id && <>
      <label className="bot-check"><input type="checkbox" checked={value.disabled}
        onChange={e => patch({disabled: e.target.checked})} />{copy('停用 Bot', 'Disable Bot')}</label>
      <label className="bot-check"><input type="checkbox" checked={value.archived}
        onChange={e => patch({archived: e.target.checked})} />{copy('归档 Bot', 'Archive Bot')}</label>
      {(value.archived || value.disabled) && <p>{copy('保存后将取消该 Bot 的进行中任务。', 'Saving will cancel this Bot’s active tasks.')}</p>}
    </>}
  </>;
}
