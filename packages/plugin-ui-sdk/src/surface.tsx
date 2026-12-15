import { createContext, useContext, type ReactNode } from 'react';

export interface OutletProps<P> {
  name: string;
  props: P;
  inline?: boolean;
  matchKey?: string;
  fallback?: ReactNode;
  children?: ReactNode;
}

export interface UiSurface {
  readonly i18n: {
    readonly locale: string;
    t(key: string, params?: Record<string, string | number>): string;
    formatDuration(ms: number): string;
    formatRelativeTime(timestampMs: number): string;
  };
  readonly Outlet: <P>(props: OutletProps<P>) => ReactNode;
}

const Surface = createContext<UiSurface>({
  i18n: {
    locale: 'en', t: key => key, formatDuration: ms => String(ms) + 'ms',
    formatRelativeTime: ts => new Date(ts).toLocaleString(),
  },
  Outlet: ({ children, fallback }) => children ?? fallback ?? null,
});

export const UiSurfaceProvider = Surface.Provider;
export const useI18n = () => useContext(Surface).i18n;

/** Render contributions through the Host, without exposing its mutable registry. */
export function SlotHost<P>(props: OutletProps<P>) {
  const { Outlet } = useContext(Surface);
  return <Outlet {...props} />;
}
