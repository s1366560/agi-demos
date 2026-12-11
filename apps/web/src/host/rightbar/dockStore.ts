import { create } from 'zustand';

export type RightbarTabKind = 'files' | 'changes' | 'terminal' | 'preview' | 'plan' | 'guide' | (string & {});

export interface RightbarTab {
  id: string;
  kind: RightbarTabKind;
  title: string;
  closable: boolean;
  params?: Record<string, unknown>;
  revision: number;
}

export interface SessionDockState {
  expanded: boolean;
  fullscreen: boolean;
  split: boolean;
  tabs: RightbarTab[];
  activeTabId: string;
  secondaryTabId: string | null;
}

const DEFAULT_DOCK: SessionDockState = {
  expanded: false,
  fullscreen: false,
  split: false,
  tabs: [
    { id: 'tab:files', kind: 'files', title: 'Files', closable: false, revision: 0 },
    { id: 'tab:changes', kind: 'changes', title: 'Changes', closable: true, revision: 0 },
    { id: 'tab:terminal', kind: 'terminal', title: 'Terminal', closable: true, revision: 0 },
  ],
  activeTabId: 'tab:files',
  secondaryTabId: null,
};

const STORAGE_PREFIX = 'agistack.rightbar.v1.';
const persistedDockCache = new Map<string, SessionDockState>();

function loadPersistedDock(sessionId: string): SessionDockState {
  const cached = persistedDockCache.get(sessionId);
  if (cached) return cached;
  try {
    if (typeof localStorage === 'undefined') return DEFAULT_DOCK;
    const raw = localStorage.getItem(`${STORAGE_PREFIX}${sessionId}`);
    if (!raw) return DEFAULT_DOCK;
    const parsed = JSON.parse(raw) as Partial<SessionDockState>;
    if (!Array.isArray(parsed.tabs) || parsed.tabs.length === 0) return DEFAULT_DOCK;
    const activeValid = parsed.tabs.some((t) => t.id === parsed.activeTabId);
    const hydrated: SessionDockState = {
      expanded: Boolean(parsed.expanded),
      fullscreen: false,
      split: Boolean(parsed.split && parsed.tabs.length >= 2),
      tabs: parsed.tabs,
      activeTabId: activeValid && parsed.activeTabId ? parsed.activeTabId : parsed.tabs[0].id,
      secondaryTabId:
        parsed.secondaryTabId && parsed.tabs.some((t) => t.id === parsed.secondaryTabId)
          ? parsed.secondaryTabId
          : null,
    };
    persistedDockCache.set(sessionId, hydrated);
    return hydrated;
  } catch {
    return DEFAULT_DOCK;
  }
}

function savePersistedDock(sessionId: string, state: SessionDockState): void {
  persistedDockCache.set(sessionId, state);
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(`${STORAGE_PREFIX}${sessionId}`, JSON.stringify(state));
    }
  } catch {
    // Ignore storage quota errors
  }
}

export interface RightbarDockStore {
  bySession: Record<string, SessionDockState>;
  getSessionDock: (sessionId: string) => SessionDockState;
  setExpanded: (sessionId: string, expanded: boolean) => void;
  toggleExpanded: (sessionId: string) => void;
  toggleFullscreen: (sessionId: string) => void;
  toggleSplit: (sessionId: string) => void;
  selectTab: (sessionId: string, tabId: string, target?: 'primary' | 'secondary') => void;
  openTab: (
    sessionId: string,
    spec: {
      id?: string;
      kind: RightbarTabKind;
      title: string;
      multiple?: boolean;
      closable?: boolean;
      params?: Record<string, unknown>;
    },
  ) => string;
  openFilePreview: (sessionId: string, path: string, line?: number) => void;
  openChangesReview: (sessionId: string, path?: string) => void;
  closeTab: (sessionId: string, tabId: string) => void;
  reset: () => void;
}

function resolveDock(
  bySession: Record<string, SessionDockState>,
  sessionId: string,
): SessionDockState {
  return bySession[sessionId] ?? loadPersistedDock(sessionId);
}

