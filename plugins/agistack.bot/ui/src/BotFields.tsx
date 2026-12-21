import { useEffect, useId, useRef, useState } from 'react';
import { FileUp, Plus, X } from 'lucide-react';

import { useBotI18n } from './i18n';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

export type SkillDraft = { text: string; editing?: string };

export function Skills({ skills, update, draft, setDraft }: {
  skills: string[];
  update: (skills: string[]) => void;
  draft: SkillDraft;
  setDraft: (next: SkillDraft) => void;
}) {
  const { bt } = useBotI18n();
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
      setError(bt('bot.fields.fileTooLarge'));
      return;
    }
    try {
      const source = await file.text();
      if (!source.trim() || source.includes('\0')) throw new Error();
      if (request.current === id) setDraft({ text: source });
    } catch {
      setError(bt('bot.fields.fileUnreadable'));
    }
  }
  function add() {
    if (!text.trim()) return;
    update([...new Set([...skills.filter(item => item !== editing), text.trim()])]);
    setDraft({ text: '' });
  }
  return <div className="bot-stack">
    <div className="bot-row">
      <strong>{bt('bot.fields.skills')}</strong>
      <input type="file" accept=".md,.txt" hidden ref={fileInput}
        onChange={e => { void read(e.target.files?.[0]); e.target.value = ''; }} />
      <button className="btn sm" disabled={!!text.trim()} onClick={() => fileInput.current?.click()}>
        <FileUp size={13} />{bt('bot.fields.importText')}</button>
    </div>
    <p>{bt('bot.fields.importHint')}</p>
    {error && <p role="alert">{error}</p>}
    <div className="bot-row">
      <textarea className="text-area" aria-label={bt('bot.fields.skillInstructions')}
        placeholder={bt('bot.fields.skillPlaceholder')} rows={2}
        value={text} onChange={e => { request.current++; setDraft({ editing, text: e.target.value }); }} />
      <button className="btn" onClick={add} disabled={!text.trim()}><Plus size={14} />
        {editing ? bt('bot.fields.updateSkill') : bt('bot.fields.add')}</button>
      {(editing || text) && <button className="btn ghost sm" onClick={() => setDraft({ text: '' })}>
        {bt('bot.fields.cancelEdit')}</button>}
    </div>
    {!!skills.length && <input type="search" className="text-input" value={query} placeholder={bt('bot.fields.searchSkills')}
      onChange={event => setQuery(event.target.value)} />}
    {skills.filter(s => s.toLocaleLowerCase().includes(query.toLocaleLowerCase())).map(s =>
      <div className="bot-row" key={s}>
        <button className="bot-entry bot-row" title={s} disabled={!!text && text !== editing} onClick={() => { request.current++; setDraft({ editing: s, text: s }); }}>
          <span className="bot-cut">{s}</span>
        </button>
        <button className="btn ghost sm icon-only" aria-label={bt('bot.fields.removeSkill')}
          onClick={() => {
            if (editing === s) setDraft({ text: '' });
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
  const { bt } = useBotI18n();
  const introductionHint = useId();
  return <>
    {!value.id && <>
      <label className="bot-check">
        <input type="checkbox" aria-describedby={introductionHint} checked={value.introduce ?? true}
          onChange={e => patch({ introduce: e.target.checked })} />
        {bt('bot.fields.introduce')}
      </label>
      <p id={introductionHint}>{bt('bot.fields.introduceHint')}</p>
    </>}
    <label className="bot-check"><input type="checkbox" checked={!!value.muted}
      onChange={e => patch({ muted: e.target.checked })} />{bt('bot.fields.muteNotifications')}</label>
    <p>{bt('bot.fields.muteHint')}</p>
    <strong>{bt('bot.fields.collaboration')}</strong>
    <div className="bot-fields">
      {([
        ['concurrency', bt('bot.fields.parallelTasks'), 1, 8],
        ['max_depth', bt('bot.fields.delegationDepth'), 1, 6],
      ] as const).map(([key, label, min, max]) => <label key={key}>{label}
        <input className="text-input" type="number" value={value[key] || ''} min={min} max={max}
          onChange={e => patch({ [key]: Number(e.target.value) })}
          onBlur={() => patch({ [key]: Math.max(min, Math.min(max, Math.floor(value[key]))) })} />
      </label>)}
    </div>
    {value.id && <>
      <label className="bot-check"><input type="checkbox" checked={value.disabled}
        onChange={e => patch({ disabled: e.target.checked })} />{bt('bot.fields.disableBot')}</label>
      <label className="bot-check"><input type="checkbox" checked={value.archived}
        onChange={e => patch({ archived: e.target.checked })} />{bt('bot.fields.archiveBot')}</label>
      {(value.archived || value.disabled) && <p>{bt('bot.fields.cancelActiveTasksHint')}</p>}
    </>}
  </>;
}
