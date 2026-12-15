import { useSyncExternalStore } from 'react';

export type ThemePreference = 'light' | 'dark' | 'system';
export type ResolvedTheme = 'light' | 'dark';

export interface FontSizes {
  text: number;
  code: number;
  terminal: number;
}

export interface HostUiPreferencesSnapshot {
  preference: ThemePreference;
  resolved: ResolvedTheme;
  fontSizes: FontSizes;
  revision: number;
}

const STORAGE_KEYS = {
  theme: 'agistack.theme.preference',
  textSize: 'agistack.font.text',
  codeSize: 'agistack.font.code',
  terminalSize: 'agistack.font.terminal',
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

/**
 * Host Theme & UI Preferences Runtime.
 *
 * Manages Light/Dark/System theme mode, three independent typography roles
 * (`text`, `code`, `terminal`). Synchronizes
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

    this.snapshot = {
      preference,
      resolved: resolveTheme(preference, this.systemDark),
      fontSizes,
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

  resetDefaults(): void {
    this.setPreference('dark');
    this.setFontSize('text', 14);
    this.setFontSize('code', 12.5);
    this.setFontSize('terminal', 12.5);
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
