import { useCallback, useSyncExternalStore } from 'react';

import { EN_DICTIONARY, type I18nKey } from '@/i18n/dictionaries/en';
import { ZH_CN_DICTIONARY } from '@/i18n/dictionaries/zh-CN';

export type { I18nKey };

export interface LocaleDescriptor {
  id: string;
  label: string;
  fallback: string;
}

export interface LocaleSnapshot {
  active: string;
  locales: readonly LocaleDescriptor[];
  revision: number;
}

export type TranslationParams = Record<string, string | number>;

const STORAGE_KEY = 'agistack.locale';
const FALLBACK_LOCALE = 'en';

function readStoredLocale(): string | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage.getItem(STORAGE_KEY) : null;
  } catch {
    return null;
  }
}

function writeStoredLocale(locale: string): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(STORAGE_KEY, locale);
    }
  } catch {
    // Ignore storage errors
  }
}

function interpolate(template: string, params?: TranslationParams): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, name: string) =>
    Object.prototype.hasOwnProperty.call(params, name) ? String(params[name]) : match,
  );
}

/**
 * Zero-dependency typed i18n runtime inspired by `deepseek-harness/packages/client/locale`.
 *
 * Supports built-in `en` and `zh-CN` dictionaries plus dynamic language packs
 * and plugin-contributed translation namespaces with deterministic fallback
 * (`active -> descriptor.fallback -> en -> key`).
 */
export class LocaleRuntime {
  private readonly descriptors = new Map<string, LocaleDescriptor>();
  private readonly dictionaries = new Map<string, Map<string, string>>();
  private readonly listeners = new Set<() => void>();
  private snapshot: LocaleSnapshot;

  constructor() {
    this.descriptors.set('en', { id: 'en', label: 'English', fallback: 'en' });
    this.descriptors.set('zh-CN', { id: 'zh-CN', label: '简体中文', fallback: 'en' });
    this.dictionaries.set('en', new Map(Object.entries(EN_DICTIONARY)));
    this.dictionaries.set('zh-CN', new Map(Object.entries(ZH_CN_DICTIONARY)));

    const initial = this.detectInitialLocale();
    this.snapshot = {
      active: initial,
      locales: Array.from(this.descriptors.values()),
      revision: 0,
    };
    this.syncDocumentLanguage();
  }

  private detectInitialLocale(): string {
    const stored = readStoredLocale();
    if (stored && this.descriptors.has(stored)) {
      return stored;
    }
    if (typeof navigator !== 'undefined') {
      const candidates = [
        ...(Array.isArray(navigator.languages) ? navigator.languages : []),
        navigator.language,
      ].filter((v): v is string => typeof v === 'string' && v.length > 0);

      for (const cand of candidates) {
        const lower = cand.toLowerCase();
        for (const id of this.descriptors.keys()) {
          if (id.toLowerCase() === lower) return id;
        }
        const primary = lower.split('-')[0];
        if (primary === 'zh' && this.descriptors.has('zh-CN')) return 'zh-CN';
        for (const id of this.descriptors.keys()) {
          if (id.toLowerCase().split('-')[0] === primary) return id;
        }
      }
    }
    return FALLBACK_LOCALE;
  }

  getSnapshot = (): LocaleSnapshot => this.snapshot;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  setLocale(localeId: string): void {
    if (!this.descriptors.has(localeId)) return;
    writeStoredLocale(localeId);
    this.commit(localeId);
  }

  addLanguage(desc: LocaleDescriptor): () => void {
    const safeFallback = this.descriptors.has(desc.fallback) ? desc.fallback : FALLBACK_LOCALE;
    this.descriptors.set(desc.id, { ...desc, fallback: safeFallback });
    if (!this.dictionaries.has(desc.id)) {
      this.dictionaries.set(desc.id, new Map());
    }
    this.commit(this.snapshot.active);
    return () => {
      if (desc.id === 'en' || desc.id === 'zh-CN') return;
      this.descriptors.delete(desc.id);
      this.dictionaries.delete(desc.id);
      const nextActive = this.snapshot.active === desc.id ? FALLBACK_LOCALE : this.snapshot.active;
      this.commit(nextActive);
    };
  }

  registerMessages(localeId: string, entries: Record<string, string>): () => void {
    let dict = this.dictionaries.get(localeId);
    if (!dict) {
      dict = new Map();
      this.dictionaries.set(localeId, dict);
    }
    const addedKeys = Object.keys(entries);
    for (const [k, v] of Object.entries(entries)) {
      dict.set(k, v);
    }
    this.commit(this.snapshot.active);
    return () => {
      const target = this.dictionaries.get(localeId);
      if (!target) return;
      for (const k of addedKeys) {
        target.delete(k);
      }
      this.commit(this.snapshot.active);
    };
  }

