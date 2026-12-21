import { useLayoutEffect, useMemo, useState } from 'react';
import type { RightbarLayoutProps } from '@agistack/plugin-ui-sdk';
import type { AgiStackDesktopBridge } from '@/types/desktop';

type Snapshot = RightbarLayoutProps['persisted'];

// null postpones the first mount until restoration. undefined lets the layout
// use browser storage when the bridge is unavailable or a read fails.
export function usePanelState(bridge: AgiStackDesktopBridge['panelState'], owner: string,
  plugin: string | undefined, session: string | null, generation?: string): Snapshot | null {
  const scope = useMemo(() => bridge && owner && plugin ? {
    bridge,
    preferences: JSON.stringify([owner, plugin, null]),
    layout: session && JSON.stringify([owner, plugin, session]),
  } : undefined, [bridge, owner, plugin, session, generation]);
  const [restored, setRestored] = useState<{ scope: typeof scope; snapshot?: Snapshot }>();
  useLayoutEffect(() => {
    if (!scope) return;
    let active = true;
    const { bridge, preferences, layout } = scope;
    void Promise.all([bridge(preferences), layout ? bridge(layout) : null])
      .then(([prefs, tabs]) => {
        if (!active) return;
        // Installing a provider can remount the selected layout without
        // changing its scope. Keep its latest snapshot without rerendering
        // the entire shell on each resize event.
        const latest = { preferences: prefs, layout: tabs };
        const saved = { ...latest };
        const writes = new Map<keyof typeof latest, Promise<boolean>>();
        const save = (part: keyof typeof latest, value: string) => {
          if (!active) return;
          const current = writes.get(part);
          if (value === latest[part] && current) return current;
          const unchanged = value === latest[part];
          latest[part] = value;
          const key = scope[part];
          if (!key || (unchanged && value === saved[part])) return;
          // Keep the live layout on failure. Only a confirmed save suppresses
          // a later explicit retry, including one with identical content.
          const write = bridge(key, value).then(result => result != null, () => false);
          writes.set(part, write);
          void write.then(ok => {
            if (writes.get(part) !== write) return;
            writes.delete(part);
            saved[part] = ok ? value : null;
          });
          return write;
        };
        setRestored({ scope, snapshot: {
          get preferences() { return latest.preferences; },
          get layout() { return latest.layout; },
          savePreferences: value => save('preferences', value),
          saveLayout: value => save('layout', value),
        } });
      }).catch(() => { if (active) setRestored({ scope }); });
    return () => { active = false; };
  }, [scope]);
  if (!scope) return undefined;
  return restored?.scope === scope ? restored.snapshot : null;
}
