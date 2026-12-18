import { useMemo, type ReactNode } from 'react';
import { UiSurfaceProvider, type OutletProps, type UiSurface } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@/i18n/localeRuntime';
import { usePackageBindings } from '@/plugins/packages/composition';
import { lookupMessage, translateForPage, type Messages } from '@/plugins/packages/translations';
import { SlotHost } from '@/slots/SlotRegistry';

// Reserved mounts receive live DOM nodes and callbacks from the Host only.
const panelSlots = new Set([
  'workspace.rightbar', 'workspace.bottom', 'rightbar.tab.body', 'rightbar.tab.title', 'rightbar.guide',
]);

function PluginOutlet<P>({ name, props, inline, matchKey, fallback, children }: OutletProps<P>) {
  if (panelSlots.has(name)) return children ?? fallback ?? null;
  return <SlotHost name={name} props={props} inline={inline} matchKey={matchKey} fallback={fallback}>
    {children}
  </SlotHost>;
}

export function PluginSurface({ children, messages }: { children: ReactNode; messages?: Messages }) {
  const packages = usePackageBindings().messages;
  const { locale, t, formatDuration, formatRelativeTime } = useI18n();
  const surface = useMemo<UiSurface>(() => ({
    i18n: {
      locale, formatDuration, formatRelativeTime,
      t(key, params) {
        const common = t(key, params);
        if (common !== key) return common;
        return lookupMessage(messages, locale, key, params)
          ?? translateForPage(packages, locale, key, params) ?? common;
      },
    },
    Outlet: PluginOutlet,
  }), [locale, t, formatDuration, formatRelativeTime, messages, packages]);
  return <UiSurfaceProvider value={surface}>{children}</UiSurfaceProvider>;
}
