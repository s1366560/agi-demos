import { localeRuntime } from '@/i18n/localeRuntime';
import { displayText } from './displayText';
import type { PluginNotice } from '@agistack/plugin-ui-sdk';

interface Origin {
  source: string;
  owner: number;
  key: string;
}

type Current = Origin & PluginNotice;
type RecordEntry = Origin & { title: string; time: number; detail?: string };
interface Snapshot {
  current: Current[];
  recent: RecordEntry[];
}

export function isLocal(item: PluginNotice & {source?:string}, view: string | undefined,
  session: string | null, overlaySource?: string) {
  if (overlaySource && item.source !== overlaySource) return false;
  return !!view && (item.inline === true || (!!item.suppressWhenVisible && item.viewId === view)) &&
    (item.sessionId === undefined || item.sessionId === session);
}

/** Group only distinguishable actions from the same authorized source and session. */
export function groupIssues(items: Current[]) {
  const groups = new Map<string, Current[]>();
  for (const item of items) {
    const group = item.sessionId && item.detail
      ? JSON.stringify([item.owner, item.viewId, item.sessionId, item.context, item.title]) : item.key;
    const rows = groups.get(group);
    if (rows) rows.push(item);
    else groups.set(group, [item]);
  }
  return Array.from(groups, ([id, rows]) => ({ id, rows, first: rows[0] }));
}

/** One in-memory store per authenticated shell and grant set. The SDK owns
 * its keys, so an old lease cannot remove or invoke its replacement's issue. */
export class NotificationStore {
  private sequence = 0;
  private snapshot: Snapshot = { current: [], recent: [] };
  private listeners = new Set<() => void>();
  read = () => this.snapshot;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };

  private set(next: Snapshot) {
    this.snapshot = next;
    this.listeners.forEach(fn => fn());
  }

  private record(source: string, title: string, resolved?: Current) {
    const owner = resolved?.owner ?? 0;
    const current = resolved ? this.snapshot.current.filter(item => item !== resolved) : this.snapshot.current;
    const recent = this.snapshot.recent;
    const first = recent[0];
    const repeat = !resolved && first?.owner === owner && first.source === source && first.title === title;
    const entry = { source, owner, title, detail: resolved?.detail, key: String(++this.sequence), time: Date.now() };
    this.set({ current, recent: [entry, ...recent.slice(repeat ? 1 : 0)].slice(0, 30) });
  }

  remember(source: string, title: string) {
    const label = displayText(title);
    if (label) this.record(source, label);
  }

  connect(source: string, signal: AbortSignal) {
    const owner = ++this.sequence;
    const keyFor = (id: string) => owner + ':' + id;
    signal.addEventListener('abort', () => {
      const { current, recent } = this.snapshot;
      const keep = (item: Origin) => item.owner !== owner;
      if (current.every(keep) && recent.every(keep)) return;
      this.set({ current: current.filter(keep), recent: recent.filter(keep) });
    }, { once:true });

    return {
      publishNotice: (notice: PluginNotice) => {
        if (signal.aborted || typeof notice?.id !== 'string' || !notice.id || typeof notice.title !== 'string' || !notice.title.trim()) return;
        const { id, viewId, sessionId, suppressWhenVisible, action } = notice;
        const key = keyFor(id);
        const label = displayText(action?.label);
        const item: Current = {
          key, source, owner, id, title: displayText(notice.title) || localeRuntime.translate('notice.attention'),
          detail: displayText(notice.detail), context: displayText(notice.context),
          viewId, sessionId, suppressWhenVisible, inline: notice.inline === true,
          action: action && label && typeof action.run === 'function' ? {
            label,
            run: () => {
              if (!signal.aborted && this.snapshot.current.includes(item)) return action.run();
            },
          } : undefined,
        };
        this.set({ ...this.snapshot, current: [item, ...this.snapshot.current.filter(i => i.key !== key)] });
      },
      withdrawNotice: (id: string, reason?: 'resolved' | 'removed') => {
        if (signal.aborted) return;
        const item = this.snapshot.current.find(i => i.key === keyFor(id));
        if (!item) return;
        if (reason === 'resolved') this.record(source, item.title, item);
        else this.set({ ...this.snapshot, current: this.snapshot.current.filter(i => i !== item) });
      },
    };
  }
}
