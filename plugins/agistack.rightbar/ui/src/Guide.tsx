import { useEffect, useRef, useState } from 'react';
import {
  ChevronDown, ChevronRight, ChevronUp, Ellipsis, Eye, EyeOff, GripVertical, PanelBottom, PanelRight,
  RotateCcw, SlidersHorizontal,
} from 'lucide-react';
import type { RightbarEntry } from '@agistack/plugin-ui-sdk';
import { clamp, guideId, type Region } from './layout';
import { defaults } from './storage';
import { EntryIcon, suffix, Tool, useSize, useWorkspace } from './ui';

function Settings({ items, done }: { items: RightbarEntry[]; done: () => void }) {
  const { t, prefs, setPrefs, port, layout, issues } = useWorkspace();
  const { switching } = issues;
  const drag = useRef<string | null>(null);
  const move = (index: number, step: number) => {
    const local = items.map(item => item.id);
    local.splice(index + step, 0, ...local.splice(index, 1));
    // Keep the slots of disabled plugins and of tools that can't dock here.
    const visible = new Set(local);
    const previous = new Set([...prefs.order, ...port.entries.map(entry => entry.id)]);
    let i = 0;
    const order = [...previous].map(id => visible.has(id) ? local[i++] : id);
    setPrefs({ ...prefs, order });
  };
  return <div className="rb-settings" data-testid="rightbar-settings">
    <div className="rb-line">
      <h3>{t.settings}</h3>
      <button type="button" className="rb-link" onClick={done}>{t.done}</button>
    </div>
    {issues.dirty && <div className="rb-line">
      <small role="alert">{t.unsaved}</small>
      <button type="button" className="rb-link" disabled={issues.saving}
        onClick={issues.saveAgain}>{t.saveAgain}</button>
    </div>}
    <label className="rb-line">
      <span>{t.rows}</span>
      <input type="number" min={1} max={12} value={prefs.rows}
        onChange={event => setPrefs({ ...prefs, rows: clamp(Math.round(Number(event.target.value)), 1, 12) })} />
    </label>
    {items.map((entry, index) => {
      const hidden = prefs.hidden.includes(entry.id);
      return <div key={entry.id} className="rb-line rb-pref" data-faded={hidden}
        data-testid={'rightbar-preference-' + suffix(entry.id)} draggable
        onDragStart={event => {
          drag.current = entry.id;
          event.dataTransfer.effectAllowed = 'move';
          event.dataTransfer.setData('application/x-agistack-guide', entry.id);
        }}
        onDragOver={event => { if (drag.current) event.preventDefault(); }}
        onDragEnd={() => { drag.current = null; }}
        onDrop={event => {
          const from = items.findIndex(item => item.id === drag.current);
          if (from < 0) return;
          event.preventDefault();
          move(from, index - from);
          drag.current = null;
        }}>
        <GripVertical size={14} aria-hidden="true" />
        <EntryIcon entry={entry} />
        <span className="rb-label">{entry.title}</span>
        <Tool title={t.up + ' ' + entry.title} disabled={!index} onClick={() => move(index, -1)}>
          <ChevronUp size={15} />
        </Tool>
        <Tool title={t.down + ' ' + entry.title} disabled={index === items.length - 1} onClick={() => move(index, 1)}>
          <ChevronDown size={15} />
        </Tool>
        <Tool title={(hidden ? t.show : t.hide) + ' ' + entry.title} aria-pressed={!hidden} onClick={() => setPrefs({
          ...prefs, hidden: hidden ? prefs.hidden.filter(id => id !== entry.id) : [...prefs.hidden, entry.id],
        })}>
          {hidden ? <EyeOff size={15} /> : <Eye size={15} />}
        </Tool>
      </div>;
    })}
    <button type="button" className="rb-link rb-reset" onClick={() => setPrefs(defaults)}>
      <RotateCcw size={13} /> {t.reset}
    </button>
    {port.usePublishedLayout && <>
      <button type="button" className="rb-link" data-testid="rightbar-use-published"
        disabled={layout.tabs.length > 0 || switching === 'pending'}
        onClick={issues.usePublished}>{t.published}</button>
      {layout.tabs.length > 0 && <small>{t.busy}</small>}
      {switching === 'failed' && <small role="alert">{t.failed}</small>}
    </>}
  </div>;
}

