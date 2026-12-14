import { clientPluginRegistry, type PluginUiSdk } from '@/host/PluginUiSdk';

import type { UiSlotContributionDto } from '@/generated/UiSlotContributionDto';
import { defaultSlotRegistry, type SlotRegistry } from '@/slots/SlotRegistry';

const registries = new WeakMap<SlotRegistry, Map<string, () => void>>();

/**
 * Synchronize server-declared active plugin UI slot contributions into the
 * frontend `SlotRegistry`, disposing stale entries whenever a plugin is
 * disabled or uninstalled live.
 */
export function syncPluginUiSlots(
  registry: SlotRegistry,
  slots: (UiSlotContributionDto & { plugin_id?: string })[],
  onOpenPlugins?: (targetView?: string) => void,
  makeSdk?: (pluginId: string) => PluginUiSdk,
): void {
  const activeDisposers = registries.get(registry) ?? new Map<string, () => void>();
  registries.set(registry, activeDisposers);
  const nextKeys = new Set<string>();

  for (const item of slots) {
    const target = item.action_tab;
    if (item.slot === 'header.actions' && item.plugin_id &&
      !target?.startsWith(`${item.plugin_id}:`)) continue;
    const scopedId = item.plugin_id ? `${item.plugin_id}:${item.id}` : item.id;
    const key = `${item.slot}::${scopedId}`;
    nextKeys.add(key);

    const existing = activeDisposers.get(key);
    if (existing) {
      existing();
      activeDisposers.delete(key);
    }

    const dispose = registry.register(item.slot, {
      id: `plugin-slot:${scopedId}`,
      order: item.order,
      render: () => {
        if (item.slot === 'header.actions' && target && item.plugin_id && makeSdk) {
          const Action = clientPluginRegistry.getHeaderAction(target);
          if (Action) {
            return <Action sdk={makeSdk(item.plugin_id)} open={() => onOpenPlugins?.(target)} />;
          }
        }
        if (item.slot === 'settings.section') {
          return (
            <div className="card" data-testid={`plugin-slot-${item.id}`}>
              <div className="card-title">
                <span>{item.title}</span>
                {item.badge && <span className="pill ok">{item.badge}</span>}
              </div>
              {item.description && (
                <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                  {item.description}
                </div>
              )}
            </div>
          );
        }

        return (
          <button
            type="button"
            className="btn ghost sm"
            data-testid={`plugin-slot-${item.id}`}
            title={item.description || item.title}
            onClick={() => onOpenPlugins?.(item.action_tab ?? undefined)}
          >
            <span>{item.title}</span>
            {item.badge && (
              <span className="pill" style={{ fontSize: 10 }}>
                {item.badge}
              </span>
            )}
          </button>
        );
      },
    });
    activeDisposers.set(key, dispose);
  }

  for (const [key, dispose] of Array.from(activeDisposers.entries())) {
    if (!nextKeys.has(key)) {
      dispose();
      activeDisposers.delete(key);
    }
  }
}

export function clearPluginUiSlots(registry: SlotRegistry = defaultSlotRegistry): void {
  const active = registries.get(registry);
  if (!active) return;
  for (const dispose of active.values()) dispose();
  registries.delete(registry);
}
