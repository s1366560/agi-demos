import { useSyncExternalStore } from 'react';

export type ThemePreference = 'light' | 'dark' | 'system';
export type ResolvedTheme = 'light' | 'dark';
export type TimelineDensity = 'compact' | 'standard' | 'detailed' | 'verbose';
export type CollapseTiming = 'on_completion' | 'on_next_input';
export type FoldedRepliesMode = 'all' | 'final';

export interface FontSizes {
  text: number;
  code: number;
  terminal: number;
}

export interface HostUiPreferencesSnapshot {
  preference: ThemePreference;
  resolved: ResolvedTheme;
  fontSizes: FontSizes;
  timelineDensity: TimelineDensity;
  collapseTiming: CollapseTiming;
  autoCollapseTurns: boolean;
  foldedReplies: FoldedRepliesMode;
  revision: number;
}

const STORAGE_KEYS = {
  theme: 'agistack.theme.preference',
  textSize: 'agistack.font.text',
  codeSize: 'agistack.font.code',
  terminalSize: 'agistack.font.terminal',
  density: 'agistack.timeline.density',
  collapseTiming: 'agistack.timeline.collapseTiming',
  autoCollapse: 'agistack.timeline.autoCollapse',
  foldedReplies: 'agistack.timeline.foldedReplies',
} as const;

function readStorage(key: string): string | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage.getItem(key) : null;
  } catch {
    return null;
  }
}

function writeStorage(key: string, val: string): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(key, val);
    }
  } catch {
    // Ignore storage quota or private-mode errors
  }
}

function clampFont(raw: number, min: number, max: number, fallback: number): number {
  if (!Number.isFinite(raw)) return fallback;
  return Math.min(max, Math.max(min, Math.round(raw * 2) / 2));
}

function detectSystemDark(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return true;
  }
  return window.matchMedia('(prefers-color-scheme: dark)').matches;
}

function resolveTheme(pref: ThemePreference, systemDark: boolean): ResolvedTheme {
  if (pref === 'system') return systemDark ? 'dark' : 'light';
  return pref;
}

function parsePreference(raw: string | null): ThemePreference {
  if (raw === 'light' || raw === 'dark' || raw === 'system') return raw;
  return 'dark';
}

function parseDensity(raw: string | null): TimelineDensity {
  if (raw === 'compact' || raw === 'standard' || raw === 'detailed' || raw === 'verbose') {
    return raw;
  }
  return 'standard';
}

function parseCollapseTiming(raw: string | null): CollapseTiming {
  if (raw === 'on_completion' || raw === 'on_next_input') return raw;
  return 'on_completion';
}

function parseFoldedReplies(raw: string | null): FoldedRepliesMode {
  if (raw === 'all' || raw === 'final') return raw;
  return 'all';
}

/**
 * Host Theme & UI Preferences Runtime.
 *
 * Manages Light/Dark/System theme mode, three independent typography roles
 * (`text`, `code`, `terminal`), and timeline folding preferences. Synchronizes
 * DOM attributes/CSS custom properties, Electron nativeTheme, and notifies
 * subscribers (including `SandboxIframeHost`) without FOUC.
 */
export class ThemeRuntime {
  private listeners = new Set<() => void>();
  private systemDark: boolean;
  private snapshot: HostUiPreferencesSnapshot;
  private mediaQuery: MediaQueryList | null = null;
  private mediaListener: ((e: MediaQueryListEvent) => void) | null = null;

  constructor() {
    this.systemDark = detectSystemDark();
    const preference = parsePreference(readStorage(STORAGE_KEYS.theme));
    const fontSizes: FontSizes = {
      text: clampFont(Number(readStorage(STORAGE_KEYS.textSize) ?? 14), 12, 18, 14),
      code: clampFont(Number(readStorage(STORAGE_KEYS.codeSize) ?? 12.5), 11, 16, 12.5),
      terminal: clampFont(Number(readStorage(STORAGE_KEYS.terminalSize) ?? 12.5), 11, 16, 12.5),
    };
    const timelineDensity = parseDensity(readStorage(STORAGE_KEYS.density));
    const collapseTiming = parseCollapseTiming(readStorage(STORAGE_KEYS.collapseTiming));
    const autoCollapseRaw = readStorage(STORAGE_KEYS.autoCollapse);
    const autoCollapseTurns = autoCollapseRaw === null ? true : autoCollapseRaw !== 'false';
    const foldedReplies = parseFoldedReplies(readStorage(STORAGE_KEYS.foldedReplies));

    this.snapshot = {
      preference,
      resolved: resolveTheme(preference, this.systemDark),
      fontSizes,
      timelineDensity,
      collapseTiming,
      autoCollapseTurns,
      foldedReplies,
      revision: 0,
    };

    this.attachMediaListener();
    this.applyToDocument();
  }

