import type { UiSlotContributionDto } from '@/generated/UiSlotContributionDto';
import type { SlotRegistry } from '@/slots/SlotRegistry';

const activeDisposers = new Map<string, () => void>();

/**
 * Synchronize server-declared active plugin UI slot contributions into the
 * frontend `SlotRegistry`, disposing stale entries whenever a plugin is
 * disabled or uninstalled live.
 */
export function syncPluginUiSlots(
  registry: SlotRegistry,
  slots: UiSlotContributionDto[],
  onOpenPlugins?: (targetView?: string) => void,
): void {
  const nextKeys = new Set<string>();

  for (const item of slots) {
    const key = `${item.slot}::${item.id}`;
    nextKeys.add(key);

    const existing = activeDisposers.get(key);
    if (existing) {
      existing();
      activeDisposers.delete(key);
    }

    const dispose = registry.register(item.slot, {
      id: `plugin-slot:${item.id}`,
      order: item.order,
      render: () => {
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

export function clearPluginUiSlots(): void {
  for (const dispose of activeDisposers.values()) {
    dispose();
  }
  activeDisposers.clear();
}
