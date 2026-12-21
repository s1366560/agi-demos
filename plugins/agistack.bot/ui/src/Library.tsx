import { useState } from 'react';
import { ArrowDownAZ, ArrowDownWideNarrow, ChevronRight, FileCheck2, FileDiff, FolderOpen, Plus, Search } from 'lucide-react';

import { MathText } from '@agistack/ui-primitives';
import { useBotPage } from './useBotPage';
import { FileChanges } from './FileChanges';
import { useBotI18n } from './i18n';
import { MaterialEditor, MaterialPreview, materialIcons } from './Materials';
import { Modal } from './shared';
import './Library.css';

import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotMaterial } from '@agistack/bot-contracts/generated/BotMaterial';
import type { BotMaterialInput } from '@agistack/bot-contracts/generated/BotMaterialInput';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

interface Props {
  sdk: PluginUiSdk;
  conversation: string;
  data: BotSnapshot;
  tasks: BotTask[];
  inspect: (task: BotTask) => void;
}

interface Result {
  key: string;
  title: string;
  excerpt: string;
  date: number;
  task?: BotTask;
  changes?: boolean;
  doc?: BotMaterial;
}

function mergeItems(conversation: string, tasks: BotTask[], materials: BotMaterial[], deliveries: BotEnvelope[], changeLabel: string) {
  const items = new Map<string, Result>();
  const byId = new Map(tasks.map(t => [t.task_id, t]));
  for (const doc of materials) {
    if (doc.conversation_id !== conversation) continue;
    const key = 'doc:' + doc.id;
    if ((items.get(key)?.doc?.version ?? 0) >= doc.version) continue;
    items.set(key, { key, title: doc.title, excerpt: doc.excerpt, date: doc.created_at, doc });
  }
  // File proposals from delegated tasks have their own status. They must not
  // be counted as accepted deliveries from the coordinator.
  for (const task of tasks) {
    if (task.conversation_id !== conversation || task.control || !task.changes?.length) continue;
    const key = 'changes:' + task.task_id;
    items.set(key, { key, task, changes: true, title: changeLabel + ' · ' + task.objective,
      excerpt: task.changes.map(file => file.path).join(' · '), date: task.updated_at });
  }
  // Only a delivery record proves the coordinator accepted a root result.
  // A completed task may represent a control reply, a child, or onboarding.
  for (const e of deliveries) {
    const key = 'result:' + e.task_id;
    const task = byId.get(e.task_id);
    if (e.conversation_id !== conversation || e.type !== 'task.result' || e.parent_task_id || !e.payload.deliverables.length
      || task?.control || task?.parent_task_id || items.has(key)) continue;
    const excerpt = e.payload.text || e.payload.deliverables.join('\n');
    items.set(key, {
      key, title: task?.objective || e.payload.objective || excerpt.slice(0, 60), excerpt, date: e.created_at, task,
    });
  }
  return [...items.values()];
}

