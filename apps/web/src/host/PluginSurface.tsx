import { useMemo, type ReactNode } from 'react';
import { UiSurfaceProvider, type UiSurface } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@/i18n/localeRuntime';
import { SlotHost } from '@/slots/SlotRegistry';

export function PluginSurface({ children }: { children: ReactNode }) {
  const { locale, t, formatDuration, formatRelativeTime } = useI18n();
  const surface = useMemo<UiSurface>(() => ({
    i18n: { locale, t, formatDuration, formatRelativeTime },
    Outlet: SlotHost,
  }), [locale, t, formatDuration, formatRelativeTime]);
  return <UiSurfaceProvider value={surface}>{children}</UiSurfaceProvider>;
}