export const useRightbarStore = create<RightbarDockStore>((set, get) => ({
  bySession: {},

  getSessionDock: (sessionId) => resolveDock(get().bySession, sessionId),

  setExpanded: (sessionId, expanded) =>
    set((s) => {
      const cur = resolveDock(s.bySession, sessionId);
      const next: SessionDockState = {
        ...cur,
        expanded,
        fullscreen: expanded ? cur.fullscreen : false,
      };
      savePersistedDock(sessionId, next);
      return { bySession: { ...s.bySession, [sessionId]: next } };
    }),

  toggleExpanded: (sessionId) => {
    const cur = resolveDock(get().bySession, sessionId);
    get().setExpanded(sessionId, !cur.expanded);
  },

  toggleFullscreen: (sessionId) =>
    set((s) => {
      const cur = resolveDock(s.bySession, sessionId);
      const next: SessionDockState = {
        ...cur,
        expanded: true,
        fullscreen: !cur.fullscreen,
      };
      savePersistedDock(sessionId, next);
      return { bySession: { ...s.bySession, [sessionId]: next } };
    }),

  toggleSplit: (sessionId) =>
    set((s) => {
      const cur = resolveDock(s.bySession, sessionId);
      if (cur.split) {
        const next: SessionDockState = { ...cur, split: false, secondaryTabId: null };
        savePersistedDock(sessionId, next);
        return { bySession: { ...s.bySession, [sessionId]: next } };
      }
      const other = cur.tabs.find((t) => t.id !== cur.activeTabId);
      const tabs = other
        ? cur.tabs
        : [
            ...cur.tabs,
            {
              id: 'tab:changes',
              kind: 'changes' as const,
              title: 'Changes',
              closable: true,
              revision: 0,
            },
          ];
      const secondaryId = other ? other.id : 'tab:changes';
      const next: SessionDockState = {
        ...cur,
        expanded: true,
        split: true,
        tabs,
        secondaryTabId: secondaryId,
      };
      savePersistedDock(sessionId, next);
      return { bySession: { ...s.bySession, [sessionId]: next } };
    }),

  selectTab: (sessionId, tabId, target = 'primary') =>
    set((s) => {
      const cur = resolveDock(s.bySession, sessionId);
      if (!cur.tabs.some((t) => t.id === tabId)) return s;
      const next: SessionDockState =
        target === 'secondary'
          ? { ...cur, expanded: true, split: true, secondaryTabId: tabId }
          : { ...cur, expanded: true, activeTabId: tabId };
      savePersistedDock(sessionId, next);
      return { bySession: { ...s.bySession, [sessionId]: next } };
    }),

  openTab: (sessionId, spec) => {
    const cur = resolveDock(get().bySession, sessionId);
    let targetId = spec.id ?? `tab:${spec.kind}`;
    let nextTabs: RightbarTab[];

    if (spec.multiple) {
      targetId = `${targetId}:${Date.now().toString(36)}`;
      nextTabs = [
        ...cur.tabs,
        {
          id: targetId,
          kind: spec.kind,
          title: spec.title,
          closable: spec.closable ?? true,
          params: spec.params,
          revision: 1,
        },
      ];
    } else {
      const existing = cur.tabs.find((t) => t.id === targetId || t.kind === spec.kind);
      if (existing) {
        targetId = existing.id;
        nextTabs = cur.tabs.map((t) =>
          t.id === existing.id
            ? {
                ...t,
                title: spec.title || t.title,
                params: spec.params ?? t.params,
                revision: t.revision + 1,
              }
            : t,
        );
      } else {
        nextTabs = [
          ...cur.tabs,
          {
            id: targetId,
            kind: spec.kind,
            title: spec.title,
            closable: spec.closable ?? true,
            params: spec.params,
            revision: 1,
          },
        ];
      }
    }

    const next: SessionDockState = {
      ...cur,
      expanded: true,
      tabs: nextTabs,
      activeTabId: targetId,
    };
    savePersistedDock(sessionId, next);
    set((s) => ({ bySession: { ...s.bySession, [sessionId]: next } }));
    return targetId;
  },

  openFilePreview: (sessionId, path, line) => {
    const clean = path.replace(/^@/, '').trim();
    const parts = clean.split(/[\\/]/);
    const label = parts[parts.length - 1] || clean;
    get().openTab(sessionId, {
      id: 'tab:files',
      kind: 'files',
      title: label,
      closable: false,
      params: { path: clean, line: line ?? null },
    });
  },

  openChangesReview: (sessionId, path) => {
    get().openTab(sessionId, {
      id: 'tab:changes',
      kind: 'changes',
      title: 'Changes',
      closable: true,
      params: path ? { path } : undefined,
    });
  },

  closeTab: (sessionId, tabId) =>
    set((s) => {
      const cur = resolveDock(s.bySession, sessionId);
      const target = cur.tabs.find((t) => t.id === tabId);
      if (!target || !target.closable) return s;
      const remaining = cur.tabs.filter((t) => t.id !== tabId);
      if (remaining.length === 0) {
        const next: SessionDockState = {
          ...DEFAULT_DOCK,
          expanded: false,
        };
        savePersistedDock(sessionId, next);
        return { bySession: { ...s.bySession, [sessionId]: next } };
      }
      const nextActive =
        cur.activeTabId === tabId ? remaining[remaining.length - 1].id : cur.activeTabId;
      const nextSecondary =
        cur.secondaryTabId === tabId
          ? (remaining.find((t) => t.id !== nextActive)?.id ?? null)
          : cur.secondaryTabId;
      const next: SessionDockState = {
        ...cur,
        tabs: remaining,
        activeTabId: nextActive,
        split: cur.split && nextSecondary !== null,
        secondaryTabId: nextSecondary,
      };
      savePersistedDock(sessionId, next);
      return { bySession: { ...s.bySession, [sessionId]: next } };
    }),

  reset: () => {
    persistedDockCache.clear();
    set({ bySession: {} });
  },
}));