export function Library({ sdk, conversation, data, tasks, inspect }: Props) {
  const { bt, locale } = useBotI18n();
  const bot = data.bots.find(b => 'bot:' + b.id === conversation);
  const allowLinks = !!bot?.allow_public_links;
  const query = '?conversation_id=' + encodeURIComponent(conversation);
  const completed = tasks.filter(t => !t.control && !t.parent_task_id && t.state === 'completed').length;
  const materials = useBotPage<BotMaterial>(sdk, bot ? '/materials' + query : '', completed);
  const deliveries = useBotPage<BotEnvelope>(sdk, '/deliveries' + query, completed);
  const [filter, setFilter] = useState('');
  const [search, setSearch] = useState('');
  const [alpha, setAlpha] = useState(false);
  const [preview, setPreview] = useState<Result>();
  const [draft, setDraft] = useState<BotMaterialInput>();
  const changeLabel = bt('bot.files.title');
  const items = mergeItems(conversation, tasks, materials.entries, deliveries.entries, changeLabel);
  const currentChanges = preview?.changes ? items.find(item => item.key === preview.key)?.task : undefined;
  const matches = items.filter(item => (!filter || filter === (item.changes ? 'changes' : item.doc?.kind ?? 'result'))
    && [item.title, item.excerpt, item.doc?.source].join(' ').toLocaleLowerCase().includes(search.toLocaleLowerCase().trim()))
    .sort((a, b) => alpha ? a.title.localeCompare(b.title, locale) : b.date - a.date);
  const add = bt('bot.library.addMaterial');

  async function save(input: BotMaterialInput) {
    const item = await sdk.routes.fetch<BotMaterial>('/materials/save', { method: 'POST', body: JSON.stringify(input) });
    materials.prepend(item);
    setFilter('');
    setSearch('');
    return item;
  }

  function edit(result?: Result) {
    setPreview(undefined);
    setDraft({ conversation_id: conversation, kind: result ? 'page' : 'file',
      title: result?.title.slice(0, 120) ?? '', content: result?.excerpt ?? '', source: '' });
  }

  return <div className="bot-stack bot-library">
    <div className="bot-row">
      <label className="bot-row bot-search">
        <Search size={15} /><input type="search" placeholder={bt('bot.library.searchPlaceholder')}
          value={search} onChange={e => setSearch(e.target.value)} />
      </label>
      {bot && <button className="btn icon-only" aria-label={add} title={add} onClick={() => edit()}><Plus size={16} /></button>}
    </div>
    <div className="bot-row">
      <select className="select-input" value={filter} aria-label={bt('bot.library.typeAria')} onChange={e => setFilter(e.target.value)}>
        <option value="">{bt('bot.library.allItems')}</option>
        <option value="result">{bt('bot.library.results')}</option>
        <option value="changes">{changeLabel}</option>
        {bot && <>
          <option value="page">{bt('bot.library.pages')}</option>
          <option value="file">{bt('bot.library.files')}</option>
          <option value="link">{bt('bot.library.links')}</option>
        </>}
      </select>
      <button className="btn ghost sm" aria-pressed={alpha} onClick={() => setAlpha(!alpha)}>
        {alpha ? <ArrowDownAZ size={14} /> : <ArrowDownWideNarrow size={14} />}
        {alpha ? bt('bot.library.sortName') : bt('bot.library.sortRecent')}
      </button>
    </div>
    {!matches.length && <div className="bot-empty"><FolderOpen size={22} />
      {materials.busy || deliveries.busy ? bt('bot.common.loading') :
        items.length ? bt('bot.library.noMatchingItems') : bot
          ? bt('bot.library.emptyBot')
          : bt('bot.library.emptyGroup')}
    </div>}
    <div>
      {matches.map(item => {
        const Icon = item.changes ? FileDiff : item.doc ? materialIcons[item.doc.kind as keyof typeof materialIcons] ?? FileCheck2 : FileCheck2;
        return <button key={item.key} className="bot-entry" onClick={() => setPreview(item)}>
          <span className="bot-row"><Icon size={15} /><strong className="bot-cut">{item.title}</strong>
            <ChevronRight size={13} /></span>
          <span className="bot-cut">{item.excerpt || item.doc?.source}</span>
          <time>{new Date(item.date).toLocaleString(locale)}{item.doc && ' · v' + item.doc.version}</time>
        </button>;
      })}
    </div>
    {materials.error && <span role="alert">{materials.error}</span>}
    {materials.more && <button className="btn sm" disabled={materials.busy} onClick={materials.next}>
      {materials.error ? bt('bot.library.retryMaterials') : bt('bot.library.moreMaterials')}</button>}
    {deliveries.error && <span role="alert">{deliveries.error}</span>}
    {deliveries.more && <button className="btn sm" disabled={deliveries.busy} onClick={deliveries.next}>
      {deliveries.error ? bt('bot.library.retryResults') : bt('bot.library.moreResults')}</button>}
    {draft && <MaterialEditor initial={draft} close={() => setDraft(undefined)} allowLinks={allowLinks} save={save} />}
    {preview && (preview.doc
      ? <MaterialPreview item={preview.doc} sdk={sdk} allowLinks={allowLinks} save={save} close={() => setPreview(undefined)} />
      : <Modal title={preview.title} close={() => setPreview(undefined)}>
        <div className="bot-form bot-stack">
          <time>{new Date(preview.date).toLocaleString(locale)}</time>
          {preview.changes
            ? <FileChanges files={currentChanges?.changes} />
            : <pre className="bot-material-text"><MathText text={preview.excerpt} /></pre>}
        </div>
        <footer className="bot-row">
          {bot && !preview.changes && <button className="btn sm" onClick={() => edit(preview)}>{bt('bot.library.saveAsPage')}</button>}
          {preview.task && <button className="btn sm" onClick={() => { if (preview.task) inspect(preview.task); }}>
            {bt('bot.exchange.viewTask')}</button>}
        </footer>
      </Modal>)}
  </div>;
}