function Card({ entry, region }: { entry: RightbarEntry; region: Region }) {
  const { port, model } = useWorkspace();
  const open = () => model.openFromGuide(entry, region);
  return <button type="button" className="rb-card" onClick={open} data-testid={'rightbar-guide-' + suffix(entry.id)}>
    <span className="rb-icon"><EntryIcon entry={entry} size={19} /></span>
    <span className="rb-card-text">
      <strong>{entry.title}</strong>
      {entry.hasGuide && <small>{port.renderTab(entry.id, {
        id: guideId(region), revision: 0, visible: true, update: () => {},
      }, 'guide')}</small>}
      {entry.description && <small>{entry.description}</small>}
    </span>
    <ChevronRight size={15} />
  </button>;
}

function useColumns(width: number) {
  const { sdk } = useWorkspace();
  const [layout, setLayout] = useState<{ width: number; count: number }>();
  useEffect(() => {
    if (width <= 0) return;
    let active = true;
    const timer = setTimeout(() => {
      void sdk.routes.fetch<number>('/layout?width=' + width).then(count => {
        if (active && Number.isInteger(count) && count >= 1 && count <= 3) setLayout({ width, count });
      }).catch(() => { /* Keep the local layout during a temporary outage. */ });
    }, 100);
    return () => { active = false; clearTimeout(timer); };
  }, [sdk, width]);
  return layout?.width === width ? layout.count : (width >= 552 ? 2 : 1);
}

export function Guide({ region }: { region: Region }) {
  const { t, prefs, port, issues } = useWorkspace();
  const ref = useRef<HTMLDivElement>(null);
  const { width, height } = useSize(ref);
  const [expanded, setExpanded] = useState(false);
  const editing = issues.editing === region;
  const rank = new Map(prefs.order.map((id, i) => [id, i]));
  const sorted = [...port.entries].sort((a, b) =>
    (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity) ||
    a.order - b.order || a.id.localeCompare(b.id));
  const available = region === 'right' ? sorted : sorted.filter(item => item.locations.includes('bottom'));
  const items = available.filter(item => !prefs.hidden.includes(item.id));
  const columns = useColumns(width);
  const capacity = columns * prefs.rows;
  const shown = items.slice(0, expanded ? undefined : capacity);
  const RegionIcon = region === 'right' ? PanelRight : PanelBottom;
  return <div ref={ref} className="rb-guide" data-testid="rightbar-guide" data-short={height > 0 && height < 190}>
    {editing ? <Settings items={available} done={() => issues.edit(undefined)} /> : !available.length ? <div className="rb-start rb-empty" role="status">
      <RegionIcon size={24} aria-hidden="true" />
      <h3>{t.empty}</h3>
      <p>{t.install}</p>
    </div> :
      <div className="rb-start">
        <div className="rb-kicker">
          <RegionIcon size={15} />
          {region === 'right' ? t.workspace : t.bottomWorkspace}
        </div>
        <div className="rb-line">
          <h3>{t.cardTitle} <small>({shown.length} / {items.length})</small></h3>
          <Tool title={t.settings} data-testid="rightbar-settings-btn" onClick={() => issues.edit(region)}>
            <SlidersHorizontal size={15} />
          </Tool>
        </div>
        <div className="rb-cards" style={{ gridTemplateColumns: 'repeat(' + columns + ', minmax(0, 1fr))' }}>
          {shown.map(item => <Card key={item.id} entry={item} region={region} />)}
        </div>
        {items.length === 0 && <p>{t.hidden}</p>}
        {items.length > capacity && <button type="button" className="rb-link" onClick={() => setExpanded(!expanded)}>
          {expanded ? <ChevronUp size={15} /> : <Ellipsis size={15} />}
          {expanded ? t.less : t.more + ' (' + (items.length - capacity) + ')'}
        </button>}
      </div>}
  </div>;
}
