import type { RightbarLayoutProps, RightbarLocation } from '@agistack/plugin-ui-sdk';
import { clamp, emptyPanel, guideId, reconcile, type Layout, type Region, type Tab } from './layout';

export interface Preferences {
  rows: number;
  order: string[];
  hidden: string[];
}

export const defaults: Preferences = { rows: 6, order: [], hidden: [] };
const key = (identity: string, session?: string | null) =>
  'agistack.rightbar.v2.' + JSON.stringify(session === undefined ? [identity] : [identity, session]);

function read(name: string, saved?: string | null) {
  try { return JSON.parse((saved === undefined ? localStorage.getItem(name) : saved) ?? 'null'); }
  catch { return null; }
}

type Save = NonNullable<RightbarLayoutProps['persisted']>['saveLayout'];

async function write(name: string, value: unknown, save?: Save) {
  try {
    const json = JSON.stringify(value);
    if (save) return (await save(json)) !== false;
    localStorage.setItem(name, json);
    return true;
  } catch { return false; }
}

const text = (value: unknown) => typeof value === 'string' && value.length <= 8192 ? value : undefined;
const numeric = (n: unknown, fallback: number, min: number, max: number): number =>
  typeof n === 'number' && Number.isFinite(n) ? clamp(n, min, max) : fallback;
const ids = (value: unknown): string[] =>
  Array.isArray(value) ? Array.from(new Set(value.filter(id => !!text(id)))) : [];

export function loadPreferences(identity: string, saved?: string | null): Preferences {
  const raw = read(key(identity), saved);
  return { rows: Math.round(numeric(raw?.rows, defaults.rows, 1, 12)), order: ids(raw?.order), hidden: ids(raw?.hidden) };
}

export function savePreferences(identity: string, prefs: Preferences, save?: Save) {
  return write(key(identity), prefs, save);
}

// Navigation is intentionally narrow. Arbitrary plugin props, titles, editor
// contents, input, scrollback, and closed-tab history are memory-only.
function navigation(raw: unknown) {
  if (!raw || typeof raw !== 'object') return;
  const params = raw as Record<string, unknown>;
  const safe: Record<string, string> = {};
  for (const name of ['path', 'folderRoot', 'terminalId']) {
    const value = text(params[name]);
    if (value) safe[name] = value;
  }
  return Object.keys(safe).length ? safe : undefined;
}

function parseTabs(raw: unknown): Tab[] {
  if (!Array.isArray(raw)) return [];
  const tabs: Tab[] = [];
  const seen = new Set<string>();
  for (const value of raw) {
    const id = text(value?.id);
    const entryId = text(value?.entryId);
    const location: RightbarLocation = value?.location;
    if (!id || id.startsWith('guide:') || seen.has(id) || !entryId || !['right', 'bottom', 'float'].includes(location)) continue;
    seen.add(id);
    const params = navigation(value.params);
    const bounds = value.bounds ? {
      x: numeric(value.bounds.x, 24, 0, 32768),
      y: numeric(value.bounds.y, 48, 0, 32768),
      width: numeric(value.bounds.width, 500, 300, 8192),
      height: numeric(value.bounds.height, 430, 180, 8192),
    } : undefined;
    tabs.push({
      id, entryId, location, params, contentId: text(value.contentId),
      title: params?.path?.split(/[\\/]/).pop(), revision: 1,
      bounds, pinned: value.pinned === true,
    });
  }
  return tabs;
}

export function loadLayout(identity: string, session: string | null, saved?: string | null): Layout {
  const raw = read(key(identity, session), saved);
  // Older layouts were shared between identities. Restore only geometry.
  const legacy = raw || saved !== undefined ? null : read('agistack.rightbar.v1.' + (session ?? 'default'));
  const tabs = parseTabs(raw?.tabs);
  const panel = (region: Region) => {
    const item = raw?.[region];
    if (!item) return { ...emptyPanel(region), open: region === 'right' && legacy?.expanded === true };
    return reconcile({
      open: item.open === true,
      axis: item.axis === 'columns' || item.axis === 'rows' ? item.axis : 'auto',
      active: text(item.active) ?? guideId(region),
      side: text(item.side) ?? null,
      ratio: numeric(item.ratio, 0.5, 0.25, 0.75),
    }, region, tabs);
  };
  return {
    tabs, closed: [], right: panel('right'), bottom: panel('bottom'),
    recent: raw?.recent === 'bottom' || raw?.recent === 'float' ? raw.recent : 'right',
    width: numeric(raw?.width ?? read('agistack.layout.rightWidth'), 460, 300, 8192),
    height: numeric(raw?.height, 288, 156, 8192),
    fullscreen: false,
  };
}

export function storeLayout(identity: string, session: string | null, state: Layout, save?: Save) {
  const { right, bottom, recent, width, height } = state;
  const tabs = state.tabs.map(({ id, entryId, location, params, contentId, bounds, pinned }) =>
    ({ id, entryId, location, params: navigation(params), contentId: text(contentId), bounds, pinned }));
  return write(key(identity, session), { right, bottom, recent, width, height, tabs }, save);
}