  private attachMediaListener(): void {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    this.mediaQuery = mq;
    const listener = (ev: MediaQueryListEvent): void => {
      this.systemDark = ev.matches;
      if (this.snapshot.preference === 'system') {
        const nextResolved = resolveTheme('system', this.systemDark);
        if (nextResolved !== this.snapshot.resolved) {
          this.commit({ ...this.snapshot, resolved: nextResolved });
        }
      }
    };
    this.mediaListener = listener;
    if (typeof mq.addEventListener === 'function') {
      mq.addEventListener('change', listener);
    }
  }

  dispose(): void {
    if (this.mediaQuery && this.mediaListener && typeof this.mediaQuery.removeEventListener === 'function') {
      this.mediaQuery.removeEventListener('change', this.mediaListener);
    }
  }

  getSnapshot = (): HostUiPreferencesSnapshot => this.snapshot;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  setPreference(preference: ThemePreference): void {
    writeStorage(STORAGE_KEYS.theme, preference);
    const resolved = resolveTheme(preference, this.systemDark);
    this.commit({ ...this.snapshot, preference, resolved });
  }

  setFontSize(role: keyof FontSizes, px: number): void {
    const bounds: Record<keyof FontSizes, [number, number, number]> = {
      text: [12, 18, 14],
      code: [11, 16, 12.5],
      terminal: [11, 16, 12.5],
    };
    const [min, max, fallback] = bounds[role];
    const nextPx = clampFont(px, min, max, fallback);
    const keyMap: Record<keyof FontSizes, string> = {
      text: STORAGE_KEYS.textSize,
      code: STORAGE_KEYS.codeSize,
      terminal: STORAGE_KEYS.terminalSize,
    };
    writeStorage(keyMap[role], String(nextPx));
    this.commit({
      ...this.snapshot,
      fontSizes: { ...this.snapshot.fontSizes, [role]: nextPx },
    });
  }

  setTimelineDensity(timelineDensity: TimelineDensity): void {
    writeStorage(STORAGE_KEYS.density, timelineDensity);
    this.commit({ ...this.snapshot, timelineDensity });
  }

  setCollapseTiming(collapseTiming: CollapseTiming): void {
    writeStorage(STORAGE_KEYS.collapseTiming, collapseTiming);
    this.commit({ ...this.snapshot, collapseTiming });
  }

  setAutoCollapseTurns(autoCollapseTurns: boolean): void {
    writeStorage(STORAGE_KEYS.autoCollapse, String(autoCollapseTurns));
    this.commit({ ...this.snapshot, autoCollapseTurns });
  }

  setFoldedReplies(foldedReplies: FoldedRepliesMode): void {
    writeStorage(STORAGE_KEYS.foldedReplies, foldedReplies);
    this.commit({ ...this.snapshot, foldedReplies });
  }

  resetDefaults(): void {
    this.setPreference('dark');
    this.setFontSize('text', 14);
    this.setFontSize('code', 12.5);
    this.setFontSize('terminal', 12.5);
    this.setTimelineDensity('standard');
    this.setCollapseTiming('on_completion');
    this.setAutoCollapseTurns(true);
    this.setFoldedReplies('all');
  }

  private commit(next: HostUiPreferencesSnapshot): void {
    this.snapshot = { ...next, revision: this.snapshot.revision + 1 };
    this.applyToDocument();
    for (const listener of this.listeners) {
      listener();
    }
  }

  private applyToDocument(): void {
    if (typeof document === 'undefined') return;
    const root = document.documentElement;
    root.setAttribute('data-theme', this.snapshot.resolved);
    root.setAttribute('data-theme-source', this.snapshot.preference);
    root.style.colorScheme = this.snapshot.resolved;
    root.style.removeProperty('background-color');
    root.style.setProperty('--font-size-text', `${this.snapshot.fontSizes.text}px`);
    root.style.setProperty('--font-size-code', `${this.snapshot.fontSizes.code}px`);
    root.style.setProperty('--font-size-terminal', `${this.snapshot.fontSizes.terminal}px`);

    if (typeof window !== 'undefined' && window.agistackDesktop?.setThemeSource) {
      void window.agistackDesktop.setThemeSource(this.snapshot.preference).catch(() => {});
    }
  }
}

export const themeRuntime = new ThemeRuntime();

export function useTheme(): HostUiPreferencesSnapshot {
  return useSyncExternalStore(
    themeRuntime.subscribe,
    themeRuntime.getSnapshot,
    themeRuntime.getSnapshot,
  );
}