  translate(key: I18nKey | (string & {}), params?: TranslationParams): string {
    const visited = new Set<string>();
    let cursor: string | undefined = this.snapshot.active;
    while (cursor && !visited.has(cursor)) {
      visited.add(cursor);
      const dict = this.dictionaries.get(cursor);
      const hit = dict?.get(key);
      if (hit !== undefined) {
        return interpolate(hit, params);
      }
      const next: string | undefined = this.descriptors.get(cursor)?.fallback;
      cursor = next && next !== cursor ? next : undefined;
    }
    const fallbackHit = this.dictionaries.get(FALLBACK_LOCALE)?.get(key);
    return interpolate(fallbackHit ?? key, params);
  }

  formatDuration(ms: number): string {
    const sec = Math.max(0, Math.round(ms / 1000));
    const isZh = this.snapshot.active.startsWith('zh');
    if (sec < 60) {
      return isZh ? `${sec} 秒` : `${sec}s`;
    }
    const mins = Math.floor(sec / 60);
    const rem = sec % 60;
    return isZh ? `${mins} 分 ${rem} 秒` : `${mins}m ${rem}s`;
  }

  formatRelativeTime(timestampMs: number): string {
    if (!timestampMs || timestampMs <= 0) return '';
    const diffSec = Math.round((timestampMs - Date.now()) / 1000);
    const abs = Math.abs(diffSec);
    try {
      const rtf = new Intl.RelativeTimeFormat(this.snapshot.active, { numeric: 'auto' });
      if (abs < 60) return rtf.format(diffSec, 'second');
      if (abs < 3600) return rtf.format(Math.round(diffSec / 60), 'minute');
      if (abs < 86400) return rtf.format(Math.round(diffSec / 3600), 'hour');
      return rtf.format(Math.round(diffSec / 86400), 'day');
    } catch {
      return '';
    }
  }

  formatCompactNumber(value: number): string {
    try {
      return new Intl.NumberFormat(this.snapshot.active, {
        notation: value >= 10_000 ? 'compact' : 'standard',
        maximumFractionDigits: 1,
      }).format(value);
    } catch {
      return String(value);
    }
  }

  private commit(active: string): void {
    this.snapshot = {
      active,
      locales: Array.from(this.descriptors.values()),
      revision: this.snapshot.revision + 1,
    };
    this.syncDocumentLanguage();
    for (const listener of this.listeners) {
      listener();
    }
  }

  private syncDocumentLanguage(): void {
    if (typeof document !== 'undefined') {
      document.documentElement.lang = this.snapshot.active;
      document.title = this.translate('shell.windowTitle');
    }
    if (typeof window !== 'undefined' && window.agistackDesktop?.setLocale) {
      void window.agistackDesktop.setLocale(this.snapshot.active).catch(() => {});
    }
  }
}

export const localeRuntime = new LocaleRuntime();

export function useI18n(): {
  locale: string;
  locales: readonly LocaleDescriptor[];
  setLocale: (id: string) => void;
  t: (key: I18nKey | (string & {}), params?: TranslationParams) => string;
  formatDuration: (ms: number) => string;
  formatRelativeTime: (timestampMs: number) => string;
  formatCompactNumber: (value: number) => string;
} {
  const snap = useSyncExternalStore(
    localeRuntime.subscribe,
    localeRuntime.getSnapshot,
    localeRuntime.getSnapshot,
  );
  // Depend on snap.revision so React.memo children consuming `t` always update on locale switches.
  const t = useCallback(
    (key: I18nKey | (string & {}), params?: TranslationParams) => {
      void snap.revision;
      return localeRuntime.translate(key, params);
    },
    [snap.revision],
  );
  const setLocale = useCallback((id: string) => localeRuntime.setLocale(id), []);
  const formatDuration = useCallback(
    (ms: number) => {
      void snap.revision;
      return localeRuntime.formatDuration(ms);
    },
    [snap.revision],
  );
  const formatRelativeTime = useCallback(
    (ts: number) => {
      void snap.revision;
      return localeRuntime.formatRelativeTime(ts);
    },
    [snap.revision],
  );
  const formatCompactNumber = useCallback(
    (v: number) => {
      void snap.revision;
      return localeRuntime.formatCompactNumber(v);
    },
    [snap.revision],
  );
  return {
    locale: snap.active,
    locales: snap.locales,
    setLocale,
    t,
    formatDuration,
    formatRelativeTime,
    formatCompactNumber,
  };
}
